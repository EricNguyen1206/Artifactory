use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use gpui::Context;
use uuid::Uuid;
use workflow_core::{Catalog, Document, GraphV2, Node};

use super::{WorkflowPanel, n8n};
use crate::client::RunReport;
use crate::graph::{self, ImportReport};

/// Typing in a parameter field emits an edit per keystroke; one write follows the last of them.
const SAVE_DELAY: Duration = Duration::from_millis(600);
const RUN_HISTORY: usize = 50;

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

/// Everything the shell needs about one opened workflow, built off the UI thread.
pub(super) struct ShellView {
    pub(super) path: PathBuf,
    pub(super) graph: GraphV2,
    pub(super) report: ImportReport,
    pub(super) catalog: Catalog,
    pub(super) skipped: Vec<String>,
}

impl ShellView {
    pub(super) fn build(
        path: PathBuf,
        graph: GraphV2,
        runtime_root: &std::path::Path,
        profile: Uuid,
    ) -> Result<Self> {
        let (catalog, skipped) = graph::profile_catalog(runtime_root, profile)?;
        let report = ImportReport::of(&graph, &catalog)?;
        Ok(Self {
            path,
            graph,
            report,
            catalog,
            skipped,
        })
    }
}

/// Edit bookkeeping for the open workflow. A counter, not a document comparison: a saved
/// graph reads back with rewritten `source` objects and would never compare equal.
#[derive(Default)]
pub(super) struct EditState {
    pub(super) path: Option<PathBuf>,
    edits: u64,
    saved_edits: u64,
    saving: bool,
    save_failed: bool,
    opening: bool,
    timer: Option<gpui::Task<()>>,
    credentials: Option<gpui::Task<()>>,
}

impl EditState {
    fn dirty(&self) -> bool {
        self.edits != self.saved_edits
    }
}

impl WorkflowPanel {
    pub fn select_workflow(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let path = self.workflows_dir.join(format!("{id}.json"));
        self.open_in_shell(path, cx);
    }

    pub(super) fn open_in_shell(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(profile) = self.builder.library.as_ref().map(|library| library.profile) else {
            self.status_message = Some(("Choose a profile before opening a workflow".into(), true));
            cx.notify();
            return;
        };
        if self.pending_edits() {
            self.flush_node_edits(cx);
            self.status_message = Some((
                "Saving your edits. Select the workflow again once they are saved".into(),
                false,
            ));
            cx.notify();
            return;
        }
        self.edit.opening = true;
        let runtime_root = self.runtime_root.clone();
        self.submit_scoped(
            cx,
            move || {
                let graph = graph::open_for_editing(&path, profile)?;
                ShellView::build(path, graph, &runtime_root, profile)
            },
            |panel, result, cx| {
                panel.edit.opening = false;
                match result {
                    Ok(view) => panel.show_in_shell(view, cx),
                    Err(error) => {
                        panel.status_message =
                            Some((format!("Cannot open workflow: {error:#}").into(), true));
                    }
                }
            },
        );
    }

    /// With no explicit selection UI in the n8n layout yet, the first openable workflow is shown.
    pub(super) fn open_first_workflow(&mut self, cx: &mut Context<Self>) {
        if !self.builder.uses_n8n_layout()
            || self.builder.document.is_some()
            || self.edit.opening
            || self.builder.busy
        {
            return;
        }
        let Some(library) = self.builder.library.as_ref() else {
            return;
        };
        let first = self.workflows.iter().find_map(|document| match document {
            Document::V2(graph) if library.visible(graph) => Some(graph.id),
            Document::N8n(file) => file.wu.as_ref().map(|meta| meta.id),
            _ => None,
        });
        if let Some(id) = first {
            self.select_workflow(id, cx);
        }
    }

    /// Edits that a different workflow replacing the open one would lose. After a failed save
    /// they are already reported, and the user must be able to move on.
    pub(super) fn pending_edits(&self) -> bool {
        self.builder.document.is_some() && self.edit.dirty() && !self.edit.save_failed
    }

