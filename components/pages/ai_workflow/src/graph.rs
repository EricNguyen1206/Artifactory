use anyhow::{Context as _, Result, ensure};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;
pub use workflow_core::*;

// All legacy panels and tabs share the workflow directory. Accepted writes must
// outlive their originating tab and finish before a later delete in another view.
#[derive(Default)]
struct WorkflowQueue {
    pending: Option<gpui::Task<()>>,
}

impl gpui::Global for WorkflowQueue {}

#[derive(Default)]
pub(crate) struct WorkflowIo {
    workspace: Option<gpui::WeakEntity<workspace::Workspace>>,
}

impl WorkflowIo {
    pub(crate) fn new(workspace: gpui::WeakEntity<workspace::Workspace>) -> Self {
        Self {
            workspace: Some(workspace),
        }
    }

    pub(crate) fn submit<T: 'static, R: Send + 'static>(
        &mut self,
        cx: &mut gpui::Context<T>,
        operation: impl FnOnce() -> Result<R> + Send + 'static,
        complete: impl FnOnce(&mut T, Result<R>, &mut gpui::Context<T>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        let previous = cx.default_global::<WorkflowQueue>().pending.take();
        let task = cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let result = cx
                .background_executor()
                .spawn(async move { operation() })
                .await;
            if let Some(view) = this.upgrade() {
                view.update(cx, |view, cx| {
                    complete(view, result, cx);
                    cx.notify();
                });
            } else if let Err(error) = result {
                let message =
                    format!("Workflow operation failed after closing the view: {error:#}");
                if let Some(workspace) = workspace.and_then(|handle| handle.upgrade()) {
                    workspace.update(cx, |workspace, cx| workspace.show_error(message, cx));
                } else {
                    log::error!("{message}");
                }
            }
        });
        cx.default_global::<WorkflowQueue>().pending = Some(task);
    }
}

pub fn default_workflows_dir() -> PathBuf {
    paths::config_dir().join("ai_workflows")
}

pub fn load_workflows(dir: &Path) -> Result<Vec<Document>> {
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let mut workflows = Vec::new();
    for entry_result in fs::read_dir(dir)
        .with_context(|| format!("failed to read workflows directory {}", dir.display()))?
    {
        let entry = entry_result?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let content = fs::read(&path)
            .with_context(|| format!("failed to read workflow file {}", path.display()))?;
        let workflow = read_document(&content)
            .with_context(|| format!("failed to parse workflow file {}", path.display()))?;
        workflows.push(workflow);
    }
    workflows.sort_by(|left, right| left.name().cmp(right.name()));
    Ok(workflows)
}

pub fn save_workflow(dir: &Path, workflow: &WorkflowGraph) -> Result<PathBuf> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create workflows directory {}", dir.display()))?;
    let file_path = dir.join(format!("{}.json", workflow.id));
    let _lock = lock_directory(&file_path)?;
    if file_path.try_exists()? {
        require_legacy(&file_path, &fs::read(&file_path)?)?;
    }
    let serialized =
        serde_json::to_string_pretty(workflow).context("failed to serialize workflow")?;
    atomic_write(&file_path, serialized.as_bytes())
        .with_context(|| format!("failed to write workflow file {}", file_path.display()))?;
    Ok(file_path)
}

fn check_saved(path: &Path, previous: &GraphV2) -> Result<()> {
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let expected: serde_json::Value = serde_json::from_slice(&serde_json::to_vec(previous)?)?;
    ensure!(
        stored == expected,
        "Workflow changed or has unknown fields. Reopen before saving"
    );
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum BackupScope {
    Stable {
        profile: Uuid,
        workspace: Option<Uuid>,
    },
    Assigning {
        profile: Uuid,
        target: Uuid,
    },
    Legacy(Uuid, Option<Uuid>),
}

impl BackupScope {
    fn read(path: &Path, profile: Uuid) -> Result<Self> {
        let scope = path.with_extension("v1.scope");
        if !scope.try_exists()? {
            return Ok(Self::Legacy(profile, None));
        }
        Ok(serde_json::from_slice(&fs::read(scope)?)?)
    }

    fn write(&self, path: &Path) -> Result<()> {
        atomic_write(&path.with_extension("v1.scope"), &serde_json::to_vec(self)?)
    }

    fn restore_scope(self, graph: &GraphV2) -> (Uuid, Option<Uuid>) {
        match self {
            Self::Stable { profile, workspace } => (profile, workspace),
            Self::Assigning { profile, target } => (profile, graph.workspace.map(|_| target)),
            Self::Legacy(profile, workspace) => (profile, workspace),
        }
    }
}

fn verify_original(
    path: &Path,
    backup: &[u8],
    profile: Uuid,
    workspace: Option<Uuid>,
    current: &[u8],
) -> Result<()> {
    let mut expected = require_legacy(path, backup)?.to_v2(profile)?;
    expected.workspace = workspace;
    ensure!(
        serde_json::to_vec_pretty(&expected)? == current,
        "Workflow changed since upgrade"
    );
    Ok(())
}

pub fn assign_workspace(
    directory: &Path,
    previous: &GraphV2,
    profile: Uuid,
    workspace: Uuid,
) -> Result<GraphV2> {
    ensure!(
        previous.profile == profile
            && !profile.is_nil()
            && previous.workspace.is_none()
            && !workspace.is_nil(),
        "Choose an unassigned workflow in this profile"
    );
    let path = directory.join(format!("{}.json", previous.id));
    let _guard = lock_directory(&path)?;
    check_saved(&path, previous)?;
    let mut graph = previous.clone();
    graph.workspace = Some(workspace);
    let bytes = serde_json::to_vec_pretty(&graph)?;
    let backup = path.with_extension("v1.bak");
    if backup.try_exists()? {
        let scope = BackupScope::read(&path, profile)?;
        match scope {
            BackupScope::Stable {
                profile: original,
                workspace: None,
            }
            | BackupScope::Legacy(original, None)
                if original == profile => {}
            BackupScope::Legacy(original, Some(target))
            | BackupScope::Assigning {
                profile: original,
                target,
            } if original == profile && target == workspace => {}
            _ => anyhow::bail!("Backup belongs to another profile or workspace"),
        }
        verify_original(&path, &fs::read(backup)?, profile, None, &fs::read(&path)?)?;
        // A process can exit after either replacement. Only a pending assignment
        // permits both the exact unassigned backup and the intended target.
        BackupScope::Assigning {
            profile,
            target: workspace,
        }
        .write(&path)?;
        atomic_write(&path, &bytes)?;
        BackupScope::Stable {
            profile,
            workspace: Some(workspace),
        }
        .write(&path)
        .context("Workspace assigned. Refresh to reopen the workflow")?;
    } else {
        atomic_write(&path, &bytes)?;
    }
    Ok(graph)
}

pub fn save_builder(directory: &Path, previous: Option<&GraphV2>, graph: &GraphV2) -> Result<()> {
    ensure!(
        graph.version == 2
            && !graph.profile.is_nil()
            && graph.workspace.is_some_and(|id| !id.is_nil()),
        "Missing Builder profile or workspace"
    );
    fs::create_dir_all(directory)?;
    let path = directory.join(format!("{}.json", graph.id));
    let _guard = lock_directory(&path)?;
    if let Some(previous) = previous {
        ensure!(
            previous.profile == graph.profile && previous.workspace == graph.workspace,
            "Workflow belongs to another workspace"
        );
        check_saved(&path, previous)?;
    } else {
        ensure!(!path.try_exists()?, "Workflow already exists");
    }
    atomic_write(&path, &serde_json::to_vec_pretty(graph)?)
}

pub fn delete_workflow(dir: &Path, workflow_id: Uuid) -> Result<()> {
    let file_path = dir.join(format!("{workflow_id}.json"));
    if !dir.try_exists()? {
        return Ok(());
    }
    let _lock = lock_directory(&file_path)?;
    if file_path.try_exists()? {
        require_legacy(&file_path, &fs::read(&file_path)?)?;
        fs::remove_file(&file_path)
            .with_context(|| format!("failed to delete workflow file {}", file_path.display()))?;
    }
    Ok(())
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// The lock must survive atomic replacement of the workflow and work on Windows.
fn lock_directory(path: &Path) -> Result<WorkflowLock> {
    WorkflowLock::acquire(&parent_directory(path).join(".workflows.lock"))
        .context("Workflow directory is busy")
}

pub(crate) struct WorkflowLock(fs::File);

impl WorkflowLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lock.try_lock()?;
        Ok(Self(lock))
    }
}

