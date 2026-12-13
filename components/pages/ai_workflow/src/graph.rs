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
    if path.with_extension("v1.bak").try_exists()? {
        let scope = path.with_extension("v1.scope");
        if scope.try_exists()? {
            let original: (Uuid, Option<Uuid>) = serde_json::from_slice(&fs::read(&scope)?)?;
            ensure!(
                original == (profile, None),
                "Backup belongs to another profile or workspace"
            );
        }
        atomic_write(&scope, &serde_json::to_vec(&(profile, workspace))?)?;
        if let Err(error) = atomic_write(&path, &bytes) {
            atomic_write(&scope, &serde_json::to_vec(&(profile, None::<Uuid>))?)?;
            return Err(error);
        }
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
fn lock_directory(path: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent_directory(path).join(".workflows.lock"))?;
    lock.try_lock().context("Workflow directory is busy")?;
    Ok(lock)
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
        atomic_write(
            &self.path.with_extension("v1.scope"),
            &serde_json::to_vec(&(self.graph.profile, self.graph.workspace))?,
        )?;
        atomic_write(&self.path, &serialized).context("Failed to replace workflow")?;
        Ok(self.graph)
    }
}

/// For callers that have already obtained confirmation. Interactive callers should
/// confirm the specific preview to detect edits made while the prompt was open.
pub fn upgrade(path: &Path, profile: Uuid) -> Result<GraphV2> {
    preview_upgrade(path, profile)?.confirm()
}

pub fn restore_legacy(path: &Path) -> Result<()> {
    let _lock = lock_directory(path)?;
    let current = fs::read(path)?;
    let Document::V2(graph) = read_document(&current)? else {
        anyhow::bail!("Only an upgraded V2 graph can be restored");
    };
    let backup = fs::read(path.with_extension("v1.bak"))?;
    let scope = path.with_extension("v1.scope");
    let (profile, workspace) = if scope.try_exists()? {
        serde_json::from_slice(&fs::read(&scope)?)?
    } else {
        (graph.profile, None)
    };
    let mut expected = require_legacy(path, &backup)?.to_v2(profile)?;
    expected.workspace = workspace;
    ensure!(
        serde_json::to_vec_pretty(&expected)? == current,
        "Workflow changed since upgrade"
    );
    atomic_write(path, &backup)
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
        drop(lock);
        save_workflow(root.path(), &workflow)?;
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
}