    pub(super) fn reset_open_workflow(&mut self, cx: &mut Context<Self>) {
        self.edit = EditState::default();
        self.run_history.clear();
        self.catalog_notice = None;
        self.shell.update(cx, |shell, cx| {
            shell.set_current_workflow(None, cx);
            shell.set_runs(Vec::new(), cx);
        });
    }

    pub(super) fn show_in_shell(&mut self, view: ShellView, cx: &mut Context<Self>) {
        let ShellView {
            path,
            graph,
            report,
            catalog,
            skipped,
        } = view;
        self.builder.undo.clear();
        self.builder.proposal = None;
        self.builder.selected = graph.nodes.first().map(|node| node.id.clone());
        self.builder.saved = Some(graph.clone());
        self.builder.document = Some(graph.clone());
        self.edit.path = Some(path.clone());
        self.edit.edits = 0;
        self.edit.saved_edits = 0;
        self.edit.save_failed = false;
        self.edit.timer = None;
        self.run_history.clear();
        self.catalog_notice = (!skipped.is_empty()).then(|| {
            format!(
                "{} installed community node record(s) were skipped: {}",
                skipped.len(),
                skipped.join("; ")
            )
            .into()
        });
        self.shell.update(cx, |shell, cx| {
            shell.set_catalog(&catalog, cx);
            shell.set_nodes(graph.nodes.iter().map(|node| node.id.clone()).collect(), cx);
            shell.set_node_models(graph.nodes.clone(), cx);
            shell.set_current_workflow(Some((path, graph)), cx);
            shell.set_import_report(report, cx);
            shell.set_runs(Vec::new(), cx);
        });
        self.load_credentials(cx);
        cx.notify();
    }