impl Drop for WorkflowLock {
    fn drop(&mut self) {
        // A concurrently forked child can retain another descriptor until exec.
        if let Err(error) = self.0.unlock() {
            log::error!("Failed to unlock workflow storage: {error}");
        }
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent_directory(path))?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn require_legacy(path: &Path, bytes: &[u8]) -> Result<WorkflowGraph> {
    let Document::Legacy(legacy) = read_document(bytes)? else {
        anyhow::bail!("This version is read-only in the legacy editor");
    };
    ensure!(
        path.file_name() == Some(std::ffi::OsStr::new(&format!("{}.json", legacy.id))),
        "Workflow UUID does not match its path"
    );
    Ok(legacy)
}

pub struct UpgradePreview {
    path: PathBuf,
    original: Vec<u8>,
    graph: GraphV2,
}

pub fn preview_upgrade(path: &Path, profile: Uuid) -> Result<UpgradePreview> {
    let original = fs::read(path)?;
    let graph = require_legacy(path, &original)?.to_v2(profile)?;
    Ok(UpgradePreview {
        path: path.to_owned(),
        original,
        graph,
    })
}

impl UpgradePreview {
    pub fn in_workspace(mut self, workspace: Uuid) -> Result<Self> {
        ensure!(!workspace.is_nil(), "Choose a workspace before upgrading");
        self.graph.workspace = Some(workspace);
        Ok(self)
    }

    pub fn graph(&self) -> &GraphV2 {
        &self.graph
    }

    pub fn confirm(self) -> Result<GraphV2> {
        let _lock = lock_directory(&self.path)?;
        ensure!(
            fs::read(&self.path)? == self.original,
            "Workflow changed, preview the upgrade again"
        );
        let serialized = serde_json::to_vec_pretty(&self.graph)?;
        let backup = self.path.with_extension("v1.bak");
        atomic_write(&backup, &self.original).context("Failed to back up workflow")?;
        BackupScope::Stable {
            profile: self.graph.profile,
            workspace: self.graph.workspace,
        }
        .write(&self.path)?;
        atomic_write(&self.path, &serialized).context("Failed to replace workflow")?;
        Ok(self.graph)
    }
}

/// For callers that have already obtained confirmation. Interactive callers should
/// confirm the specific preview to detect edits made while the prompt was open.
pub fn upgrade(path: &Path, profile: Uuid) -> Result<GraphV2> {
    preview_upgrade(path, profile)?.confirm()
}

pub fn restore_interrupted_assignment(path: &Path, profile: Uuid, workspace: Uuid) -> Result<()> {
    let _lock = lock_directory(path)?;
    let current = fs::read(path)?;
    let backup = fs::read(path.with_extension("v1.bak"))?;
    let scope = BackupScope::read(path, profile)?;
    let (original, target) = match scope {
        BackupScope::Assigning { profile, target } | BackupScope::Legacy(profile, Some(target)) => {
            (profile, target)
        }
        _ => anyhow::bail!("No interrupted assignment for this workspace"),
    };
    ensure!(
        !workspace.is_nil() && (profile, workspace) == (original, target),
        "Confirm the original profile and workspace"
    );
    verify_original(path, &backup, profile, None, &current)?;
    atomic_write(path, &backup)
}

pub fn restore_legacy(path: &Path) -> Result<()> {
    let _lock = lock_directory(path)?;
    let current = fs::read(path)?;
    let Document::V2(graph) = read_document(&current)? else {
        anyhow::bail!("Only an upgraded V2 graph can be restored");
    };
    let backup = fs::read(path.with_extension("v1.bak"))?;
    let (profile, workspace) = BackupScope::read(path, graph.profile)?.restore_scope(&graph);
    verify_original(path, &backup, profile, workspace, &current)?;
    atomic_write(path, &backup)
}

/// What the import dialog shows before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct N8nPreview {
    pub nodes: usize,
    pub unresolved: Vec<String>,
    pub unknown_fields: usize,
}

impl N8nPreview {
    pub fn summary(&self) -> String {
        format!(
            "{} nodes, {} unresolved, {} unknown fields preserved",
            self.nodes,
            self.unresolved.len(),
            self.unknown_fields
        )
    }
}

// Keys Wu models or that the n8n editor itself owns; anything else is carried through verbatim.
const MODELLED_NODE_KEYS: [&str; 15] = [
    n8n::CREDENTIAL_KEY,
    "id",
    "name",
    "type",
    "typeVersion",
    "position",
    "parameters",
    "credentials",
    "disabled",
    "notes",
    "onError",
    "continueOnFail",
    "retryOnFail",
    "alwaysOutputData",
    "webhookId",
];
const MODELLED_FILE_KEYS: [&str; 7] = [
    "name",
    "nodes",
    "connections",
    "settings",
    "pinData",
    "staticData",
    "wu",
];

pub fn preview_import(bytes: &[u8], catalog: &Catalog) -> Result<N8nPreview> {
    let file = n8n::read(bytes)?;
    // The profile only satisfies `to_graph`; the preview never persists it.
    let graph = n8n::to_graph(&file, Uuid::new_v4())?;
    let node_keys: usize = file
        .nodes
        .iter()
        .filter_map(serde_json::Value::as_object)
        .map(|node| {
            node.keys()
                .filter(|key| !MODELLED_NODE_KEYS.contains(&key.as_str()))
                .count()
        })
        .sum();
    let file_keys = file
        .extra
        .keys()
        .filter(|key| !MODELLED_FILE_KEYS.contains(&key.as_str()))
        .count();
    Ok(N8nPreview {
        nodes: graph.nodes.len(),
        unresolved: n8n::unresolved(&graph, catalog),
        unknown_fields: node_keys + file_keys,
    })
}

