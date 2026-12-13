use anyhow::{Context as _, Result, ensure};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;
pub use workflow_core::*;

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

// Lock the directory because replacing a file changes the inode seen by the next editor.
fn lock_directory(path: &Path) -> Result<fs::File> {
    let directory = fs::File::open(parent_directory(path))?;
    directory.try_lock().context("Workflow directory is busy")?;
    Ok(directory)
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
    let expected = require_legacy(path, &backup)?.to_v2(graph.profile)?;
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
            br#"{"version":88,"opaque":true}"#,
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
                .any(|item| matches!(item, Document::Unsupported { version: 88, .. }))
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
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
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
}