    /// Names and kinds only. Secret values stay in the keyring and never reach this process.
    fn load_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.builder.library.as_ref().map(|library| library.profile) else {
            return;
        };
        let runtime_root = self.runtime_root.clone();
        let listing = gpui_tokio::Tokio::spawn_result(cx, async move {
            workflow_runtime::credentials::list_kinds(&runtime_root, profile).await
        });
        self.edit.credentials = Some(cx.spawn(async move |this, cx| {
            let result = listing.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                let choices = match result {
                    Ok(kinds) => kinds
                        .into_iter()
                        .map(|(id, kind)| n8n::CredentialChoice {
                            name: format!("{kind} ({})", id.to_string().chars().take(8).collect::<String>()),
                            id,
                            kind,
                        })
                        .collect(),
                    Err(error) => {
                        panel.status_message =
                            Some((format!("Cannot list credentials: {error:#}").into(), true));
                        Vec::new()
                    }
                };
                panel.shell.update(cx, |shell, cx| {
                    shell.set_credentials(choices, workflow_runtime::credentials::builtin_types(), cx)
                });
                cx.notify();
            }) {
                log::debug!("Workflow panel closed before credentials loaded: {error}");
            }
        }));
    }

    pub(super) fn apply_node_change(&mut self, node: &Node, cx: &mut Context<Self>) {
        let target = self
            .builder
            .document
            .as_mut()
            .and_then(|document| document.nodes.iter_mut().find(|other| other.id == node.id));
        let Some(target) = target else {
            self.status_message = Some((
                format!("Edit not saved: node {} is not in the open workflow", node.id).into(),
                true,
            ));
            cx.notify();
            return;
        };
        *target = node.clone();
        self.edit.edits += 1;
        if let Some(document) = self.builder.document.clone() {
            self.shell
                .update(cx, |shell, cx| shell.update_current_graph(document, cx));
        }
        self.edit.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            if let Err(error) = this.update(cx, |panel, cx| panel.flush_node_edits(cx)) {
                log::debug!("Workflow panel closed before saving: {error}");
            }
        }));
    }

    pub(super) fn flush_node_edits(&mut self, cx: &mut Context<Self>) {
        self.edit.timer = None;
        if self.edit.saving || !self.edit.dirty() {
            return;
        }
        let (Some(path), Some(previous), Some(document)) = (
            self.edit.path.clone(),
            self.builder.saved.clone(),
            self.builder.document.clone(),
        ) else {
            return;
        };
        let Some(revision) = document.revision.checked_add(1) else {
            self.status_message = Some(("Revision limit reached. Edits are not saved".into(), true));
            cx.notify();
            return;
        };
        let mut graph = document.clone();
        graph.revision = revision;
        let sent = self.edit.edits;
        self.edit.saving = true;
        // Not `submit_scoped`: a refresh must not drop the completion of a write that happened.
        let saved_path = path.clone();
        self.persistence.submit(
            cx,
            move || graph::save_open_workflow(&path, &previous, &graph),
            move |panel, result, cx| panel.finish_node_save(saved_path, sent, result, cx),
        );
    }

    fn finish_node_save(
        &mut self,
        path: PathBuf,
        sent: u64,
        result: Result<GraphV2>,
        cx: &mut Context<Self>,
    ) {
        self.edit.saving = false;
        let current = self.edit.path.as_ref() == Some(&path);
        match result {
            Ok(written) if current => {
                self.edit.saved_edits = sent;
                self.edit.save_failed = false;
                if self.edit.edits == sent {
                    self.builder.document = Some(written.clone());
                } else if let Some(document) = self.builder.document.as_mut() {
                    document.revision = written.revision;
                }
                self.builder.saved = Some(written);
                if self.status_message.as_ref().is_some_and(|(_, error)| *error) {
                    self.status_message = None;
                }
                if self.edit.dirty() {
                    self.flush_node_edits(cx);
                }
            }
            Ok(_) => {}
            Err(error) => {
                self.edit.save_failed = true;
                self.status_message =
                    Some((format!("Edit not saved: {error:#}").into(), true));
            }
        }
        cx.notify();
    }

    /// Adds a finished run to the Executions list.
    pub(super) fn record_run(
        &mut self,
        report: &RunReport,
        started_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.run_history.insert(
            0,
            n8n::RunRecord {
                id: report.run,
                status: report.status,
                started_ms,
                finished_ms: now_ms(),
                // The coordinator composes this from a node id and a fixed error enum.
                error: report.failure.clone(),
                steps: Vec::new(),
            },
        );
        self.run_history.truncate(RUN_HISTORY);
        let runs = self.run_history.clone();
        self.shell.update(cx, |shell, cx| shell.set_runs(runs, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::{Profile, TemplateStore};
    use gpui::{AppContext as _, Entity, TestAppContext, WeakEntity};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const WORKFLOW: &[u8] = br#"{"name":"Real","nodes":[
      {"parameters":{"url":"https://x.test","future":{"keep":1}},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[10,20],"id":"a","name":"Fetch","futureField":{"keep":true}}],
      "connections":{},"pinData":{"Fetch":[{"json":{"p":1}}]}}"#;

    struct Fixture {
        directory: tempfile::TempDir,
        panel: Entity<WorkflowPanel>,
        path: PathBuf,
        profile: Uuid,
        id: Uuid,
    }

    fn package() -> extension_host::WorkflowContribution {
        extension_host::WorkflowContribution {
            api_version: 2,
            version: "1.0.0".into(),
            digest: "0".repeat(64),
            entry: "workflow.json".into(),
            capabilities: Vec::new(),
            configuration: Arc::new(extension_host::WorkflowConfiguration {
                panel: String::new(),
                commands: BTreeMap::new(),
                palette: Vec::new(),
                templates: Vec::new(),
            }),
        }
    }

    fn fixture(cx: &mut TestAppContext) -> Result<Fixture> {
        // The credential listing runs on the Tokio runtime, outside GPUI's deterministic scheduler.
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            gpui_tokio::init(cx);
        });
        let directory = tempfile::tempdir()?;
        let root = directory.path().to_path_buf();
        let library = TemplateStore::bind(&root, &root, Profile::Personal)?;
        let profile = library.profile;
        let path = graph::import_n8n(&root, profile, WORKFLOW)?;
        let id = graph::open_n8n(&path, profile)?.id;
        let panel = cx.update(|cx| {
            cx.new(|cx| {
                WorkflowPanel::with_root(
                    WeakEntity::new_invalid(),
                    root.clone(),
                    Some(root.clone()),
                    root.clone(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel.builder.package = Some(package());
            panel.runtime_root = root.join("runtime");
        });
        Ok(Fixture {
            directory,
            panel,
            path,
            profile,
            id,
        })
    }

    fn open(fixture: &Fixture, cx: &mut TestAppContext) {
        fixture
            .panel
            .update(cx, |panel, cx| panel.select_workflow(fixture.id, cx));
        cx.run_until_parked();
    }

    fn shell(fixture: &Fixture, cx: &mut TestAppContext) -> Entity<n8n::WorkflowShell> {
        fixture.panel.read_with(cx, |panel, _| panel.shell().clone())
    }

    fn stored(path: &std::path::Path) -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn settle(cx: &mut TestAppContext) {
        cx.executor().advance_clock(SAVE_DELAY + Duration::from_millis(100));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn opening_a_workflow_feeds_the_shell_so_export_works(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            assert_eq!(shell.current_path(), Some(&fixture.path));
            shell.select("a".into(), cx);
            assert!(shell.node_model("a").is_some());
            assert!(shell.ndv_state().is_some_and(|state| state.error.is_none()));
            shell.open_transfer(n8n::TransferMode::Export, cx);
        });
        for _ in 0..200 {
            cx.run_until_parked();
            if !shell.read_with(cx, |shell, _| shell.credential_types().is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        shell.read_with(cx, |shell, _| {
            assert!(shell.credential_types().len() >= 4);
            assert!(shell.credential_choices().is_empty());
        });
        Ok(())
    }

    #[gpui::test]
    async fn ndv_edits_are_coalesced_then_persisted_with_unknown_keys(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let before = std::fs::read(&fixture.path)?;
        let credential = Uuid::new_v4();
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            for text in ["https://y", "https://y.t", "https://y.test"] {
                shell.edit_parameter_text("a", "url", text, cx);
            }
            shell.set_credential("a", Some(credential), cx);
            shell.set_notes("a", "remember", cx);
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&fixture.path)?, before, "no write per keystroke");
        settle(cx);

        let reloaded = graph::open_n8n(&fixture.path, fixture.profile)?;
        assert_eq!(reloaded.revision, 2, "five edits, one write");
        assert_eq!(reloaded.nodes[0].parameters["url"], "https://y.test");
        assert_eq!(reloaded.nodes[0].credential, Some(credential));
        let file = stored(&fixture.path)?;
        let original: serde_json::Value = serde_json::from_slice(WORKFLOW)?;
        assert_eq!(file["nodes"][0]["notes"], "remember");
        assert_eq!(file["nodes"][0]["futureField"], original["nodes"][0]["futureField"]);
        assert_eq!(file["nodes"][0]["parameters"]["future"], json!({"keep": 1}));
        assert_eq!(file["pinData"], original["pinData"]);
        fixture.panel.read_with(cx, |panel, _| {
            assert_eq!(panel.builder.document, panel.builder.saved);
            assert!(panel.status_message.is_none());
        });

        shell.update(cx, |shell, cx| shell.set_retry_on_fail("a", true, cx));
        settle(cx);
        assert!(graph::open_n8n(&fixture.path, fixture.profile)?.nodes[0].retry_on_fail);
        Ok(())
    }

    #[gpui::test]
    async fn closing_the_detail_panel_saves_without_waiting(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://closed.test", cx);
            shell.deselect(cx);
        });
        cx.run_until_parked();
        assert_eq!(
            stored(&fixture.path)?["nodes"][0]["parameters"]["url"],
            "https://closed.test"
        );
        Ok(())
    }

    #[gpui::test]
    async fn a_save_that_cannot_happen_is_shown_and_loses_nothing_on_disk(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let mut elsewhere = stored(&fixture.path)?;
        elsewhere["name"] = json!("Edited in another tool");
        std::fs::write(&fixture.path, serde_json::to_vec(&elsewhere)?)?;
        let external = std::fs::read(&fixture.path)?;
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://lost.test", cx);
        });
        settle(cx);
        assert_eq!(std::fs::read(&fixture.path)?, external);
        fixture.panel.read_with(cx, |panel, _| {
            let (message, is_error) = panel.status_message.clone().expect("status");
            assert!(is_error && message.contains("Edit not saved"), "{message}");
        });
        Ok(())
    }

    #[gpui::test]
    async fn unresolved_nodes_never_reach_persistence(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        let mut file = stored(&fixture.path)?;
        file["nodes"][0]["type"] = json!("acme.unknownThing");
        std::fs::write(&fixture.path, serde_json::to_vec(&file)?)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let before = std::fs::read(&fixture.path)?;
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            assert!(shell.node_model("a").is_some());
            assert!(shell.ndv_state().is_some_and(|state| state.error.is_some()));
            shell.edit_parameter_text("a", "url", "https://nope.test", cx);
        });
        settle(cx);
        assert_eq!(std::fs::read(&fixture.path)?, before);
        Ok(())
    }

    #[gpui::test]
    async fn installed_community_nodes_reach_the_palette_and_skips_are_shown(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        let runtime = fixture.directory.path().join("runtime");
        let package = fixture.directory.path().join("pkg");
        std::fs::create_dir_all(package.join("dist"))?;
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"n8n-nodes-fixture","version":"1.0.0","n8n":{"n8nNodesApiVersion":1,"nodes":["dist/Fixture.node.js"],"credentials":[]}}"#,
        )?;
        std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
        let manifest = workflow_runtime::community::install_into(&runtime, &package, fixture.profile)?;
        let kind = manifest.nodes[0].kind.clone();
        let broken = runtime
            .join(".wu-community")
            .join(fixture.profile.to_string())
            .join("broken");
        std::fs::create_dir_all(&broken)?;
        std::fs::write(broken.join("record.json"), "{")?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            shell.set_palette_query(&kind, cx);
            assert!(shell.palette_matches().contains(&kind));
        });
        fixture.panel.read_with(cx, |panel, _| {
            let notice = panel.catalog_notice.clone().expect("skipped notice");
            assert!(notice.contains("broken"), "{notice}");
        });
        Ok(())
    }

    #[gpui::test]
    async fn the_first_workflow_opens_once_the_layout_is_known(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        fixture.panel.update(cx, |panel, cx| panel.open_first_workflow(cx));
        cx.run_until_parked();
        fixture.panel.read_with(cx, |panel, _| {
            assert_eq!(panel.builder.document.as_ref().map(|graph| graph.id), Some(fixture.id));
        });
        Ok(())
    }

    #[gpui::test]
    async fn a_finished_run_appears_in_executions(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        let shell = shell(&fixture, cx);
        let run = Uuid::new_v4();
        fixture.panel.update(cx, |panel, cx| {
            let report = RunReport {
                run,
                status: workflow_core::RunStatus::Failed,
                diffs: Vec::new(),
                failure: Some("a · Denied".into()),
            };
            panel.record_run(&report, now_ms() - 1500, cx);
        });
        shell.read_with(cx, |shell, _| {
            let rows = shell.execution_rows();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].run, run);
            assert_eq!(rows[0].status, workflow_core::RunStatus::Failed);
            assert!(rows[0].duration_ms >= 1500);
        });
        Ok(())
    }
}