/// The file's own `wu` workspace and coordinator are ignored: a pasted file must not pin a
/// foreign workspace or coordinator, so the workflow always lands in `workspace`, run locally.
pub fn import_n8n(dir: &Path, profile: Uuid, workspace: Uuid, bytes: &[u8]) -> Result<PathBuf> {
    let file = n8n::read(bytes)?;
    let mut graph = n8n::to_graph(&file, profile)?;
    graph.workspace = Some(workspace);
    graph.coordinator = CoordinatorRef::Local;
    let stored = n8n::write(&n8n::from_graph(&graph)?)?;
    // Validate before any write so a failure never leaves an orphan file behind.
    ImportReport::of(&graph, &workflow_runtime::worker::runtime_catalog()?)?;
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create workflows directory {}", dir.display()))?;
    let path = dir.join(format!("{}.json", graph.id));
    let _lock = lock_directory(&path)?;
    // Same rule as `save_builder`: a new workflow never replaces an existing file.
    ensure!(
        !path.try_exists()?,
        "A workflow with id {} already exists. Remove its wu.id before importing a copy",
        graph.id
    );
    atomic_write(&path, &stored)
        .with_context(|| format!("failed to write workflow file {}", path.display()))?;
    Ok(path)
}

/// Wu-only nodes and edges that n8n cannot represent, named for the user.
pub fn export_refusals(graph: &GraphV2) -> Vec<String> {
    let nodes = graph
        .nodes
        .iter()
        .filter(|node| !node.node_type.contains('.'))
        .map(|node| format!("node {} ({})", node.id, node.node_type));
    let edges = graph
        .edges
        .iter()
        .filter(|edge| edge.kind != EdgeKind::Flow || edge.branch != EdgeBranch::Always)
        .map(|edge| format!("edge {}", edge.id));
    nodes.chain(edges).collect()
}

