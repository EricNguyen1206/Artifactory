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

const NOTICE_ENTRIES: usize = 3;
const NOTICE_ENTRY_CHARS: usize = 120;

/// Skipped records come from files on disk, so the notice shows a count and a bounded sample.
pub(super) fn skipped_notice(skipped: &[String]) -> Option<gpui::SharedString> {
    if skipped.is_empty() {
        return None;
    }
    let shown: Vec<String> = skipped
        .iter()
        .take(NOTICE_ENTRIES)
        .map(|entry| {
            let mut text: String = entry.chars().take(NOTICE_ENTRY_CHARS).collect();
            if entry.chars().nth(NOTICE_ENTRY_CHARS).is_some() {
                text.push('\u{2026}');
            }
            text
        })
        .collect();
    let more = skipped.len().saturating_sub(shown.len());
    Some(
        format!(
            "{} installed community node record(s) were skipped: {}{}",
            skipped.len(),
            shown.join("; "),
            if more > 0 {
                format!("; and {more} more")
            } else {
                String::new()
            }
        )
        .into(),
    )
}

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
        let Some((profile, workspace)) = self
            .builder
            .library
            .as_ref()
            .map(|library| (library.profile, library.workspace))
        else {
            self.status_message = Some(("Choose a profile before opening a workflow".into(), true));
            cx.notify();
            return;
        };
        self.edit.opening = true;
        let runtime_root = self.runtime_root.clone();
        self.submit_scoped(
            cx,
            move || {
                let graph = graph::open_for_editing(&path, profile, workspace)?;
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
        let first = self
            .visible_workflows()
            .into_iter()
            .next()
            .map(|(id, _)| id);
        if let Some(id) = first {
            self.select_workflow(id, cx);
            return;
        }
        // The library belongs to this profile and workspace, so its legacy files do too.
        let legacy = self.workflows.iter().find_map(|document| match document {
            Document::Legacy(legacy) => Some(legacy.id),
            _ => None,
        });
        if let Some(id) = legacy
            && self.pending_upgrade.is_none()
        {
            self.legacy_upgrade_path = Some(self.workflows_dir.join(format!("{id}.json")));
            self.status_message = Some((
                "This library only has legacy workflows. Review the upgrade to open them here."
                    .into(),
                false,
            ));
            self.shell
                .update(cx, |shell, cx| shell.open_upgrade_of_unopened_workflow(cx));
            cx.notify();
        }
    }

    /// Edits that a different workflow replacing the open one would lose. After a failed save
    /// they are already reported, and the user must be able to move on.
    pub(super) fn pending_edits(&self) -> bool {
        self.builder.document.is_some() && self.edit.dirty() && !self.edit.save_failed
    }

    pub(super) fn reset_open_workflow(&mut self, cx: &mut Context<Self>) {
        self.edit = EditState::default();
        self.builder.blocked.clear();
        self.run_history.clear();
        self.catalog_notice = None;
        self.shell.update(cx, |shell, cx| {
            shell.set_current_workflow(None, cx);
            shell.set_runs(Vec::new(), cx);
            shell.set_nodes(Vec::new(), cx);
            shell.set_node_models(Vec::new(), cx);
        });
    }

    /// Workflows the library may open: its profile, and its workspace or none.
    pub(super) fn visible_workflows(&self) -> Vec<(Uuid, String)> {
        let Some(library) = self.builder.library.as_ref() else {
            return Vec::new();
        };
        self.workflows
            .iter()
            .filter_map(|document| {
                graph::editable_entry(document, library.profile, library.workspace)
            })
            .collect()
    }

    /// Binds a library; a different profile or workspace drops everything shown for the old one.
    pub(super) fn rebind_library(
        &mut self,
        library: Option<crate::templates::TemplateStore>,
        cx: &mut Context<Self>,
    ) {
        self.flush_node_edits(cx);
        if self.builder.bind_library(library) {
            self.reset_open_workflow(cx);
        }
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
        self.builder.blocked = match &report {
            ImportReport::Blocked(nodes) | ImportReport::Loops { blocked: nodes, .. } => {
                nodes.iter().cloned().collect()
            }
            _ => Default::default(),
        };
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
        self.catalog_notice = skipped_notice(&skipped);
        self.shell.update(cx, |shell, cx| {
            shell.set_catalog(&catalog, cx);
            shell.set_nodes(graph.nodes.iter().map(|node| node.id.clone()).collect(), cx);
            // Models equal up to `source` are treated as unchanged, so a different
            // workflow must start from none or it would keep the previous file's `source`.
            shell.set_node_models(Vec::new(), cx);
            shell.set_node_models(graph.nodes.clone(), cx);
            shell.set_current_workflow(Some((path, graph)), cx);
            shell.set_import_report(report, cx);
            shell.set_runs(Vec::new(), cx);
        });
        self.load_credentials(cx);
        cx.notify();
    }

    /// Names and kinds only. Stored secrets stay in the keyring. Linked credentials are only
    /// checked for an API key here, and the key is never returned.
    fn load_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.builder.library.as_ref().map(|library| library.profile) else {
            return;
        };
        let runtime_root = self.runtime_root.clone();
        let sources = self.linked_sources.clone();
        let listing = gpui_tokio::Tokio::spawn_result(cx, async move {
            let stored = workflow_runtime::credentials::list_kinds(&runtime_root, profile).await?;
            let linked = sources
                .map(|sources| workflow_runtime::linked::list(&sources, &runtime_root, profile))
                .unwrap_or_default();
            Ok((stored, linked))
        });
        self.edit.credentials = Some(cx.spawn(async move |this, cx| {
            let result = listing.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                let choices = match result {
                    Ok((stored, linked)) => stored
                        .into_iter()
                        .map(|(id, kind)| n8n::CredentialChoice {
                            name: format!(
                                "{kind} ({})",
                                id.to_string().chars().take(8).collect::<String>()
                            ),
                            id,
                            kind,
                            linked: None,
                        })
                        .chain(linked.into_iter().map(|entry| n8n::CredentialChoice {
                            id: entry.id,
                            name: entry.label,
                            kind: "linked".into(),
                            linked: Some(n8n::LinkedState {
                                tool: entry.tool.into(),
                                has_api_key: entry.has_api_key,
                                allowed: entry.allowed,
                            }),
                        }))
                        .collect(),
                    Err(error) => {
                        panel.status_message =
                            Some((format!("Cannot list credentials: {error:#}").into(), true));
                        Vec::new()
                    }
                };
                panel.shell.update(cx, |shell, cx| {
                    shell.set_credentials(
                        choices,
                        workflow_runtime::credentials::builtin_types(),
                        cx,
                    )
                });
                cx.notify();
            }) {
                log::debug!("Workflow panel closed before credentials loaded: {error}");
            }
        }));
    }

    /// The user confirmed that this profile may read the tool's credentials.
    pub(super) fn allow_linked_credential(&mut self, tool: &str, cx: &mut Context<Self>) {
        let Some(profile) = self.builder.library.as_ref().map(|library| library.profile) else {
            return;
        };
        match workflow_runtime::linked::allow(&self.runtime_root, profile, tool) {
            Ok(()) => self.load_credentials(cx),
            Err(error) => {
                self.status_message = Some((
                    format!("Cannot save your permission: {error:#}").into(),
                    true,
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn apply_node_change(&mut self, node: &Node, cx: &mut Context<Self>) {
        let target = self
            .builder
            .document
            .as_mut()
            .and_then(|document| document.nodes.iter_mut().find(|other| other.id == node.id));
        let Some(target) = target else {
            self.status_message = Some((
                format!(
                    "Edit not saved: node {} is not in the open workflow",
                    node.id
                )
                .into(),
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
            self.edit.save_failed = true;
            self.status_message = Some((
                "Edit not saved: no workflow file is open to save to".into(),
                true,
            ));
            cx.notify();
            return;
        };
        let Some(revision) = document.revision.checked_add(1) else {
            self.status_message =
                Some(("Revision limit reached. Edits are not saved".into(), true));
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
        // A save that finishes after a switch of workflow, profile or workspace must not put
        // its graph back.
        let current = self.edit.path.as_ref() == Some(&path)
            && self.builder.library.as_ref().is_some_and(|library| {
                result
                    .as_ref()
                    .ok()
                    .is_none_or(|written| library.profile == written.profile)
            })
            && self.builder.document.as_ref().is_some_and(|document| {
                result.as_ref().ok().is_none_or(|written| {
                    document.id == written.id && document.profile == written.profile
                })
            });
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
                if self
                    .status_message
                    .as_ref()
                    .is_some_and(|(_, error)| *error)
                {
                    self.status_message = None;
                }
                if self.edit.dirty() {
                    self.flush_node_edits(cx);
                }
            }
            Ok(_) => {}
            Err(error) => {
                self.edit.save_failed = current;
                self.status_message = Some((format!("Edit not saved: {error:#}").into(), true));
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
    use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, WeakEntity};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const WORKFLOW: &[u8] = br#"{"name":"Real","nodes":[
      {"parameters":{"url":"https://x.test","future":{"keep":1}},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[10,20],"id":"a","name":"Fetch","futureField":{"keep":true}}],
      "connections":{},"pinData":{"Fetch":[{"json":{"p":1}}]}}"#;

    const WORKFLOW_NAMED: &str = r#"{"name":"NAME","nodes":[
      {"parameters":{"url":"https://x.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[0,0],"id":"a","name":"Fetch"}],
      "connections":{}}"#;

    const SECOND: &[u8] = br#"{"name":"Second","nodes":[
      {"parameters":{"url":"https://second.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[0,0],"id":"b","name":"Other"}],
      "connections":{}}"#;

    struct Fixture {
        hidden: Vec<Uuid>,
        directory: tempfile::TempDir,
        panel: Entity<WorkflowPanel>,
        path: PathBuf,
        profile: Uuid,
        workspace: Uuid,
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
        let workspace = library.workspace;
        let path = graph::import_n8n(&root, profile, workspace, WORKFLOW)?;
        let id = graph::open_n8n(&path, profile)?.id;
        let other_profile = graph::import_n8n(&root, Uuid::new_v4(), workspace, SECOND)?;
        let other_workspace = graph::import_n8n(&root, profile, workspace, SECOND)?;
        let mut moved = stored(&other_workspace)?;
        moved["wu"]["workspace"] = json!(Uuid::new_v4());
        std::fs::write(&other_workspace, serde_json::to_vec(&moved)?)?;
        let hidden = vec![
            graph::open_n8n(&other_profile, profile)?.id,
            graph::open_n8n(&other_workspace, profile)?.id,
        ];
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
            hidden,
            directory,
            panel,
            path,
            profile,
            workspace,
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
        fixture
            .panel
            .read_with(cx, |panel, _| panel.shell().clone())
    }

    fn stored(path: &std::path::Path) -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn settle(cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(SAVE_DELAY + Duration::from_millis(100));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn opening_a_workflow_feeds_the_shell_so_export_works(cx: &mut TestAppContext) {
        opening_a_workflow_feeds_the_shell_so_export_works_checked(cx)
            .await
            .expect("opening_a_workflow_feeds_the_shell_so_export_works");
    }

    async fn opening_a_workflow_feeds_the_shell_so_export_works_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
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

    fn wait_for_credentials(
        shell: &Entity<n8n::WorkflowShell>,
        cx: &mut TestAppContext,
        ready: impl Fn(&[n8n::CredentialChoice]) -> bool,
    ) {
        for _ in 0..200 {
            cx.run_until_parked();
            if shell.read_with(cx, |shell, _| ready(shell.credential_choices())) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    async fn linked_credentials_are_listed_without_values_and_need_permission(
        cx: &mut TestAppContext,
    ) {
        const KEY: &str = "sk-panel-fixture-key-777";
        let fixture = fixture(cx).expect("fixture");
        let home = tempfile::tempdir().expect("home");
        let codex = home.path().join(".codex");
        std::fs::create_dir_all(&codex).expect("codex dir");
        std::fs::write(
            codex.join("auth.json"),
            format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}"#),
        )
        .expect("auth");
        let claude = home.path().join(".claude");
        std::fs::create_dir_all(&claude).expect("claude dir");
        std::fs::write(
            claude.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"oauth-fixture"}}"#,
        )
        .expect("credentials");
        fixture.panel.update(cx, |panel, _| {
            panel.linked_sources = Some(agent_harness::api_keys::Sources {
                claude_config_file: home.path().join(".claude.json"),
                claude_credentials_file: claude.join(".credentials.json"),
                codex_auth_file: codex.join("auth.json"),
                opencode_auth_file: home.path().join("opencode").join("auth.json"),
                env: Arc::new(|_| None),
            });
        });
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        wait_for_credentials(&shell, cx, |choices| choices.len() == 2);
        shell.read_with(cx, |shell, _| {
            let choices = shell.credential_choices();
            let names: Vec<&str> = choices.iter().map(|choice| choice.name.as_str()).collect();
            assert_eq!(names, ["Claude Code · no API key", "Codex · API key"]);
            let states: Vec<_> = choices
                .iter()
                .map(|choice| {
                    choice
                        .linked
                        .as_ref()
                        .map(|linked| (linked.has_api_key, linked.allowed))
                })
                .collect();
            assert_eq!(states, [Some((false, false)), Some((true, false))]);
            assert!(!format!("{choices:?}").contains(KEY));
        });

        shell.update(cx, |shell, cx| shell.allow_linked("codex", cx));
        wait_for_credentials(&shell, cx, |choices| {
            choices
                .iter()
                .any(|choice| choice.linked.as_ref().is_some_and(|linked| linked.allowed))
        });
        shell.read_with(cx, |shell, _| {
            let allowed: Vec<&str> = shell
                .credential_choices()
                .iter()
                .filter(|choice| choice.linked.as_ref().is_some_and(|linked| linked.allowed))
                .map(|choice| choice.name.as_str())
                .collect();
            assert_eq!(allowed, ["Codex · API key"]);
        });
        let runtime_root = fixture
            .panel
            .read_with(cx, |panel, _| panel.runtime_root.clone());
        let consent = std::fs::read_to_string(
            runtime_root
                .join("linked_consent")
                .join(format!("{}.json", fixture.profile)),
        )
        .expect("consent file");
        assert_eq!(consent, r#"["codex"]"#);
        assert!(!consent.contains(KEY));
    }

    #[gpui::test]
    async fn ndv_edits_are_coalesced_then_persisted_with_unknown_keys(cx: &mut TestAppContext) {
        ndv_edits_are_coalesced_then_persisted_with_unknown_keys_checked(cx)
            .await
            .expect("ndv_edits_are_coalesced_then_persisted_with_unknown_keys");
    }

    async fn ndv_edits_are_coalesced_then_persisted_with_unknown_keys_checked(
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
        assert_eq!(
            std::fs::read(&fixture.path)?,
            before,
            "no write per keystroke"
        );
        settle(cx);

        let reloaded = graph::open_n8n(&fixture.path, fixture.profile)?;
        assert_eq!(reloaded.revision, 2, "five edits, one write");
        assert_eq!(reloaded.nodes[0].parameters["url"], "https://y.test");
        assert_eq!(reloaded.nodes[0].credential, Some(credential));
        let file = stored(&fixture.path)?;
        let original: serde_json::Value = serde_json::from_slice(WORKFLOW)?;
        assert_eq!(file["nodes"][0]["notes"], "remember");
        assert_eq!(
            file["nodes"][0]["futureField"],
            original["nodes"][0]["futureField"]
        );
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
    async fn closing_the_detail_panel_saves_without_waiting(cx: &mut TestAppContext) {
        closing_the_detail_panel_saves_without_waiting_checked(cx)
            .await
            .expect("closing_the_detail_panel_saves_without_waiting");
    }

    async fn closing_the_detail_panel_saves_without_waiting_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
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
    async fn a_save_that_cannot_happen_is_shown_and_loses_nothing_on_disk(cx: &mut TestAppContext) {
        a_save_that_cannot_happen_is_shown_and_loses_nothing_on_disk_checked(cx)
            .await
            .expect("a_save_that_cannot_happen_is_shown_and_loses_nothing_on_disk");
    }

    async fn a_save_that_cannot_happen_is_shown_and_loses_nothing_on_disk_checked(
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
    async fn unresolved_nodes_never_reach_persistence(cx: &mut TestAppContext) {
        unresolved_nodes_never_reach_persistence_checked(cx)
            .await
            .expect("unresolved_nodes_never_reach_persistence");
    }

    async fn unresolved_nodes_never_reach_persistence_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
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
    ) {
        installed_community_nodes_reach_the_palette_and_skips_are_shown_checked(cx)
            .await
            .expect("installed_community_nodes_reach_the_palette_and_skips_are_shown");
    }

    async fn installed_community_nodes_reach_the_palette_and_skips_are_shown_checked(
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
        let manifest =
            workflow_runtime::community::install_into(&runtime, &package, fixture.profile)?;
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
    async fn the_first_workflow_opens_once_the_layout_is_known(cx: &mut TestAppContext) {
        the_first_workflow_opens_once_the_layout_is_known_checked(cx)
            .await
            .expect("the_first_workflow_opens_once_the_layout_is_known");
    }

    async fn the_first_workflow_opens_once_the_layout_is_known_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        fixture
            .panel
            .update(cx, |panel, cx| panel.open_first_workflow(cx));
        cx.run_until_parked();
        fixture.panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.builder.document.as_ref().map(|graph| graph.id),
                Some(fixture.id)
            );
        });
        Ok(())
    }

    fn library_panel(
        cx: &mut TestAppContext,
        root: &std::path::Path,
    ) -> Result<Entity<WorkflowPanel>> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            gpui_tokio::init(cx);
        });
        let panel = cx.update(|cx| {
            cx.new(|cx| {
                WorkflowPanel::with_root(
                    WeakEntity::new_invalid(),
                    root.to_path_buf(),
                    Some(root.to_path_buf()),
                    root.to_path_buf(),
                    cx,
                )
            })
        });
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel.builder.package = Some(package());
            panel.runtime_root = root.join("runtime");
        });
        Ok(panel)
    }

    fn settle_until(
        cx: &mut TestAppContext,
        panel: &Entity<WorkflowPanel>,
        done: impl Fn(&WorkflowPanel) -> bool,
    ) {
        for _ in 0..300 {
            cx.run_until_parked();
            if panel.read_with(cx, |panel, _| done(panel)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn legacy_workflow(name: &str) -> workflow_core::WorkflowGraph {
        let mut legacy = workflow_core::WorkflowGraph::template_agents_skill_loop();
        legacy.id = Uuid::new_v4();
        legacy.name = name.into();
        // A condition gate does not survive the upgrade round trip yet (listed open).
        legacy
            .nodes
            .retain(|node| !matches!(node.kind, workflow_core::NodeKind::ConditionLoop { .. }));
        let kept: Vec<String> = legacy.nodes.iter().map(|node| node.id.clone()).collect();
        legacy
            .edges
            .retain(|edge| kept.contains(&edge.from) && kept.contains(&edge.to));
        for edge in &mut legacy.edges {
            edge.branch = workflow_core::EdgeBranch::Always;
        }
        legacy
    }

    #[gpui::test]
    async fn a_library_with_only_legacy_files_offers_the_upgrade(cx: &mut TestAppContext) {
        legacy_only_library_checked(cx)
            .await
            .expect("legacy_only_library");
    }

    async fn legacy_only_library_checked(cx: &mut TestAppContext) -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let library = TemplateStore::bind(root, root, Profile::Personal)?;
        let mine = legacy_workflow("Mine");
        graph::save_workflow(root, &mine)?;
        // Another library (another profile or workspace) keeps its own directory.
        let foreign = tempfile::tempdir()?;
        TemplateStore::bind(foreign.path(), foreign.path(), Profile::Company)?;
        graph::save_workflow(foreign.path(), &legacy_workflow("Aaa foreign"))?;
        // An n8n file of another profile must not count as an openable workflow either.
        graph::import_n8n(root, Uuid::new_v4(), library.workspace, SECOND)?;
        let panel = library_panel(cx, root)?;
        let shell = panel.read_with(cx, |panel, _| panel.shell().clone());
        panel.update(cx, |panel, cx| panel.open_first_workflow(cx));
        settle_until(cx, &panel, |panel| panel.pending_upgrade.is_some());
        let path = root.join(format!("{}.json", mine.id));
        panel.read_with(cx, |panel, _| {
            let preview = panel.pending_upgrade.as_ref().expect("upgrade preview");
            assert_eq!(preview.path(), path);
            assert!(panel.builder.document.is_none());
            let (message, is_error) = panel.status_message.clone().expect("status");
            assert!(!is_error && message.contains("legacy"), "{message}");
        });
        shell.read_with(cx, |shell, _| assert!(shell.transfer_is_open()));

        panel.update(cx, |panel, cx| panel.confirm_n8n_upgrade(cx));
        settle_until(cx, &panel, |panel| panel.builder.document.is_some());
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.builder.document.as_ref().map(|graph| graph.id),
                Some(mine.id)
            );
        });
        assert!(path.with_extension("v1.bak").exists());
        assert!(matches!(
            graph::read_document(&std::fs::read(&path)?)?,
            workflow_core::Document::N8n(_)
        ));
        let foreign_files: Vec<_> = std::fs::read_dir(foreign.path())?.collect();
        assert!(
            foreign_files
                .iter()
                .flatten()
                .all(|entry| !entry.path().to_string_lossy().ends_with(".bak"))
        );
        Ok(())
    }

    #[gpui::test]
    async fn a_hidden_workflow_that_sorts_first_is_skipped(cx: &mut TestAppContext) {
        hidden_first_checked(cx).await.expect("hidden_first");
    }

    async fn hidden_first_checked(cx: &mut TestAppContext) -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let library = TemplateStore::bind(root, root, Profile::Personal)?;
        let hidden = WORKFLOW_NAMED.replace("NAME", "Aaa hidden");
        let other = graph::import_n8n(root, Uuid::new_v4(), library.workspace, hidden.as_bytes())?;
        let shown = WORKFLOW_NAMED.replace("NAME", "Zzz shown");
        let mine = graph::import_n8n(root, library.profile, library.workspace, shown.as_bytes())?;
        let (other_id, mine_id) = (
            graph::open_n8n(&other, Uuid::new_v4()).map(|graph| graph.id)?,
            graph::open_n8n(&mine, library.profile)?.id,
        );
        let panel = library_panel(cx, root)?;
        panel.read_with(cx, |panel, _| {
            let names: Vec<String> = panel
                .workflows
                .iter()
                .map(|d| d.name().to_owned())
                .collect();
            assert_eq!(names.first().map(String::as_str), Some("Aaa hidden"));
            let visible = panel.visible_workflows();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].0, mine_id);
            assert_ne!(visible[0].0, other_id);
        });
        panel.update(cx, |panel, cx| panel.open_first_workflow(cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.builder.document.as_ref().map(|graph| graph.id),
                Some(mine_id)
            );
            assert!(panel.pending_upgrade.is_none());
        });
        Ok(())
    }

    #[gpui::test]
    async fn a_finished_run_appears_in_executions(cx: &mut TestAppContext) {
        a_finished_run_appears_in_executions_checked(cx)
            .await
            .expect("a_finished_run_appears_in_executions");
    }

    async fn a_finished_run_appears_in_executions_checked(cx: &mut TestAppContext) -> Result<()> {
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

    #[gpui::test]
    async fn the_focused_editor_survives_the_save_that_follows_typing(cx: &mut TestAppContext) {
        the_focused_editor_survives_the_save_that_follows_typing_checked(cx)
            .await
            .expect("the_focused_editor_survives_the_save_that_follows_typing");
    }

    async fn the_focused_editor_survives_the_save_that_follows_typing_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            gpui_tokio::init(cx);
            n8n::bind_keys(cx);
        });
        let directory = tempfile::tempdir()?;
        let root = directory.path().to_path_buf();
        let library = TemplateStore::bind(&root, &root, Profile::Personal)?;
        let path = graph::import_n8n(&root, library.profile, library.workspace, WORKFLOW)?;
        let id = graph::open_n8n(&path, library.profile)?.id;
        let (panel, cx) = cx.add_window_view(|_, cx| {
            let mut panel = WorkflowPanel::with_root(
                WeakEntity::new_invalid(),
                root.clone(),
                Some(root.clone()),
                root.clone(),
                cx,
            );
            panel.builder.package = Some(package());
            panel.runtime_root = root.join("runtime");
            panel
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.select_workflow(id, cx));
        cx.run_until_parked();
        let shell = panel.read_with(cx, |panel, _| panel.shell().clone());
        shell.update(cx, |shell, cx| shell.select("a".into(), cx));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let editor = shell
            .read_with(cx, |shell, _| shell.parameter_editor("url").cloned())
            .expect("url editor");
        let handle = editor.read_with(cx, |editor, cx| editor.focus_handle(cx));
        cx.update(|window, cx| window.focus(&handle, cx));
        cx.simulate_keystrokes("x");
        settle(cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let after = shell
            .read_with(cx, |shell, _| shell.parameter_editor("url").cloned())
            .expect("url editor after save");
        assert_eq!(
            after.entity_id(),
            editor.entity_id(),
            "editor rebuilt by the save"
        );
        assert!(cx.update(|window, _| handle.is_focused(window)));
        cx.simulate_keystrokes("y");
        shell.read_with(cx, |shell, _| {
            assert_eq!(
                shell.node_model("a").expect("node").parameters["url"],
                "https://x.testxy"
            );
        });
        Ok(())
    }

    #[test]
    fn the_skipped_notice_is_bounded() {
        assert!(skipped_notice(&[]).is_none());
        let records: Vec<String> = (0..10)
            .map(|index| format!("{index}{}", "x".repeat(5000)))
            .collect();
        let notice = skipped_notice(&records).expect("notice");
        assert!(notice.len() < 600, "{}", notice.len());
        assert!(notice.contains("10 installed") && notice.contains("7 more"));
    }

    #[gpui::test]
    async fn empty_states_say_when_run_data_is_unavailable(cx: &mut TestAppContext) {
        empty_states_say_when_run_data_is_unavailable_checked(cx)
            .await
            .expect("empty_states_say_when_run_data_is_unavailable");
    }

    async fn empty_states_say_when_run_data_is_unavailable_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        let shell = shell(&fixture, cx);
        shell.read_with(cx, |shell, _| {
            assert!(shell.no_items_message().contains("Run the workflow"));
        });
        fixture.panel.update(cx, |panel, cx| {
            let report = RunReport {
                run: Uuid::new_v4(),
                status: workflow_core::RunStatus::Succeeded,
                diffs: Vec::new(),
                failure: None,
            };
            panel.record_run(&report, now_ms(), cx);
        });
        shell.read_with(cx, |shell, _| {
            assert_eq!(
                shell.no_items_message(),
                "Item data is not available for this run."
            );
        });
        Ok(())
    }

    #[gpui::test]
    async fn editing_the_second_workflow_keeps_its_own_unknown_keys(cx: &mut TestAppContext) {
        editing_the_second_workflow_keeps_its_own_unknown_keys_checked(cx)
            .await
            .expect("editing_the_second_workflow_keeps_its_own_unknown_keys");
    }

    async fn editing_the_second_workflow_keeps_its_own_unknown_keys_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        let sibling = std::str::from_utf8(WORKFLOW)?.replace("futureField", "siblingField");
        let sibling_path = graph::import_n8n(
            fixture.directory.path(),
            fixture.profile,
            fixture.workspace,
            sibling.as_bytes(),
        )?;
        let sibling_id = graph::open_n8n(&sibling_path, fixture.profile)?.id;
        open(&fixture, cx);
        fixture
            .panel
            .update(cx, |panel, cx| panel.select_workflow(sibling_id, cx));
        cx.run_until_parked();
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://sibling.test", cx);
        });
        settle(cx);
        let file = stored(&sibling_path)?;
        assert_eq!(
            file["nodes"][0]["parameters"]["url"],
            "https://sibling.test"
        );
        assert_eq!(file["nodes"][0]["siblingField"], json!({"keep": true}));
        assert!(file["nodes"][0].get("futureField").is_none());
        Ok(())
    }

    #[gpui::test]
    async fn the_canvas_blocked_set_comes_from_the_import_report(cx: &mut TestAppContext) {
        the_canvas_blocked_set_comes_from_the_import_report_checked(cx)
            .await
            .expect("the_canvas_blocked_set_comes_from_the_import_report");
    }

    async fn the_canvas_blocked_set_comes_from_the_import_report_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        let workflow = br#"{"name":"Blocked","nodes":[
          {"parameters":{},"type":"vendor.mystery","typeVersion":1,"position":[0,0],"id":"u","name":"Mystery"},
          {"parameters":{"url":"https://x.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[200,0],"id":"d","name":"Down"},
          {"parameters":{"url":"https://x.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[400,0],"id":"e","name":"Further"},
          {"parameters":{"url":"https://x.test"},"type":"n8n-nodes-base.httpRequest","typeVersion":4,"position":[0,200],"id":"s","name":"Aside"}],
          "connections":{"Mystery":{"main":[[{"node":"Down","type":"main","index":0}]]},
                         "Down":{"main":[[{"node":"Further","type":"main","index":0}]]}}}"#;
        let path = graph::import_n8n(
            fixture.directory.path(),
            fixture.profile,
            fixture.workspace,
            workflow,
        )?;
        let id = graph::open_n8n(&path, fixture.profile)?.id;
        fixture
            .panel
            .update(cx, |panel, cx| panel.select_workflow(id, cx));
        cx.run_until_parked();
        fixture.panel.read_with(cx, |panel, _| {
            let mut blocked: Vec<_> = panel.builder.blocked.iter().cloned().collect();
            blocked.sort();
            assert_eq!(
                blocked,
                ["d", "e"],
                "downstream only; the unresolved node has its own style"
            );
        });
        open(&fixture, cx);
        fixture
            .panel
            .read_with(cx, |panel, _| assert!(panel.builder.blocked.is_empty()));
        Ok(())
    }

    #[gpui::test]
    async fn workflows_outside_the_library_cannot_be_opened(cx: &mut TestAppContext) {
        workflows_outside_the_library_cannot_be_opened_checked(cx)
            .await
            .expect("workflows_outside_the_library_cannot_be_opened");
    }

    async fn workflows_outside_the_library_cannot_be_opened_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        for hidden in &fixture.hidden {
            fixture
                .panel
                .update(cx, |panel, cx| panel.select_workflow(*hidden, cx));
            cx.run_until_parked();
            fixture.panel.read_with(cx, |panel, _| {
                assert_eq!(
                    panel.builder.document.as_ref().map(|graph| graph.id),
                    Some(fixture.id)
                );
                let (message, is_error) = panel.status_message.clone().expect("status");
                assert!(
                    is_error && message.contains("Cannot open workflow"),
                    "{message}"
                );
            });
        }
        Ok(())
    }

    #[gpui::test]
    async fn a_new_library_drops_the_open_workflow(cx: &mut TestAppContext) {
        a_new_library_drops_the_open_workflow_checked(cx)
            .await
            .expect("a_new_library_drops_the_open_workflow");
    }

    async fn a_new_library_drops_the_open_workflow_checked(cx: &mut TestAppContext) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let other = tempfile::tempdir()?;
        let library = TemplateStore::bind(other.path(), other.path(), Profile::Company)?;
        fixture
            .panel
            .update(cx, |panel, cx| panel.rebind_library(Some(library), cx));
        fixture.panel.read_with(cx, |panel, _| {
            assert!(panel.builder.document.is_none());
            assert!(panel.edit.path.is_none());
        });
        shell.read_with(cx, |shell, _| {
            assert!(shell.current_path().is_none());
            assert!(shell.node_model("a").is_none());
        });
        Ok(())
    }

    #[gpui::test]
    async fn a_save_finishing_after_a_library_switch_restores_nothing(cx: &mut TestAppContext) {
        a_save_finishing_after_a_library_switch_restores_nothing_checked(cx)
            .await
            .expect("a_save_finishing_after_a_library_switch_restores_nothing");
    }

    async fn a_save_finishing_after_a_library_switch_restores_nothing_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx)?;
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://late.test", cx);
        });
        let other = tempfile::tempdir()?;
        let library = TemplateStore::bind(other.path(), other.path(), Profile::Company)?;
        fixture.panel.update(cx, |panel, cx| {
            panel.flush_node_edits(cx);
            panel.rebind_library(Some(library), cx);
        });
        cx.run_until_parked();
        fixture.panel.read_with(cx, |panel, _| {
            assert!(panel.builder.document.is_none());
            assert!(panel.builder.saved.is_none());
        });
        shell.read_with(cx, |shell, _| assert!(shell.current_path().is_none()));
        Ok(())
    }
    const TRIGGER_TO_SET: &[u8] = br#"{"name":"Plain","nodes":[
      {"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t","name":"Trigger"},
      {"parameters":{"values":{"string":[{"name":"a","value":"x"}]}},"type":"n8n-nodes-base.set","typeVersion":1,"position":[200,0],"id":"s","name":"Set"}],
      "connections":{"Trigger":{"main":[[{"node":"Set","type":"main","index":0}]]}}}"#;

    #[gpui::test]
    async fn an_imported_plain_n8n_file_launches_from_the_shell(cx: &mut TestAppContext) {
        an_imported_plain_n8n_file_launches_from_the_shell_checked(cx)
            .await
            .expect("an_imported_plain_n8n_file_launches_from_the_shell");
    }

    async fn an_imported_plain_n8n_file_launches_from_the_shell_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            gpui_tokio::init(cx);
        });
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().to_path_buf();
        let library = TemplateStore::bind(&root, &root, Profile::Personal).expect("library");
        let workspace = library.workspace;
        let path =
            graph::import_n8n(&root, library.profile, workspace, TRIGGER_TO_SET).expect("import");
        let id = graph::open_n8n(&path, library.profile).expect("open").id;
        let (panel, cx) = cx.add_window_view(|_, cx| {
            let mut panel = WorkflowPanel::with_root(
                WeakEntity::new_invalid(),
                root.clone(),
                Some(root.clone()),
                root.clone(),
                cx,
            );
            let mut run_package = package();
            run_package.capabilities = vec!["run".into()];
            panel.builder.package = Some(run_package);
            panel.builder.enabled = true;
            panel.runtime_root = root.join("runtime");
            panel
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.select_workflow(id, cx));
        cx.run_until_parked();
        let launch = panel
            .read_with(cx, |panel, _| panel.builder.launch(&panel.runtime_root))
            .expect("an imported n8n workflow validates for launch");
        let approved = crate::client::ApprovedRun::new(launch, root.clone(), None)
            .expect("the launch is approved");
        assert_eq!(approved.scope.workspace, workspace);
        for (node, trusted) in [("t", true), ("s", true)] {
            let grant = approved
                .grant(Uuid::new_v4(), Uuid::new_v4(), node)
                .expect("grant");
            assert!(grant.valid_trust() && trusted, "{node}");
        }
        Ok(())
    }

    #[gpui::test]
    async fn a_new_draft_in_the_shell_layout_does_not_keep_the_previous_edit_state(
        cx: &mut TestAppContext,
    ) {
        a_new_draft_in_the_shell_layout_does_not_keep_the_previous_edit_state_checked(cx)
            .await
            .expect("a_new_draft_in_the_shell_layout_does_not_keep_the_previous_edit_state");
    }

    async fn a_new_draft_in_the_shell_layout_does_not_keep_the_previous_edit_state_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx).expect("fixture");
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let executor = cx.executor();
        let window = cx.add_empty_window();
        let panel = fixture.panel.clone();
        let new_workflow = |window: &mut gpui::VisualTestContext| {
            window.update(|window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.builder.enabled = true;
                    panel.new_workflow(window, cx)
                })
            })
        };

        shell.update(window, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://before-draft.test", cx);
        });
        new_workflow(&mut *window);
        fixture.panel.read_with(window, |panel, _| {
            assert_eq!(
                panel.status_message.as_ref().map(|(text, _)| text.as_ref()),
                Some("Save the open draft first")
            );
        });
        executor.advance_clock(SAVE_DELAY + Duration::from_millis(100));
        window.run_until_parked();
        assert_eq!(
            stored(&fixture.path).expect("stored file")["nodes"][0]["parameters"]["url"],
            "https://before-draft.test"
        );

        new_workflow(&mut *window);
        window.run_until_parked();
        fixture.panel.read_with(window, |panel, _| {
            assert!(panel.edit.path.is_none());
            assert!(!panel.pending_edits());
        });
        shell.read_with(window, |shell, _| assert!(shell.current_path().is_none()));
        Ok(())
    }

    #[gpui::test]
    async fn switching_the_library_saves_pending_edits_first(cx: &mut TestAppContext) {
        switching_the_library_saves_pending_edits_first_checked(cx)
            .await
            .expect("switching_the_library_saves_pending_edits_first");
    }

    async fn switching_the_library_saves_pending_edits_first_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx).expect("fixture");
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://rebind.test", cx);
        });
        let other = tempfile::tempdir().expect("directory");
        let library =
            TemplateStore::bind(other.path(), other.path(), Profile::Company).expect("library");
        fixture
            .panel
            .update(cx, |panel, cx| panel.rebind_library(Some(library), cx));
        cx.run_until_parked();
        assert_eq!(
            stored(&fixture.path).expect("stored file")["nodes"][0]["parameters"]["url"],
            "https://rebind.test"
        );

        Ok(())
    }

    #[gpui::test]
    async fn switching_the_root_saves_pending_edits_first(cx: &mut TestAppContext) {
        switching_the_root_saves_pending_edits_first_checked(cx)
            .await
            .expect("switching_the_root_saves_pending_edits_first");
    }

    async fn switching_the_root_saves_pending_edits_first_checked(
        cx: &mut TestAppContext,
    ) -> Result<()> {
        let fixture = fixture(cx).expect("fixture");
        open(&fixture, cx);
        let shell = shell(&fixture, cx);
        let other = tempfile::tempdir().expect("directory");
        shell.update(cx, |shell, cx| {
            shell.select("a".into(), cx);
            shell.edit_parameter_text("a", "url", "https://root.test", cx);
        });
        fixture.panel.update(cx, |panel, cx| {
            panel.switch_root(Some(other.path().to_path_buf()), None, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            stored(&fixture.path).expect("stored file")["nodes"][0]["parameters"]["url"],
            "https://root.test"
        );
        Ok(())
    }
}