pub fn export_n8n(graph: &GraphV2) -> Result<Vec<u8>> {
    let refusals = export_refusals(graph);
    ensure!(
        refusals.is_empty(),
        "Wu-only items cannot export to n8n: {}",
        refusals.join(", ")
    );
    let mut value = serde_json::to_value(n8n::from_graph(graph)?)?;
    if let Some(object) = value.as_object_mut() {
        object.remove(n8n::WU_KEY);
        if let Some(nodes) = object
            .get_mut("nodes")
            .and_then(serde_json::Value::as_array_mut)
        {
            for node in nodes
                .iter_mut()
                .filter_map(serde_json::Value::as_object_mut)
            {
                node.remove("credentials");
                node.remove(n8n::CREDENTIAL_KEY);
            }
        }
    }
    Ok(serde_json::to_vec_pretty(&value)?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportReport {
    Ok,
    /// Nodes the catalog cannot run and nothing else depends on.
    Unresolved(Vec<String>),
    /// Nodes that cannot run because an unresolved node sits upstream.
    Blocked(Vec<String>),
    /// `splitInBatches` nodes on a cycle (blocked: loops have no run state yet) and the
    /// nodes blocked behind them.
    Loops {
        loops: Vec<String>,
        blocked: Vec<String>,
    },
}

impl ImportReport {
    pub fn of(graph: &GraphV2, catalog: &Catalog) -> Result<Self> {
        let plan = validate(graph, catalog)?;
        let mut blocked: Vec<String> = plan.blocked.iter().cloned().collect();
        blocked.sort();
        let mut downstream = Vec::new();
        let mut seen: std::collections::HashSet<&str> =
            plan.blocked.iter().map(String::as_str).collect();
        let mut frontier: Vec<&str> = seen.iter().copied().collect();
        while let Some(node) = frontier.pop() {
            for edge in plan
                .graph
                .edges
                .iter()
                .filter(|edge| edge.from.node == node)
            {
                if seen.insert(edge.to.node.as_str()) {
                    downstream.push(edge.to.node.clone());
                    frontier.push(edge.to.node.as_str());
                }
            }
        }
        downstream.sort();
        let mut loops: Vec<String> = plan.loop_blocked.iter().cloned().collect();
        loops.sort();
        Ok(if !loops.is_empty() {
            Self::Loops {
                loops,
                blocked: downstream,
            }
        } else if !downstream.is_empty() {
            Self::Blocked(downstream)
        } else if !blocked.is_empty() {
            Self::Unresolved(blocked)
        } else {
            Self::Ok
        })
    }
}

fn graph_of_document(path: &Path, bytes: &[u8], profile: Uuid) -> Result<(GraphV2, &'static str)> {
    match read_document(bytes)? {
        Document::Legacy(_) => Ok((require_legacy(path, bytes)?.to_v2(profile)?, "v1.bak")),
        Document::V2(graph) => {
            ensure!(
                graph.profile == profile,
                "Workflow belongs to another profile"
            );
            Ok((graph, "v2.bak"))
        }
        Document::N8n(file) => Ok((n8n::to_graph(&file, profile)?, "v2.bak")),
        Document::Unsupported { version, .. } if version <= 2 => {
            anyhow::bail!("Workflow is nested too deeply to load and was left unchanged")
        }
        Document::Unsupported { version, .. } => anyhow::bail!(
            "Workflow format {version} is newer than this build and was left unchanged"
        ),
    }
}

pub fn open_n8n(path: &Path, profile: Uuid) -> Result<GraphV2> {
    Ok(graph_of_document(path, &fs::read(path)?, profile)?.0)
}

/// The id and name under which a stored workflow is listed for a profile and workspace, or
/// `None` when it is not openable there: another profile or workspace, a legacy or newer
/// format, or an n8n file without Wu metadata (it has no stable id to list it by).
pub fn editable_entry(
    document: &Document,
    profile: Uuid,
    workspace: Uuid,
) -> Option<(Uuid, String)> {
    match document {
        Document::V2(graph)
            if graph.profile == profile && graph.workspace.is_none_or(|id| id == workspace) =>
        {
            Some((graph.id, graph.name.clone()))
        }
        Document::N8n(file) => {
            let meta = file.wu.as_ref()?;
            (meta.profile == profile && meta.workspace.is_none_or(|id| id == workspace))
                .then(|| (meta.id, file.name.clone()))
        }
        _ => None,
    }
}

/// Opens a stored workflow for the n8n editor. Legacy files must be upgraded first because the
/// editor saves in the file's own format and a legacy file has no place for n8n edits.
pub fn open_for_editing(path: &Path, profile: Uuid, workspace: Uuid) -> Result<GraphV2> {
    let bytes = fs::read(path)?;
    ensure!(
        editable_entry(&read_document(&bytes)?, profile, workspace).is_some(),
        "This workflow is not available in this profile and workspace, or needs an upgrade first"
    );
    Ok(graph_of_document(path, &bytes, profile)?.0)
}

pub fn import_report(path: &Path, profile: Uuid) -> Result<ImportReport> {
    let (graph, _) = graph_of_document(path, &fs::read(path)?, profile)?;
    ImportReport::of(&graph, &workflow_runtime::worker::runtime_catalog()?)
}

pub struct N8nUpgradePreview {
    path: PathBuf,
    original: Vec<u8>,
    backup_extension: &'static str,
    stored: Vec<u8>,
    graph: GraphV2,
}

pub fn preview_upgrade_n8n(path: &Path, profile: Uuid) -> Result<N8nUpgradePreview> {
    let original = fs::read(path)?;
    let (source, backup_extension) = graph_of_document(path, &original, profile)?;
    let stored = n8n::write(&n8n::from_graph(&source)?)?;
    // Reading the n8n form back is what the user will open, so preview that graph.
    let graph = n8n::to_graph(&n8n::read(&stored)?, profile)?;
    Ok(N8nUpgradePreview {
        path: path.to_owned(),
        original,
        backup_extension,
        stored,
        graph,
    })
}

impl N8nUpgradePreview {
    pub fn graph(&self) -> &GraphV2 {
        &self.graph
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn backup_path(&self) -> PathBuf {
        self.path.with_extension(self.backup_extension)
    }

    pub fn confirm(self) -> Result<GraphV2> {
        self.confirm_with(atomic_write)
    }

    fn confirm_with(self, replace: impl FnOnce(&Path, &[u8]) -> Result<()>) -> Result<GraphV2> {
        let _lock = lock_directory(&self.path)?;
        ensure!(
            fs::read(&self.path)? == self.original,
            "Workflow changed, preview the upgrade again"
        );
        let backup = self.backup_path();
        ensure!(
            !backup.try_exists()?,
            "Backup {} already exists. Move it aside before upgrading",
            backup.display()
        );
        atomic_write(&backup, &self.original).context("Failed to back up workflow")?;
        if let Err(error) = replace(&self.path, &self.stored) {
            return Err(match atomic_write(&self.path, &self.original) {
                Ok(()) => {
                    if let Err(remove) = fs::remove_file(&backup) {
                        log::error!("Failed to remove backup {}: {remove}", backup.display());
                    }
                    error.context("Failed to replace workflow; the original was restored")
                }
                Err(restore) => error.context(format!(
                    "Failed to replace workflow and restore it ({restore:#}); the original is at {}",
                    backup.display()
                )),
            });
        }
        Ok(self.graph)
    }
}

pub fn upgrade_to_n8n(path: &Path, profile: Uuid) -> Result<GraphV2> {
    preview_upgrade_n8n(path, profile)?.confirm()
}

/// The runtime catalog plus the profile's installed community nodes. The second value lists
/// installed records that could not be registered, for the caller to show.
pub fn profile_catalog(runtime_root: &Path, profile: Uuid) -> Result<(Catalog, Vec<String>)> {
    workflow_runtime::worker::profile_catalog(runtime_root, profile)
}

/// Writes an edited graph back in the format the file already has. The file must still hold
/// `previous`, so a change made elsewhere is refused instead of overwritten. Returns the graph
/// as it reads back, which is what the next save has to compare against.
pub fn save_open_workflow(path: &Path, previous: &GraphV2, graph: &GraphV2) -> Result<GraphV2> {
    ensure!(
        previous.id == graph.id
            && previous.profile == graph.profile
            && previous.workspace == graph.workspace,
        "Workflow belongs to another workspace"
    );
    let _guard = lock_directory(path)?;
    let original = fs::read(path)?;
    let (mut current, _) = graph_of_document(path, &original, graph.profile)?;
    // An n8n file without Wu metadata gets a fresh id on every read until its first save.
    current.id = previous.id;
    ensure!(
        &current == previous,
        "Workflow changed on disk. Reopen it before saving"
    );
    let stored = match read_document(&original)? {
        Document::N8n(_) => n8n::write(&n8n::from_graph(graph)?)?,
        Document::V2(_) => serde_json::to_vec_pretty(graph)?,
        Document::Legacy(_) | Document::Unsupported { .. } => {
            anyhow::bail!("Upgrade this workflow before editing it")
        }
    };
    atomic_write(path, &stored)?;
    Ok(graph_of_document(path, &stored, graph.profile)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_cyclic_loop_template() {
        let workflow = WorkflowGraph::template_agents_skill_loop();
        let analysis = workflow.analyze_topology();
        assert_eq!(analysis.kind, TopologyKind::CyclicLoop);
        assert!(analysis.back_edge_ids.contains("e4"));
        assert_eq!(analysis.entry_node_ids, vec!["agents_md".to_string()]);
        assert_eq!(analysis.topological_order.len(), 4);
    }

    #[test]
    fn analyzes_dag_template() {
        let workflow = WorkflowGraph::template_db_to_ai_graph();
        let analysis = workflow.analyze_topology();
        assert_eq!(analysis.kind, TopologyKind::Dag);
        assert!(analysis.back_edge_ids.is_empty());
        assert_eq!(analysis.entry_node_ids.len(), 2);
        assert_eq!(analysis.topological_order.len(), 3);
    }

    #[test]
    fn round_trips_workflow_persistence() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let workflow = WorkflowGraph::template_agents_skill_loop();
        save_workflow(temp_dir.path(), &workflow)?;
        let loaded = load_workflows(temp_dir.path())?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.first(), Some(&Document::Legacy(workflow.clone())));
        delete_workflow(temp_dir.path(), workflow.id)?;
        assert!(load_workflows(temp_dir.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn workflow_versions_stale_editor_cannot_replace_or_delete_newer_documents() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut workflow = WorkflowGraph::template_agents_skill_loop();
        let path = save_workflow(root.path(), &workflow)?;
        let id = workflow.id;
        workflow.name = "Renamed".into();
        assert_eq!(save_workflow(root.path(), &workflow)?, path);
        let saved: WorkflowGraph = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(saved.id, id);
        assert_eq!(saved.name, "Renamed");
        for version in [99, 2] {
            let mut newer = serde_json::to_value(&workflow)?;
            newer["version"] = version.into();
            newer["custom"] = true.into();
            let bytes = serde_json::to_vec(&newer)?;
            fs::write(&path, &bytes)?;
            assert!(save_workflow(root.path(), &workflow).is_err());
            assert!(delete_workflow(root.path(), id).is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[test]
    fn workflow_versions_mixed_directory_keeps_all_entries() -> Result<()> {
        let root = tempfile::tempdir()?;
        save_workflow(root.path(), &WorkflowGraph::template_db_to_ai_graph())?;
        let id = Uuid::new_v4();
        let second = serde_json::json!({
            "version": 2, "id": id, "name": "Second", "profile": Uuid::new_v4(),
            "workspace": null, "coordinator": "local", "revision": 1, "nodes": [], "edges": []
        });
        fs::write(
            root.path().join(format!("{id}.json")),
            serde_json::to_vec(&second)?,
        )?;
        fs::write(
            root.path().join(format!("{}.json", Uuid::new_v4())),
            format!(
                r#"{{"version":88,"name":"Future","opaque":{}true{}}}"#,
                "[".repeat(256),
                "]".repeat(256)
            ),
        )?;
        let entries = load_workflows(root.path())?;
        assert_eq!(entries.len(), 3);
        assert!(
            entries
                .iter()
                .any(|item| matches!(item, Document::V2(graph) if graph.id == id))
        );
        assert!(
            entries
                .iter()
                .any(|item| matches!(item, Document::Unsupported { version: 88, name: Some(name) } if name == "Future"))
        );
        Ok(())
    }
    #[test]
    fn workflow_versions_upgrade_requires_confirmation_and_restores_original_bytes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut legacy = WorkflowGraph::template_agents_skill_loop();
        legacy.cwd = Some("/workspace".into());
        let path = root.path().join(format!("{}.json", legacy.id));
        let original = serde_json::to_vec(&legacy)?;
        fs::write(&path, &original)?;
        let profile = Uuid::new_v4();
        let preview = preview_upgrade(&path, profile)?;
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
        let graph = upgrade(&path, profile)?;
        assert_eq!(preview.graph(), &graph);
        assert_eq!(graph.profile, profile);
        assert_eq!(graph.id, legacy.id);
        assert_eq!(graph.cwd, legacy.cwd);
        assert_eq!(graph.coordinator, CoordinatorRef::Local);
        assert_eq!(graph.nodes.len(), legacy.nodes.len());
        for (node, old) in graph.nodes.iter().zip(&legacy.nodes) {
            assert_eq!((&node.id, node.x, node.y), (&old.id, old.x, old.y));
            assert_eq!(node.configuration, serde_json::to_value(&old.kind)?);
        }
        assert_eq!(graph.edges.len(), legacy.edges.len());
        let back_edge = graph.edges.last().context("missing loop edge")?;
        assert_eq!(back_edge.branch, EdgeBranch::OnTrue);
        assert_eq!(back_edge.to.node, "implement");
        assert_eq!(load_workflows(root.path())?, vec![Document::V2(graph)]);
        assert!(save_workflow(root.path(), &legacy).is_err());
        assert!(upgrade(&path, profile).is_err());
        restore_legacy(&path)?;
        assert_eq!(fs::read(&path)?, original);
        Ok(())
    }

    #[test]
    fn workflow_versions_failed_write_and_stale_preview_leave_source_untouched() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut legacy = WorkflowGraph::template_db_to_ai_graph();
        let path = save_workflow(root.path(), &legacy)?;
        let original = fs::read(&path)?;
        let profile = Uuid::new_v4();
        let preview = preview_upgrade(&path, profile)?;
        fs::create_dir(path.with_extension("v1.bak"))?;
        assert!(upgrade(&path, profile).is_err());
        assert_eq!(fs::read(&path)?, original);
        fs::remove_dir(path.with_extension("v1.bak"))?;
        legacy.name = "Concurrent edit".into();
        save_workflow(root.path(), &legacy)?;
        assert!(preview.confirm().is_err());
        assert_eq!(read_document(&fs::read(&path)?)?, Document::Legacy(legacy));
        upgrade(&path, profile)?;
        let future = br#"{"version":3,"new_fields":true}"#;
        fs::write(&path, future)?;
        assert!(restore_legacy(&path).is_err());
        assert_eq!(fs::read(&path)?, future);
        Ok(())
    }

    #[test]
    fn workflow_versions_preview_rejects_invalid_graph_and_missing_profile() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut legacy = WorkflowGraph::template_db_to_ai_graph();
        let path = save_workflow(root.path(), &legacy)?;
        assert!(preview_upgrade(&path, Uuid::nil()).is_err());
        legacy.nodes.clear();
        save_workflow(root.path(), &legacy)?;
        assert!(preview_upgrade(&path, Uuid::new_v4()).is_err());
        assert!(root.path().join(".workflows.lock").is_file());
        assert_eq!(fs::read_dir(root.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn workflow_versions_server_must_belong_to_graph_profile() -> Result<()> {
        let profile = Uuid::new_v4();
        let mut graph = WorkflowGraph::template_db_to_ai_graph().to_v2(profile)?;
        let server = Uuid::new_v4();
        graph.coordinator = CoordinatorRef::Server {
            profile: Uuid::new_v4(),
            server,
        };
        assert!(read_document(&serde_json::to_vec(&graph)?).is_err());
        graph.coordinator = CoordinatorRef::Server { profile, server };
        assert_eq!(
            read_document(&serde_json::to_vec(&graph)?)?,
            Document::V2(graph)
        );
        Ok(())
    }

    #[gpui::test]
    async fn workflow_versions_queued_saves_report_errors_in_order(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        #[derive(Default)]
        struct Editor {
            persistence: WorkflowIo,
            completed: Vec<(String, bool)>,
        }

        let root = tempfile::tempdir().expect("test directory");
        let mut workflow = WorkflowGraph::template_db_to_ai_graph();
        let path = root.path().join(format!("{}.json", workflow.id));
        let editor = cx.new(|_| Editor::default());
        for name in ["First", "Broken", "Last"] {
            workflow.name = name.to_owned();
            let snapshot = workflow.clone();
            let directory = if name == "Broken" {
                path.clone()
            } else {
                root.path().to_owned()
            };
            editor.update(cx, |editor, cx| {
                editor.persistence.submit(
                    cx,
                    move || save_workflow(&directory, &snapshot),
                    move |editor, result, _| {
                        editor.completed.push((name.to_owned(), result.is_ok()))
                    },
                );
            });
        }
        assert!(!path.exists());
        cx.run_until_parked();
        editor.read_with(cx, |editor, _| {
            assert_eq!(
                editor.completed,
                [
                    ("First".to_owned(), true),
                    ("Broken".to_owned(), false),
                    ("Last".to_owned(), true),
                ]
            )
        });
        let saved = fs::read(path).expect("saved workflow");
        assert_eq!(
            read_document(&saved).expect("valid workflow"),
            Document::Legacy(workflow)
        );
    }

    #[test]
    fn builder_activation_reformatted_upgrade_keeps_scope_unchanged() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
        let profile = Uuid::new_v4();
        let graph = upgrade(&path, profile)?;
        let scope = path.with_extension("v1.scope");
        let before = fs::read(&scope)?;
        let mut reformatted = fs::read(&path)?;
        reformatted.push(b'\n');
        fs::write(&path, &reformatted)?;
        assert!(assign_workspace(root.path(), &graph, profile, Uuid::new_v4()).is_err());
        assert_eq!(fs::read(&scope)?, before);
        assert_eq!(fs::read(&path)?, reformatted);
        Ok(())
    }

    #[test]
    fn builder_activation_interrupted_assignment_can_resume_or_restore() -> Result<()> {
        for (retry, old_scope) in [(true, true), (false, true), (true, false), (false, false)] {
            let root = tempfile::tempdir()?;
            let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
            let legacy = fs::read(&path)?;
            let profile = Uuid::new_v4();
            let workspace = Uuid::new_v4();
            let original = upgrade(&path, profile)?;
            let before = fs::read(&path)?;
            if old_scope {
                fs::write(
                    path.with_extension("v1.scope"),
                    serde_json::to_vec(&(profile, workspace))?,
                )?;
            } else {
                BackupScope::Assigning {
                    profile,
                    target: workspace,
                }
                .write(&path)?;
            }
            assert!(assign_workspace(root.path(), &original, profile, Uuid::new_v4()).is_err());
            let mut changed = original.clone();
            changed.name = "Edited after crash".into();
            fs::write(&path, serde_json::to_vec_pretty(&changed)?)?;
            assert!(assign_workspace(root.path(), &changed, profile, workspace).is_err());
            assert!(restore_legacy(&path).is_err());
            fs::write(&path, &before)?;
            if retry {
                let assigned = assign_workspace(root.path(), &original, profile, workspace)?;
                assert_eq!(assigned.workspace, Some(workspace));
                restore_legacy(&path)?;
            } else {
                if old_scope {
                    assert!(restore_legacy(&path).is_err());
                }
                assert!(restore_interrupted_assignment(&path, profile, Uuid::new_v4()).is_err());
                assert!(restore_interrupted_assignment(&path, Uuid::new_v4(), workspace).is_err());
                restore_interrupted_assignment(&path, profile, workspace)?;
            }
            assert_eq!(fs::read(&path)?, legacy);
        }
        Ok(())
    }

    #[test]
    fn builder_activation_interruption_after_graph_write_keeps_restore_guard() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
        let legacy = fs::read(&path)?;
        let profile = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let mut graph = upgrade(&path, profile)?;
        BackupScope::Assigning {
            profile,
            target: workspace,
        }
        .write(&path)?;
        graph.workspace = Some(Uuid::new_v4());
        fs::write(&path, serde_json::to_vec_pretty(&graph)?)?;
        assert!(restore_legacy(&path).is_err());
        graph.workspace = Some(workspace);
        fs::write(&path, serde_json::to_vec_pretty(&graph)?)?;
        restore_legacy(&path)?;
        assert_eq!(fs::read(&path)?, legacy);
        Ok(())
    }

    #[test]
    fn builder_activation_direct_upgrade_rejects_erased_workspace() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
        let workspace = Uuid::new_v4();
        let mut graph = preview_upgrade(&path, Uuid::new_v4())?
            .in_workspace(workspace)?
            .confirm()?;
        graph.workspace = None;
        fs::write(&path, serde_json::to_vec_pretty(&graph)?)?;
        assert!(restore_legacy(&path).is_err());
        assert!(assign_workspace(root.path(), &graph, graph.profile, workspace).is_err());
        Ok(())
    }

    #[test]
    fn workflow_versions_lock_protects_replacement_and_allows_retry() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut workflow = WorkflowGraph::template_db_to_ai_graph();
        let path = save_workflow(root.path(), &workflow)?;
        let original = fs::read(&path)?;
        let lock = lock_directory(&path)?;
        workflow.name = "Retry".to_owned();
        assert!(save_workflow(root.path(), &workflow).is_err());
        assert!(delete_workflow(root.path(), workflow.id).is_err());
        assert_eq!(fs::read(&path)?, original);
        let inherited = lock.0.try_clone()?;
        drop(lock);
        save_workflow(root.path(), &workflow)?;
        drop(inherited);
        assert_eq!(
            load_workflows(root.path())?,
            vec![Document::Legacy(workflow)]
        );
        Ok(())
    }

    #[gpui::test]
    async fn workflow_versions_save_survives_tab_close(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let root = tempfile::tempdir().expect("test directory");
        let directory = root.path().to_owned();
        let graph = WorkflowGraph::template_db_to_ai_graph();
        let snapshot = graph.clone();
        let tab = cx.new(|_| WorkflowIo::default());
        tab.update(cx, |io, cx| {
            io.submit(
                cx,
                move || save_workflow(&directory, &snapshot),
                |_, _, _| {},
            );
        });
        let closed = tab.downgrade();
        cx.update(|_| drop(tab));
        assert!(closed.upgrade().is_none());
        cx.run_until_parked();
        assert_eq!(
            load_workflows(root.path()).expect("saved workflow"),
            vec![Document::Legacy(graph)]
        );
    }

    #[gpui::test]
    async fn workflow_versions_delete_follows_queued_editor_save(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let root = tempfile::tempdir().expect("test directory");
        let mut graph = WorkflowGraph::template_db_to_ai_graph();
        let path = save_workflow(root.path(), &graph).expect("initial workflow");
        let tab = cx.new(|_| WorkflowIo::default());
        let panel = cx.new(|_| WorkflowIo::default());
        for name in ["Earlier", "Latest"] {
            graph.name = name.to_owned();
            let snapshot = graph.clone();
            let directory = root.path().to_owned();
            tab.update(cx, |io, cx| {
                io.submit(
                    cx,
                    move || save_workflow(&directory, &snapshot),
                    |_, result, _| {
                        result.expect("save before deletion");
                    },
                );
            });
        }
        let directory = root.path().to_owned();
        panel.update(cx, |io, cx| {
            io.submit(
                cx,
                move || delete_workflow(&directory, graph.id),
                |_, result, _| result.expect("delete after saves"),
            );
        });
        cx.run_until_parked();
        assert!(
            !path.exists(),
            "an earlier queued save resurrected the deleted workflow"
        );
    }

    const MISSING_NODE_FILE: &[u8] = br#"{"name":"W","nodes":[{"parameters":{"a":1},"type":"community.missing","typeVersion":1,"position":[0,0],"id":"n"}],"connections":{}}"#;

    #[test]
    fn n8n_import_upgrade_and_export_keep_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let path = import_n8n(root.path(), profile, Uuid::new_v4(), MISSING_NODE_FILE)?;
        let original = fs::read(&path)?;
        assert!(
            matches!(import_report(&path, profile)?, ImportReport::Unresolved(ref ids) if ids == &["n"])
        );
        let graph = upgrade_to_n8n(&path, profile)?;
        assert_eq!(graph.nodes[0].parameters["a"], serde_json::json!(1));
        assert!(path.with_extension("v1.bak").exists() || path.with_extension("v2.bak").exists());
        assert_eq!(fs::read(path.with_extension("v2.bak"))?, original);
        let exported = export_n8n(&graph)?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&exported)?["nodes"][0]["parameters"]["a"],
            serde_json::json!(1)
        );
        let mut lossy = graph.clone();
        lossy.edges.push(Edge {
            id: "x".into(),
            from: Endpoint {
                node: "n".into(),
                port: "out".into(),
            },
            to: Endpoint {
                node: "n".into(),
                port: "in".into(),
            },
            branch: EdgeBranch::Always,
            kind: EdgeKind::Bidi {
                initiator: "n".into(),
                max_turns: 1,
                timeout_ms: 1,
            },
        });
        let error = export_n8n(&lossy).expect_err("bidi edge");
        assert!(error.to_string().contains("edge x"));
        let future: &[u8] = br#"{"version":9,"name":"future"}"#;
        fs::write(&path, future)?;
        let backups = fs::read_dir(root.path())?.count();
        assert!(upgrade_to_n8n(&path, profile).is_err());
        assert_eq!(fs::read(&path)?, future);
        assert_eq!(fs::read_dir(root.path())?.count(), backups);
        Ok(())
    }

    #[test]
    fn n8n_import_round_trips_unknown_keys_and_strips_wu_and_credentials() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let bytes = br#"{"name":"Real","nodes":[
          {"parameters":{"url":"https://x.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[10,20],"id":"a","name":"Fetch","credentials":{"httpHeaderAuth":{"id":"7","name":"Prod key"}},"futureField":{"keep":true},"webhookId":"w"}],
          "connections":{},"pinData":{"Fetch":[{"json":{"p":1}}]},"settings":{"executionOrder":"v1"},"meta":{"templateId":"42"},"versionId":"abc"}"#;
        let preview = preview_import(bytes, &Catalog::default())?;
        assert_eq!((preview.nodes, preview.unresolved.len()), (1, 1));
        assert_eq!(preview.unknown_fields, 3);
        assert_eq!(
            preview.summary(),
            "1 nodes, 1 unresolved, 3 unknown fields preserved"
        );
        let path = import_n8n(root.path(), profile, Uuid::new_v4(), bytes)?;
        let Document::N8n(file) = read_document(&fs::read(&path)?)? else {
            anyhow::bail!("stored file is not n8n");
        };
        let graph = n8n::to_graph(&file, profile)?;
        let exported: serde_json::Value = serde_json::from_slice(&export_n8n(&graph)?)?;
        let original: serde_json::Value = serde_json::from_slice(bytes)?;
        assert!(exported.get("wu").is_none());
        assert_eq!(exported["pinData"], original["pinData"]);
        assert_eq!(exported["meta"], original["meta"]);
        assert_eq!(exported["versionId"], original["versionId"]);
        assert_eq!(
            exported["nodes"][0]["futureField"],
            original["nodes"][0]["futureField"]
        );
        assert_eq!(
            exported["nodes"][0]["position"],
            serde_json::json!([10, 20])
        );
        assert!(exported["nodes"][0].get("credentials").is_none());
        let text = String::from_utf8(export_n8n(&graph)?)?;
        assert!(!text.contains("Prod key") && !text.contains("httpHeaderAuth"));
        Ok(())
    }

    #[test]
    fn saved_edits_keep_unknown_keys_and_reject_stale_writers() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let bytes = br#"{"name":"Real","nodes":[
          {"parameters":{"url":"https://x.test","future":{"keep":1}},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[10,20],"id":"a","name":"Fetch","credentials":{"httpHeaderAuth":{"id":"7","name":"Prod key"}},"futureField":{"keep":true}}],
          "connections":{},"pinData":{"Fetch":[{"json":{"p":1}}]},"meta":{"templateId":"42"}}"#;
        let path = import_n8n(root.path(), profile, Uuid::new_v4(), bytes)?;
        let opened = open_n8n(&path, profile)?;
        let mut edited = opened.clone();
        edited.revision += 1;
        edited.nodes[0].parameters["url"] = serde_json::json!("https://y.test");
        let credential = Uuid::new_v4();
        edited.nodes[0].credential = Some(credential);
        let saved = save_open_workflow(&path, &opened, &edited)?;
        assert_eq!(saved.nodes[0].parameters["url"], "https://y.test");
        assert_eq!(saved.nodes[0].credential, Some(credential));
        assert!(
            save_open_workflow(&path, &opened, &edited).is_err(),
            "stale writer"
        );

        let mut again = saved.clone();
        again.revision += 1;
        again.nodes[0].retry_on_fail = true;
        let latest = save_open_workflow(&path, &saved, &again)?;
        assert!(open_n8n(&path, profile)? == latest);
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        let original: serde_json::Value = serde_json::from_slice(bytes)?;
        assert_eq!(
            stored["nodes"][0]["parameters"]["future"],
            original["nodes"][0]["parameters"]["future"]
        );
        assert_eq!(
            stored["nodes"][0]["futureField"],
            original["nodes"][0]["futureField"]
        );
        assert_eq!(
            stored["nodes"][0]["credentials"],
            original["nodes"][0]["credentials"]
        );
        assert_eq!(stored["pinData"], original["pinData"]);
        assert_eq!(stored["meta"], original["meta"]);
        let exported = String::from_utf8(export_n8n(&latest)?)?;
        assert!(!exported.contains(&credential.to_string()));
        Ok(())
    }

    #[test]
    fn n8n_import_refuses_garbage_and_never_overwrites() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        for bytes in [
            &b"not json"[..],
            br#"{"version":2,"name":"x"}"#,
            br#"{"nodes":[],"connections":{}}"#,
        ] {
            assert!(import_n8n(root.path(), profile, Uuid::new_v4(), bytes).is_err());
        }
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        let id = Uuid::new_v4();
        let with_id = format!(
            r#"{{"name":"W","nodes":[{{"parameters":{{}},"type":"community.a","typeVersion":1,"position":[0,0],"id":"n"}}],"connections":{{}},"wu":{{"id":"{id}","profile":"{profile}","coordinator":"local","revision":3}}}}"#
        );
        let path = import_n8n(root.path(), profile, Uuid::new_v4(), with_id.as_bytes())?;
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(format!("{id}.json").as_str())
        );
        let stored = fs::read(&path)?;
        let error = import_n8n(root.path(), profile, Uuid::new_v4(), with_id.as_bytes())
            .expect_err("duplicate id");
        assert!(error.to_string().contains("already exists"));
        assert_eq!(fs::read(&path)?, stored);
        Ok(())
    }

    #[test]
    fn n8n_import_ignores_a_foreign_wu_workspace_and_coordinator() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let foreign = Uuid::new_v4();
        let file = format!(
            r#"{{"name":"W","nodes":[{{"parameters":{{}},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"n","name":"N"}}],"connections":{{}},"wu":{{"id":"{}","profile":"{profile}","workspace":"{foreign}","coordinator":{{"server":{{"profile":"{profile}","server":"{foreign}"}}}},"revision":1}}}}"#,
            Uuid::new_v4()
        );
        let path = import_n8n(root.path(), profile, workspace, file.as_bytes())?;
        let imported = open_n8n(&path, profile)?;
        assert_eq!(imported.workspace, Some(workspace));
        assert_eq!(imported.coordinator, CoordinatorRef::Local);
        Ok(())
    }

    #[test]
    fn n8n_split_in_batches_loop_imports_and_reports_the_reason() -> Result<()> {
        let catalog = workflow_runtime::worker::runtime_catalog()?;
        let file = n8n::read(br#"{"name":"W","nodes":[
          {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t","name":"T"},
          {"parameters":{"batchSize":1},"type":"n8n-nodes-base.splitInBatches","typeVersion":3,"position":[1,0],"id":"b","name":"B"},
          {"parameters":{},"type":"n8n-nodes-base.set","typeVersion":3,"position":[2,0],"id":"body","name":"Body"}],
          "connections":{"T":{"main":[[{"node":"B","type":"main","index":0}]]},
          "B":{"main":[[],[{"node":"Body","type":"main","index":0}]]},
          "Body":{"main":[[{"node":"B","type":"main","index":0}]]}}}"#)?;
        let graph = n8n::to_graph(&file, Uuid::new_v4())?;
        let report = ImportReport::of(&graph, &catalog)?;
        assert_eq!(
            report,
            ImportReport::Loops {
                loops: vec!["b".into()],
                blocked: vec!["body".into()]
            }
        );
        Ok(())
    }

    #[test]
    fn n8n_unresolved_and_blocked_agree_with_the_plan() -> Result<()> {
        let catalog = workflow_runtime::worker::runtime_catalog()?;
        let file = n8n::read(br#"{"name":"W","nodes":[
          {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t"},
          {"parameters":{},"type":"community.unknown","typeVersion":1,"position":[1,0],"id":"u"},
          {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[2,0],"id":"d"},
          {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[3,0],"id":"free"}],
          "connections":{"t":{"main":[[{"node":"u","type":"main","index":0}]]},"u":{"main":[[{"node":"d","type":"main","index":0}]]}}}"#)?;
        let graph = n8n::to_graph(&file, Uuid::new_v4())?;
        let plan = validate(&graph, &catalog)?;
        let mut unresolved = n8n::unresolved(&graph, &catalog);
        unresolved.sort();
        let mut blocked: Vec<String> = plan.blocked.iter().cloned().collect();
        blocked.sort();
        assert_eq!(unresolved, blocked);
        assert_eq!(unresolved, vec!["u".to_string()]);
        assert_eq!(
            ImportReport::of(&graph, &catalog)?,
            ImportReport::Blocked(vec!["d".into()])
        );
        Ok(())
    }

    #[test]
    fn n8n_upgrade_backs_up_each_format_and_rolls_back_on_failure() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();

        let legacy = WorkflowGraph::template_agents_skill_loop();
        let legacy_path = save_workflow(root.path(), &legacy)?;
        let legacy_bytes = fs::read(&legacy_path)?;
        let preview_error = preview_upgrade_n8n(&legacy_path, profile);
        // The agent template carries Wu-only edges, so it must be refused, not lossily written.
        assert!(preview_error.is_err());
        assert_eq!(fs::read(&legacy_path)?, legacy_bytes);
        assert!(!legacy_path.with_extension("v1.bak").exists());

        let mut simple = WorkflowGraph::template_agents_skill_loop();
        simple.id = Uuid::new_v4();
        simple.edges.clear();
        simple.nodes.truncate(1);
        let simple_path = save_workflow(root.path(), &simple)?;
        let simple_bytes = fs::read(&simple_path)?;
        upgrade_to_n8n(&simple_path, profile)?;
        assert_eq!(
            fs::read(simple_path.with_extension("v1.bak"))?,
            simple_bytes
        );
        assert!(matches!(
            read_document(&fs::read(&simple_path)?)?,
            Document::N8n(_)
        ));

        let v2 = WorkflowGraph::template_db_to_ai_graph().to_v2(profile)?;
        let v2_path = root.path().join(format!("{}.json", v2.id));
        let v2_bytes = serde_json::to_vec_pretty(&v2)?;
        fs::write(&v2_path, &v2_bytes)?;
        let mut v2_simple = v2.clone();
        v2_simple.edges.clear();
        v2_simple.nodes.truncate(1);
        let v2_bytes = serde_json::to_vec_pretty(&v2_simple)?;
        fs::write(&v2_path, &v2_bytes)?;
        let preview = preview_upgrade_n8n(&v2_path, profile)?;
        assert_eq!(fs::read(&v2_path)?, v2_bytes, "preview writes nothing");
        assert!(!v2_path.with_extension("v2.bak").exists());
        let failure = preview.confirm_with(|path, _| {
            fs::write(path, b"{")?;
            anyhow::bail!("disk full")
        });
        assert!(failure.is_err());
        assert_eq!(fs::read(&v2_path)?, v2_bytes);
        assert!(
            !v2_path.with_extension("v2.bak").exists(),
            "failed upgrade leaves no backup"
        );
        upgrade_to_n8n(&v2_path, profile)?;
        assert_eq!(fs::read(v2_path.with_extension("v2.bak"))?, v2_bytes);
        let upgraded = fs::read(&v2_path)?;
        assert!(
            upgrade_to_n8n(&v2_path, profile).is_err(),
            "second upgrade must not clobber the backup"
        );
        assert_eq!(fs::read(&v2_path)?, upgraded);
        assert_eq!(fs::read(v2_path.with_extension("v2.bak"))?, v2_bytes);
        Ok(())
    }

    #[test]
    fn n8n_import_blocks_out_of_range_versions_and_validates_before_writing() -> Result<()> {
        let catalog = workflow_runtime::worker::runtime_catalog()?;
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let bytes = br#"{"name":"W","nodes":[
          {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t"},
          {"parameters":{"keep":{"x":1}},"type":"n8n-nodes-base.set","typeVersion":9,"position":[120,40],"id":"s"},
          {"parameters":{},"type":"community.unknown","typeVersion":1,"position":[300,0],"id":"u"},
          {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[400,0],"id":"d"}],
          "connections":{"t":{"main":[[{"node":"s","type":"main","index":0}]]},
            "s":{"main":[[{"node":"d","type":"main","index":0}]]}}}"#;
        let path = import_n8n(root.path(), profile, Uuid::new_v4(), bytes)?;
        let graph = open_n8n(&path, profile)?;
        let set = graph
            .nodes
            .iter()
            .find(|node| node.id == "s")
            .context("set node")?;
        assert_eq!((set.type_version, set.x, set.y), (9.0, 120.0, 40.0));
        assert_eq!(set.parameters["keep"]["x"], serde_json::json!(1));
        let plan = validate(&graph, &catalog)?;
        let mut unresolved = n8n::unresolved(&graph, &catalog);
        unresolved.sort();
        let mut blocked: Vec<String> = plan.blocked.iter().cloned().collect();
        blocked.sort();
        assert_eq!(unresolved, blocked);
        assert_eq!(unresolved, vec!["s".to_string(), "u".to_string()]);
        assert_eq!(
            import_report(&path, profile)?,
            ImportReport::Blocked(vec!["d".into()])
        );

        let cycle = br#"{"name":"C","nodes":[
          {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a"},
          {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[1,0],"id":"b"}],
          "connections":{"a":{"main":[[{"node":"b","type":"main","index":0}]]},"b":{"main":[[{"node":"a","type":"main","index":0}]]}}}"#;
        let empty = tempfile::tempdir()?;
        assert!(import_n8n(empty.path(), profile, Uuid::new_v4(), cycle).is_err());
        assert_eq!(fs::read_dir(empty.path())?.count(), 0);
        import_n8n(empty.path(), profile, Uuid::new_v4(), MISSING_NODE_FILE)?;
        Ok(())
    }

    #[test]
    fn deeply_nested_files_of_every_format_stay_listed_and_untouched() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let deep = format!("{}true{}", "[".repeat(512), "]".repeat(512));
        let n8n_id = Uuid::new_v4();
        let v2_id = Uuid::new_v4();
        let files = [
            (
                n8n_id,
                format!(
                    r#"{{"name":"Deep n8n","nodes":[{{"parameters":{{"d":{deep}}},"type":"community.x","typeVersion":1,"position":[0,0],"id":"n"}}],"connections":{{}}}}"#
                ),
            ),
            (
                Uuid::new_v4(),
                format!(r#"{{"version":9,"name":"Deep future","opaque":{deep}}}"#),
            ),
            (
                v2_id,
                format!(
                    r#"{{"version":2,"id":"{v2_id}","name":"Deep v2","profile":"{profile}","coordinator":"local","revision":1,"nodes":[],"edges":[],"source":{deep}}}"#
                ),
            ),
        ];
        for (id, body) in &files {
            fs::write(root.path().join(format!("{id}.json")), body)?;
        }
        let entries = load_workflows(root.path())?;
        assert_eq!(entries.len(), 3);
        for name in ["Deep n8n", "Deep future", "Deep v2"] {
            assert!(
                entries.iter().any(|entry| matches!(
                    entry,
                    Document::Unsupported { name: Some(found), .. } if found == name
                )),
                "{name} is listed as read-only"
            );
        }
        assert!(
            entries
                .iter()
                .any(|entry| matches!(entry, Document::Unsupported { version: 9, .. }))
        );

        let before: Vec<_> = files
            .iter()
            .map(|(id, _)| fs::read(root.path().join(format!("{id}.json"))))
            .collect::<std::io::Result<_>>()?;
        for (id, _) in &files {
            let path = root.path().join(format!("{id}.json"));
            assert!(upgrade_to_n8n(&path, profile).is_err());
        }
        let fresh = tempfile::tempdir()?;
        assert!(import_n8n(fresh.path(), profile, Uuid::new_v4(), files[0].1.as_bytes()).is_err());
        assert_eq!(fs::read_dir(fresh.path())?.count(), 0);
        let after: Vec<_> = files
            .iter()
            .map(|(id, _)| fs::read(root.path().join(format!("{id}.json"))))
            .collect::<std::io::Result<_>>()?;
        assert_eq!(before, after);
        assert_eq!(
            fs::read_dir(root.path())?.count(),
            3,
            "no backup or temp files"
        );
        Ok(())
    }
}
