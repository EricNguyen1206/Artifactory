pub(crate) mod builder;
pub mod n8n;
mod workflow_data;
use std::path::PathBuf;

use anyhow::{Context as _, Result, ensure};
use editor::Editor;
use extension_host::{ExtensionStore, WorkflowContribution};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, WeakEntity,
    Window, div, px,
};
use ui::{
    Button, ButtonStyle, Color, Icon, IconButton, IconName, IconSize, LabelSize, ListItem,
    ListItemSpacing, Typography, prelude::*,
};
use uuid::Uuid;
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::ToggleFocus;
use crate::canvas_view::WorkflowView;
use crate::graph::{
    Document, TopologyKind, WorkflowGraph, WorkflowIo, default_workflows_dir, delete_workflow,
    load_workflows, save_workflow,
};
use crate::runner::discover_workspace_context_files;

use crate::templates::{Profile, Shape, Template, TemplateStore, preset};
use workflow_core::{
    CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2, Node,
};

#[derive(Default)]
pub(crate) struct BuilderState {
    #[cfg(unix)]
    run: builder::RunControls,
    #[cfg(unix)]
    provider: Option<workflow_runtime::providers::ProviderRef>,
    #[cfg(unix)]
    review: Option<gpui::Task<()>>,
    undo: std::collections::VecDeque<(GraphV2, Option<String>)>,
    pub enabled: bool,
    pub package: Option<WorkflowContribution>,
    pub library: Option<TemplateStore>,
    pub document: Option<GraphV2>,
    pub saved: Option<GraphV2>,
    pub selected: Option<String>,
    /// Nodes downstream of an unresolved node, from the import report computed when the file opened.
    pub(crate) blocked: std::collections::HashSet<String>,
    editing: Option<TemplateForm>,
    upgrade: Option<crate::graph::UpgradePreview>,
    proposal: Option<Node>,
    busy: bool,
    refresh_failed: bool,
    expanded: bool,
}

fn upgrade_details(current: &Node, proposed: &Node) -> String {
    let mut details = format!(
        "v{} → v{} · {}
Mode {:?} → {:?}
Worker {:?} → {:?}",
        current.version,
        proposed.version,
        proposed.label,
        current.policy,
        proposed.policy,
        current.worker,
        proposed.worker
    );
    for (label, key) in [
        ("Tool permission", "permission"),
        ("Harness", "harness"),
        ("Model", "model"),
        ("Reasoning", "reasoning"),
        ("Shape", "shape"),
        ("Icon", "icon"),
        ("Color", "color"),
        ("Prompt", "prompt"),
    ] {
        let previous = &current.configuration[key];
        let next = &proposed.configuration[key];
        if previous != next {
            details.push_str(&format!("\n{label} {previous} → {next}"));
        }
    }
    details
}

impl BuilderState {
    /// Returns whether the library identity changed, which also resets the builder state.
    fn bind_library(&mut self, library: Option<TemplateStore>) -> bool {
        let identity = |store: &TemplateStore| (store.kind, store.profile, store.workspace);
        let changed = self.library.as_ref().map(identity) != library.as_ref().map(identity);
        if changed {
            *self = Self {
                enabled: self.enabled,
                package: self.package.take(),
                ..Default::default()
            };
        }
        self.library = library;
        changed
    }

    pub fn uses_n8n_layout(&self) -> bool {
        self.package
            .as_ref()
            .is_some_and(|package| package.api_version == 2)
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn resolved(&self, node: &Node) -> bool {
        if let Some(id) = node.node_type.strip_prefix("template:") {
            return Uuid::parse_str(id)
                .ok()
                .and_then(|id| self.library.as_ref()?.instantiate(id, node.version).ok())
                .is_some_and(|pinned| pinned.ports == node.ports);
        }
        node.version == 1
            && (matches!(
                node.node_type.as_str(),
                "harness_step" | "skill" | "context_file" | "db_query" | "condition_loop"
            ) || self.package.as_ref().is_some_and(|package| {
                package
                    .configuration
                    .palette
                    .iter()
                    .any(|schema| schema.id == node.node_type && schema.ports == node.ports)
            }))
    }

    fn selected(&self) -> Result<&Node> {
        self.document
            .as_ref()
            .and_then(|graph| {
                graph
                    .nodes
                    .iter()
                    .find(|node| Some(&node.id) == self.selected.as_ref())
            })
            .context("Select a node")
    }

    fn open(&mut self, graph: GraphV2, saved: bool) -> Result<()> {
        ensure!(!self.busy, "Wait for the current operation to finish");
        ensure!(self.document == self.saved, "Save the open draft first");
        ensure!(
            self.library
                .as_ref()
                .is_some_and(|library| library.owns(&graph)),
            "Choose a workflow in this workspace"
        );
        self.undo.clear();
        self.blocked.clear();
        self.selected = graph.nodes.first().map(|node| node.id.clone());
        self.proposal = None;
        self.saved = saved.then(|| graph.clone());
        self.document = Some(graph);
        Ok(())
    }

    fn select_coordinator(&mut self, server: Option<Uuid>) -> Result<()> {
        let graph = self.document.as_mut().context("Open a workflow")?;
        graph.coordinator = match server {
            Some(server) => CoordinatorRef::Server {
                profile: graph.profile,
                server,
            },
            None => CoordinatorRef::Local,
        };
        Ok(())
    }

    fn start(&mut self, name: &str, presets: &[String]) -> Result<()> {
        let library = self.library.as_ref().context("Assign a profile first")?;
        let mut graph = GraphV2 {
            version: 2,
            id: Uuid::new_v4(),
            name: name.into(),
            description: String::new(),
            cwd: None,
            profile: library.profile,
            workspace: Some(library.workspace),
            coordinator: CoordinatorRef::Local,
            revision: 1,
            nodes: Vec::new(),
            edges: Vec::new(),
            source: None,
        };
        let package = self.package.as_ref().context("Enable Builder")?;
        for id in presets {
            let entry = package
                .configuration
                .palette
                .iter()
                .find(|entry| entry.id == *id)
                .context("Missing preset")?;
            let mut node = preset(entry)?;
            node.x = graph.nodes.len() as f32 * 260.;
            if let Some(previous) = graph.nodes.last() {
                let decision = previous.ports.iter().any(|port| port.name == "true");
                graph.edges.push(Edge {
                    id: Uuid::new_v4().to_string(),
                    from: Endpoint {
                        node: previous.id.clone(),
                        port: if decision { "true" } else { "out" }.into(),
                    },
                    to: Endpoint {
                        node: node.id.clone(),
                        port: "in".into(),
                    },
                    branch: if decision {
                        EdgeBranch::OnTrue
                    } else {
                        EdgeBranch::Always
                    },
                    kind: EdgeKind::Flow,
                });
            }
            graph.nodes.push(node);
        }
        if presets
            == [
                "document",
                "script",
                "comfyui",
                "voiceover",
                "music",
                "render",
                "publish",
            ]
            && let [brief, script, visual, voice, music, render, publish] =
                graph.nodes.as_mut_slice()
        {
            brief.label = "Brief".into();
            script.policy = ExecutionPolicy::Approval;
            script.configuration["harness"] = "claude-code".into();
            script.configuration["prompt"] =
                "Write a video script and visual description based on the approved brief.".into();
            voice.x = visual.x;
            voice.y = 210.;
            music.x = visual.x;
            music.y = 420.;
            render.x = visual.x + 260.;
            publish.x = render.x + 260.;
            graph.edges.clear();
            for (source, target) in [
                (&*brief, &*script),
                (&*script, &*visual),
                (&*script, &*voice),
                (&*script, &*music),
                (&*visual, &*render),
                (&*voice, &*render),
                (&*music, &*render),
                (&*render, &*publish),
            ] {
                graph.edges.push(Edge {
                    id: Uuid::new_v4().to_string(),
                    from: Endpoint {
                        node: source.id.clone(),
                        port: "out".into(),
                    },
                    to: Endpoint {
                        node: target.id.clone(),
                        port: "in".into(),
                    },
                    branch: EdgeBranch::Always,
                    kind: EdgeKind::Flow,
                });
            }
        }
        if presets
            == [
                "frontend",
                "backend",
                "floci-docker",
                "dev-tests",
                "aws-deploy",
            ]
            && let [frontend, backend, floci, tests, deploy] = graph.nodes.as_mut_slice()
        {
            backend.x = frontend.x;
            backend.y = 210.;
            floci.x = frontend.x;
            floci.y = 420.;
            tests.x = frontend.x + 260.;
            tests.y = 210.;
            deploy.x = tests.x + 260.;
            deploy.y = 210.;
            graph.edges.clear();
            for (source, target) in [
                (&*frontend, &*tests),
                (&*backend, &*tests),
                (&*floci, &*tests),
                (&*tests, &*deploy),
            ] {
                graph.edges.push(Edge {
                    id: Uuid::new_v4().to_string(),
                    from: Endpoint {
                        node: source.id.clone(),
                        port: "out".into(),
                    },
                    to: Endpoint {
                        node: target.id.clone(),
                        port: "in".into(),
                    },
                    branch: EdgeBranch::Always,
                    kind: EdgeKind::Flow,
                });
            }
        }
        self.open(graph, false)
    }

    fn insert(&mut self, mut node: Node) -> Result<()> {
        if self.document.is_none() {
            self.start("New workflow", &[])?;
        }
        self.checkpoint();
        let graph = self.document.as_mut().context("Open a workflow")?;
        node.x = graph.nodes.len() as f32 * 260.;
        self.proposal = None;
        self.selected = Some(node.id.clone());
        graph.nodes.push(node);
        Ok(())
    }
}

struct TemplateForm {
    base: Option<(Uuid, u32)>,
    name: Entity<Editor>,
    prompt: Entity<Editor>,
    worker: Entity<Editor>,
    ports: Entity<Editor>,
    icon: Entity<Editor>,
    color: Entity<Editor>,
    shape: Shape,
    mode: ExecutionPolicy,
    settings: Entity<Editor>,
}

impl TemplateForm {
    fn new(
        base: Option<(Uuid, u32)>,
        draft: Template,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Self> {
        let mut settings = serde_json::to_value(&draft)?;
        let fields = settings
            .as_object_mut()
            .context("Template settings unavailable")?;
        for key in [
            "name", "prompt", "worker", "ports", "icon", "color", "mode", "shape",
        ] {
            fields.remove(key);
        }
        let mut editor = |text: String, multiline: bool| {
            cx.new(|cx| {
                let mut field = if multiline {
                    Editor::multi_line(window, cx)
                } else {
                    Editor::single_line(window, cx)
                };
                field.set_text(text, window, cx);
                field
            })
        };
        Ok(Self {
            base,
            icon: editor(draft.icon, false),
            color: editor(draft.color, false),
            mode: draft.mode,
            shape: draft.shape,
            name: editor(draft.name, false),
            prompt: editor(draft.prompt, true),
            worker: editor(
                draft
                    .worker
                    .map(|worker| worker.to_string())
                    .unwrap_or_default(),
                false,
            ),
            ports: editor(serde_json::to_string_pretty(&draft.ports)?, true),
            settings: editor(serde_json::to_string_pretty(&settings)?, true),
        })
    }

    fn read(&self, cx: &App) -> Result<Template> {
        let worker = self.worker.read(cx).text(cx);
        let mut value: serde_json::Value = serde_json::from_str(&self.settings.read(cx).text(cx))
            .map_err(|_| anyhow::anyhow!("Invalid settings JSON"))?;
        let fields = value
            .as_object_mut()
            .context("Use a JSON object for settings")?;
        fields.insert("icon".into(), self.icon.read(cx).text(cx).into());
        fields.insert("color".into(), self.color.read(cx).text(cx).into());
        fields.insert("shape".into(), serde_json::to_value(&self.shape)?);
        fields.insert("mode".into(), serde_json::to_value(self.mode)?);
        fields.insert("name".into(), self.name.read(cx).text(cx).into());
        fields.insert("prompt".into(), self.prompt.read(cx).text(cx).into());
        fields.insert(
            "worker".into(),
            if worker.trim().is_empty() {
                serde_json::Value::Null
            } else {
                worker.trim().into()
            },
        );
        fields.insert(
            "ports".into(),
            serde_json::from_str(&self.ports.read(cx).text(cx))
                .map_err(|_| anyhow::anyhow!("Invalid ports JSON"))?,
        );
        serde_json::from_value(value)
            .map_err(|_| anyhow::anyhow!("Check worker UUID, port schema and settings"))
    }
}

const WORKFLOW_PANEL_KEY: &str = "AiWorkflowPanel";

pub struct WorkflowPanel {
    pub(crate) builder: BuilderState,
    project_root: Option<PathBuf>,
    scope_epoch: Uuid,
    _project: Option<gpui::Subscription>,
    _host: Option<gpui::Subscription>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    shell: Entity<n8n::WorkflowShell>,
    pending_upgrade: Option<crate::graph::N8nUpgradePreview>,
    /// The legacy file offered for upgrade when the library has nothing the new editor can open.
    legacy_upgrade_path: Option<PathBuf>,
    runtime_root: PathBuf,
    /// Where the other tools keep their logins. Tests leave it empty so none is ever read.
    linked_sources: Option<agent_harness::api_keys::Sources>,
    edit: workflow_data::EditState,
    run_history: Vec<n8n::RunRecord>,
    catalog_notice: Option<SharedString>,
    _shell_events: gpui::Subscription,
    position: DockPosition,
    workflows_dir: PathBuf,
    workflows: Vec<Document>,
    persistence: WorkflowIo,
    discovered_context_files: Vec<String>,
    status_message: Option<(SharedString, bool)>,
}

impl WorkflowPanel {
    fn submit_scoped<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        operation: impl FnOnce() -> Result<R> + Send + 'static,
        complete: impl FnOnce(&mut Self, Result<R>, &mut Context<Self>) + 'static,
    ) {
        let epoch = self.scope_epoch;
        self.persistence
            .submit(cx, operation, move |panel, result, cx| {
                if panel.scope_epoch == epoch {
                    complete(panel, result, cx);
                } else if result.is_err() {
                    panel.status_message = Some((
                        "An operation in the previous workspace failed. Reopen it to retry.".into(),
                        true,
                    ));
                }
            });
    }

    fn transfer_failed(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        let message = format!("{error:#}");
        self.shell.update(cx, |shell, cx| {
            shell.set_transfer_outcome(n8n::TransferOutcome::Error(message), false, cx)
        });
    }

    fn import_n8n(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let Some((profile, workspace)) = self
            .builder
            .library
            .as_ref()
            .map(|library| (library.profile, library.workspace))
        else {
            self.transfer_failed(&anyhow::anyhow!("Choose a profile before importing"), cx);
            return;
        };
        if self.pending_edits() {
            self.flush_node_edits(cx);
            self.transfer_failed(
                &anyhow::anyhow!("Saving your edits. Import again once they are saved"),
                cx,
            );
            return;
        }
        let directory = self.workflows_dir.clone();
        let runtime_root = self.runtime_root.clone();
        self.submit_scoped(
            cx,
            move || {
                let path = crate::graph::import_n8n(&directory, profile, workspace, &bytes)?;
                let graph = crate::graph::open_n8n(&path, profile)?;
                workflow_data::ShellView::build(path, graph, &runtime_root, profile)
            },
            |panel, result, cx| match result {
                Ok(view) => {
                    let name = view.graph.name.clone();
                    panel.show_in_shell(view, cx);
                    panel.shell.update(cx, |shell, cx| {
                        shell.set_transfer_outcome(
                            n8n::TransferOutcome::Info(format!("Imported {name}")),
                            false,
                            cx,
                        );
                    });
                    panel.refresh(cx);
                }
                Err(error) => panel.transfer_failed(&error, cx),
            },
        );
    }

    fn preview_n8n_upgrade(&mut self, cx: &mut Context<Self>) {
        let path = self
            .shell
            .read(cx)
            .current_path()
            .cloned()
            .or_else(|| self.legacy_upgrade_path.clone());
        let profile = self.builder.library.as_ref().map(|library| library.profile);
        let (Some(path), Some(profile)) = (path, profile) else {
            self.transfer_failed(&anyhow::anyhow!("Open a workflow in a profile first"), cx);
            return;
        };
        if self.pending_edits() {
            self.flush_node_edits(cx);
            self.transfer_failed(
                &anyhow::anyhow!(
                    "Saving your edits. Preview the upgrade again once they are saved"
                ),
                cx,
            );
            return;
        }
        self.submit_scoped(
            cx,
            move || crate::graph::preview_upgrade_n8n(&path, profile),
            |panel, result, cx| match result {
                Ok(preview) => {
                    let message = format!(
                        "{} nodes. Backup: {}",
                        preview.graph().nodes.len(),
                        preview.backup_path().display()
                    );
                    panel.pending_upgrade = Some(preview);
                    panel.shell.update(cx, |shell, cx| {
                        shell.set_transfer_outcome(n8n::TransferOutcome::Info(message), true, cx)
                    });
                }
                Err(error) => {
                    panel.pending_upgrade = None;
                    panel.transfer_failed(&error, cx);
                }
            },
        );
    }

    fn confirm_n8n_upgrade(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.pending_upgrade.take() else {
            self.transfer_failed(&anyhow::anyhow!("Preview the upgrade first"), cx);
            return;
        };
        let path = preview.path().to_owned();
        let Some(profile) = self.builder.library.as_ref().map(|library| library.profile) else {
            self.transfer_failed(&anyhow::anyhow!("Open a workflow in a profile first"), cx);
            return;
        };
        self.legacy_upgrade_path = None;
        let runtime_root = self.runtime_root.clone();
        self.submit_scoped(
            cx,
            move || {
                let graph = preview.confirm()?;
                workflow_data::ShellView::build(path, graph, &runtime_root, profile)
            },
            move |panel, result, cx| match result {
                Ok(view) => {
                    panel.show_in_shell(view, cx);
                    panel.shell.update(cx, |shell, cx| {
                        shell.set_transfer_outcome(
                            n8n::TransferOutcome::Info("Upgraded. The backup was kept.".into()),
                            false,
                            cx,
                        );
                    });
                    panel.refresh(cx);
                }
                Err(error) => panel.transfer_failed(&error, cx),
            },
        );
    }

    pub fn shell(&self) -> &Entity<n8n::WorkflowShell> {
        &self.shell
    }

    fn report(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        if let Err(error) = result {
            self.status_message = Some((error.to_string().into(), true));
            cx.notify();
        }
    }

    pub fn set_builder_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.builder.set_enabled(enabled);
        cx.notify();
    }

    pub fn new_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.builder.enabled && self.builder.refresh_failed {
            self.status_message = Some(("Refresh to verify this workspace first".into(), true));
            cx.notify();
            return;
        }
        if self.builder.busy {
            self.status_message = Some(("Wait for the current save to finish".into(), true));
            cx.notify();
            return;
        }
        if !self.builder.enabled {
            self.create_from_template(WorkflowGraph::template_agents_skill_loop(), window, cx);
        } else {
            let n8n_layout = self.builder.uses_n8n_layout();
            if n8n_layout {
                self.flush_node_edits(cx);
            }
            self.status_message = self
                .builder
                .start("New workflow", &[])
                .err()
                .map(|error| (error.to_string().into(), true));
            if self.status_message.is_none() {
                if n8n_layout {
                    self.reset_open_workflow(cx);
                }
                self.open_builder(window, cx);
            }
            cx.notify();
        }
    }

    fn library_operation(
        &mut self,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&mut TemplateStore) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let mut library = self.builder.library.clone().context("Choose a profile")?;
        self.builder.busy = true;
        self.submit_scoped(
            cx,
            move || {
                operation(&mut library)?;
                Ok(library)
            },
            |panel, result, cx| {
                panel.builder.busy = false;
                match result {
                    Ok(library) => {
                        panel.rebind_library(Some(library), cx);
                        panel.builder.editing = None;
                        panel.status_message = Some(("Saved to My Nodes".into(), false));
                    }
                    Err(error) => panel.status_message = Some((error.to_string().into(), true)),
                }
            },
        );
        Ok(())
    }

    fn confirm_upgrade(&mut self, cx: &mut Context<Self>) -> Result<()> {
        ensure!(
            self.builder.document == self.builder.saved,
            "Save the open draft first"
        );
        let preview = self.builder.upgrade.take().context("Preview the upgrade")?;
        ensure!(
            self.builder
                .library
                .as_ref()
                .is_some_and(|library| library.owns(preview.graph())),
            "Preview belongs to another workspace"
        );
        self.builder.busy = true;
        self.submit_scoped(
            cx,
            move || preview.confirm(),
            |panel, result, _| {
                panel.builder.busy = false;
                if let Err(error) = result.and_then(|graph| {
                    let legacy = panel.workflows.iter_mut().find(|document| {
                        matches!(document, Document::Legacy(legacy) if legacy.id == graph.id)
                    });
                    if let Some(document) = legacy {
                        *document = Document::V2(graph.clone());
                    }
                    panel.builder.open(graph, true)
                }) {
                    panel.status_message = Some((error.to_string().into(), true));
                }
            },
        );
        Ok(())
    }

    fn save_draft(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let directory = self.workflows_dir.clone();
        let prior = self.builder.saved.clone();
        let mut graph = self.builder.document.clone().context("No draft")?;
        ensure!(
            self.builder
                .library
                .as_ref()
                .is_some_and(|library| library.owns(&graph)),
            "Workflow no longer belongs to this workspace"
        );
        if prior.is_some() {
            graph.revision = graph
                .revision
                .checked_add(1)
                .context("Revision limit reached")?;
        }
        self.builder.busy = true;
        self.submit_scoped(
            cx,
            move || {
                crate::graph::save_builder(&directory, prior.as_ref(), &graph)?;
                Ok(graph)
            },
            |panel, result, _| {
                panel.builder.busy = false;
                match result {
                    Ok(graph) => {
                        panel.workflows.retain(|entry| {
                            !matches!(entry, Document::V2(existing) if existing.id == graph.id)
                        });
                        panel.workflows.push(Document::V2(graph.clone()));
                        panel.builder.saved = Some(graph.clone());
                        panel.builder.document = Some(graph);
                    }
                    Err(error) => panel.status_message = Some((error.to_string().into(), true)),
                }
            },
        );
        Ok(())
    }

    fn builder_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut controls = Vec::new();
        let builder = &self.builder;
        if !builder.enabled {
            return controls;
        }
        macro_rules! label {
            ($text:expr) => {
                controls.push(
                    Typography::new($text)
                        .size(LabelSize::Small)
                        .into_any_element(),
                )
            };
        }
        macro_rules! action {
            ($id:expr,$name:expr,$handler:expr) => {{
                let control = Button::new(SharedString::from($id), $name);
                let handler = $handler;
                let epoch = self.scope_epoch;
                controls.push(
                    control
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            if panel.scope_epoch != epoch
                                || !panel.builder.enabled
                                || panel.builder.busy
                            {
                                return;
                            }
                            panel.status_message = None;
                            let before = panel
                                .builder
                                .document
                                .as_ref()
                                .map(|graph| (graph.id, graph.nodes.len()));
                            let result: Result<()> = handler(panel, window, cx);
                            if result.is_ok()
                                && panel
                                    .builder
                                    .document
                                    .as_ref()
                                    .map(|graph| (graph.id, graph.nodes.len()))
                                    != before
                            {
                                panel.open_builder(window, cx);
                            }
                            if let Err(error) = result {
                                panel.status_message = Some((error.to_string().into(), true));
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }};
        }
        if builder.refresh_failed {
            label!("Refresh to retry loading this workspace");
            return controls;
        }
        if builder.busy {
            label!("Saving…");
            return controls;
        }
        let Some(library) = builder.library.as_ref() else {
            label!("Assign this project to a profile");
            for kind in [Profile::Personal, Profile::Company] {
                action!(
                    format!("assign-{kind:?}"),
                    format!("{kind:?}"),
                    move |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        let root = panel
                            .project_root
                            .clone()
                            .context("Open a local project first")?;
                        let directory = panel.workflows_dir.clone();
                        panel.builder.busy = true;
                        panel.submit_scoped(
                            cx,
                            move || TemplateStore::bind(&directory, &root, kind),
                            |panel, result, cx| {
                                panel.builder.busy = false;
                                match result {
                                    Ok(library) => panel.rebind_library(Some(library), cx),
                                    Err(error) => {
                                        panel.status_message =
                                            Some((error.to_string().into(), true))
                                    }
                                }
                            },
                        );
                        Ok(())
                    }
                );
            }
            return controls;
        };
        label!(format!("Workflow Builder · {:?}", library.kind));
        if let Some(form) = &builder.editing {
            label!("Custom Node · Never paste secrets");
            action!(
                "node-shape",
                format!("Shape · {:?} ↻", form.shape),
                |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    let form = panel.builder.editing.as_mut().context("Open Custom Node")?;
                    form.shape = match form.shape {
                        Shape::Trigger => Shape::Action,
                        Shape::Action => Shape::Decision,
                        Shape::Decision => Shape::Trigger,
                    };
                    Ok(())
                }
            );
            action!(
                "node-mode",
                format!("Mode · {:?} ↻", form.mode),
                |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    let form = panel.builder.editing.as_mut().context("Open Custom Node")?;
                    form.mode = match form.mode {
                        ExecutionPolicy::Automatic => ExecutionPolicy::Manual,
                        ExecutionPolicy::Manual => ExecutionPolicy::Approval,
                        ExecutionPolicy::Approval => ExecutionPolicy::Automatic,
                    };
                    Ok(())
                }
            );
            for (name, field, height) in [
                ("Name", &form.name, 32.),
                ("Icon", &form.icon, 32.),
                ("Color · #RRGGBB", &form.color, 32.),
                ("Prompt", &form.prompt, 92.),
                ("Worker UUID · blank for default", &form.worker, 32.),
                (
                    "Named ports · flow, text, json, artifact",
                    &form.ports,
                    160.,
                ),
                ("Harness, model, reasoning and tools", &form.settings, 180.),
            ] {
                label!(name);
                controls.push(
                    div()
                        .w_full()
                        .h(px(height))
                        .flex_shrink_0()
                        .child(field.clone())
                        .into_any_element(),
                );
            }
            action!(
                "save-node",
                "Save to My Nodes",
                |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    let form = panel.builder.editing.as_ref().context("Open Custom Node")?;
                    let draft = form.read(cx)?;
                    let base = form.base;
                    panel.library_operation(cx, move |store| store.save(base, draft).map(|_| ()))
                }
            );
            action!(
                "cancel-node",
                "Cancel",
                |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    panel.builder.editing = None;
                    Ok(())
                }
            );
            return controls;
        }
        if let Some(preview) = &builder.upgrade {
            let graph = preview.graph();
            label!(format!(
                "Assign {} to {:?} and upgrade {} nodes? A v1 backup will be kept.",
                graph.name,
                library.kind,
                graph.nodes.len()
            ));
            action!(
                "confirm-upgrade",
                "Confirm assignment",
                |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    panel.confirm_upgrade(cx)
                }
            );
            action!(
                "cancel-upgrade",
                "Cancel",
                |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    panel.builder.upgrade = None;
                    Ok(())
                }
            );
            return controls;
        }
        if let Some(graph) = &builder.document {
            label!(format!("{} · {} nodes", graph.name, graph.nodes.len()));
            action!(
                "builder-canvas",
                "Open canvas",
                |panel: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    panel.open_builder(window, cx);
                    Ok(())
                }
            );
            if builder.document != builder.saved {
                action!(
                    "save-draft",
                    "Save workflow",
                    |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        panel.save_draft(cx)
                    }
                );
            }
            for node in &graph.nodes {
                let id = node.id.clone();
                let status = if !builder.resolved(node) {
                    "Unresolved · "
                } else if builder.selected.as_ref() == Some(&id) {
                    "✓ "
                } else {
                    ""
                };
                action!(
                    format!("select-{id}"),
                    format!("{status}{}", node.label),
                    move |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        panel.builder.selected = Some(id.clone());
                        panel.builder.proposal = None;
                        Ok(())
                    }
                );
            }
            if let Ok(node) = builder.selected() {
                if builder.resolved(node) && node.configuration["type"] == "harness_step" {
                    action!(
                        "from-selection",
                        "Save selection as Custom Node",
                        |panel: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                            panel.builder.editing = Some(TemplateForm::new(
                                None,
                                Template::from_node(panel.builder.selected()?)?,
                                window,
                                cx,
                            )?);
                            Ok(())
                        }
                    );
                }
                if node.node_type.starts_with("template:") {
                    if let Some(proposed) = &builder.proposal {
                        label!(upgrade_details(node, proposed));
                        action!(
                            "apply-template",
                            "Replace instance settings",
                            |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                                let proposed = panel
                                    .builder
                                    .proposal
                                    .take()
                                    .context("Preview the upgrade")?;
                                panel.builder.checkpoint();
                                let current = panel
                                    .builder
                                    .document
                                    .as_mut()
                                    .and_then(|graph| {
                                        graph.nodes.iter_mut().find(|node| node.id == proposed.id)
                                    })
                                    .context("Node no longer available")?;
                                *current = proposed;
                                Ok(())
                            }
                        );
                        action!(
                            "cancel-preview",
                            "Cancel",
                            |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                                panel.builder.proposal = None;
                                Ok(())
                            }
                        );
                    } else {
                        action!(
                            "preview-node",
                            "Preview template upgrade",
                            |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                                panel.builder.proposal = Some(
                                    panel
                                        .builder
                                        .library
                                        .as_ref()
                                        .context("Missing library")?
                                        .preview_upgrade(panel.builder.selected()?)?,
                                );
                                Ok(())
                            }
                        );
                    }
                }
            }
        }
        label!("My Nodes");
        action!(
            "new-node",
            "+ Custom Node",
            |panel: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                panel.builder.editing =
                    Some(TemplateForm::new(None, Template::default(), window, cx)?);
                Ok(())
            }
        );
        action!(
            "import-template",
            "Import JSON from clipboard",
            |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .context("Copy a template first")?;
                panel.library_operation(cx, move |library| library.import(&text).map(|_| ()))
            }
        );
        for (id, version, draft) in library.latest() {
            action!(
                format!("insert-{id}"),
                format!("+ {} {} v{version}", draft.icon, draft.name),
                move |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    panel.builder.insert(
                        panel
                            .builder
                            .library
                            .as_ref()
                            .context("Missing library")?
                            .instantiate(id, version)?,
                    )
                }
            );
            let draft = draft.clone();
            action!(
                format!("edit-{id}"),
                "Edit template",
                move |panel: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    panel.builder.editing = Some(TemplateForm::new(
                        Some((id, version)),
                        draft.clone(),
                        window,
                        cx,
                    )?);
                    Ok(())
                }
            );
            action!(
                format!("export-{id}"),
                "Copy template JSON",
                move |panel: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    let text = panel
                        .builder
                        .library
                        .as_ref()
                        .context("Missing library")?
                        .export(id, version)?;
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    panel.status_message = Some(("Copied without worker assignment".into(), false));
                    Ok(())
                }
            );
        }
        if let Some(package) = &builder.package {
            for template in &package.configuration.templates {
                let label = template.label.clone();
                let nodes = template.nodes.clone();
                action!(
                    format!("recipe-{}", template.id),
                    format!("New · {label}"),
                    move |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| panel
                        .builder
                        .start(&label, &nodes)
                );
            }
            action!(
                "toggle-palette",
                if builder.expanded {
                    "Hide Node Palette"
                } else {
                    "Show Node Palette"
                },
                |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                    panel.builder.expanded = !panel.builder.expanded;
                    Ok(())
                }
            );
            if builder.expanded {
                for schema in &package.configuration.palette {
                    let id = schema.id.clone();
                    action!(
                        format!("preset-{id}"),
                        format!("+ {} · {}", schema.category, schema.label),
                        move |panel: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                            let schema = panel
                                .builder
                                .package
                                .as_ref()
                                .and_then(|package| {
                                    package
                                        .configuration
                                        .palette
                                        .iter()
                                        .find(|schema| schema.id == id)
                                })
                                .context("Preset unavailable")?;
                            panel.builder.insert(preset(schema)?)
                        }
                    );
                }
            }
        }
        label!("Saved workflows");
        controls
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _window, cx| {
            let cwd = resolve_workspace_cwd(workspace, cx);
            let root = local_project_root(workspace, cx);
            cx.new(|cx| {
                let mut panel = Self::with_root(
                    workspace.weak_handle(),
                    cwd,
                    root,
                    default_workflows_dir(),
                    cx,
                );
                panel._project = Some(cx.observe(workspace.project(), |panel, project, cx| {
                    let project = project.read(cx);
                    let root = project
                        .visible_worktrees(cx)
                        .next()
                        .filter(|_| project.is_local())
                        .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
                    if root != panel.project_root {
                        panel.switch_root(root.clone(), root, cx);
                    }
                }));
                panel
            })
        })
    }

    pub fn new(workspace: WeakEntity<Workspace>, cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        Self::with_root(
            workspace,
            cwd.clone(),
            Some(cwd),
            default_workflows_dir(),
            cx,
        )
    }

    fn with_root(
        workspace: WeakEntity<Workspace>,
        cwd: PathBuf,
        project_root: Option<PathBuf>,
        workflows_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = ExtensionStore::try_global(cx);
        let catalog = workflow_runtime::worker::runtime_catalog().unwrap_or_else(|error| {
            log::warn!("workflow palette catalog unavailable: {error:#}");
            workflow_core::Catalog::default()
        });
        let shell = cx.new(|cx| n8n::WorkflowShell::new(&catalog, cx));
        let shell_events = cx.subscribe(
            &shell,
            |panel, _, event: &n8n::ShellEvent, cx| match event {
                n8n::ShellEvent::AddNode(node_type) => {
                    panel.status_message = Some((
                        format!("Adding {node_type} arrives with the new canvas").into(),
                        true,
                    ));
                    cx.notify();
                }
                n8n::ShellEvent::FitView => {}
                n8n::ShellEvent::NodeChanged(node) => panel.apply_node_change(node, cx),
                n8n::ShellEvent::Deselected => panel.flush_node_edits(cx),
                n8n::ShellEvent::AllowLinkedCredential(tool) => {
                    panel.allow_linked_credential(tool, cx)
                }
                n8n::ShellEvent::ImportConfirmed(bytes) => panel.import_n8n(bytes.clone(), cx),
                n8n::ShellEvent::UpgradePreviewRequested => panel.preview_n8n_upgrade(cx),
                n8n::ShellEvent::UpgradeConfirmed => panel.confirm_n8n_upgrade(cx),
            },
        );
        let mut panel = Self {
            project_root,
            scope_epoch: Uuid::new_v4(),
            _project: None,
            builder: BuilderState::default(),
            _host: host.as_ref().map(|host| {
                cx.observe(host, |panel, store, cx| {
                    let package = store.read(cx).workflow_contribution();
                    panel.builder.package = package;
                    panel.set_builder_enabled(panel.builder.package.is_some(), cx);
                    panel.open_first_workflow(cx);
                })
            }),
            persistence: WorkflowIo::new(workspace.clone()),
            workspace,
            focus_handle: cx.focus_handle(),
            shell,
            pending_upgrade: None,
            legacy_upgrade_path: None,
            runtime_root: paths::state_dir().join("workflows"),
            linked_sources: if cfg!(test) {
                None
            } else {
                agent_harness::api_keys::Sources::detect()
            },
            edit: Default::default(),
            run_history: Vec::new(),
            catalog_notice: None,
            _shell_events: shell_events,
            position: DockPosition::Left,
            workflows_dir,
            workflows: Vec::new(),
            discovered_context_files: Vec::new(),
            status_message: None,
        };
        if let Some(host) = host {
            panel.builder.package = host.read(cx).workflow_contribution();
            panel.set_builder_enabled(panel.builder.package.is_some(), cx);
        }
        panel.load_directory(Some(cwd), cx);
        panel
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let root = self
            .workspace
            .read_with(cx, local_project_root)
            .ok()
            .flatten();
        self.switch_root(root, self.current_cwd(cx), cx);
    }

    fn switch_root(&mut self, root: Option<PathBuf>, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project_root != root {
            self.flush_node_edits(cx);
            self.builder.bind_library(None);
            self.project_root = root;
            self.workflows.clear();
            self.discovered_context_files.clear();
            self.status_message = None;
            self.reset_open_workflow(cx);
        } else if self.builder.busy {
            return;
        }
        self.load_directory(cwd, cx);
        cx.notify();
    }

    fn load_directory(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        self.scope_epoch = Uuid::new_v4();
        self.builder.busy = true;
        let root = self.project_root.clone();
        let directory = self.workflows_dir.clone();
        self.submit_scoped(
            cx,
            move || {
                let library = root
                    .as_ref()
                    .map(|root| TemplateStore::open(&directory, root))
                    .transpose()?
                    .flatten();
                let workflows = load_workflows(&directory)?;
                let files = cwd
                    .as_deref()
                    .map(discover_workspace_context_files)
                    .unwrap_or_default();
                Ok((library, workflows, files))
            },
            |panel, result, cx| {
                panel.builder.busy = false;
                match result {
                    Ok((library, workflows, files)) => {
                        panel.status_message = None;
                        panel.builder.refresh_failed = false;
                        panel.workflows = workflows;
                        panel.rebind_library(library, cx);
                        panel.discovered_context_files = files;
                        panel.open_first_workflow(cx);
                    }
                    Err(error) => {
                        panel.builder.refresh_failed = true;
                        panel.status_message =
                            Some((format!("Failed to load workflows: {error:#}").into(), true));
                    }
                }
            },
        );
    }

    fn assign_workspace(&mut self, graph: GraphV2, cx: &mut Context<Self>) -> Result<()> {
        let library = self.builder.library.as_ref().context("Choose a profile")?;
        ensure!(
            !self.builder.busy
                && self.builder.enabled
                && library.visible(&graph)
                && graph.workspace.is_none(),
            "Refresh the workflow list"
        );
        ensure!(
            self.builder.document == self.builder.saved,
            "Save the open draft first"
        );
        let profile = library.profile;
        let workspace = library.workspace;
        let directory = self.workflows_dir.clone();
        self.builder.busy = true;
        self.submit_scoped(
            cx,
            move || crate::graph::assign_workspace(&directory, &graph, profile, workspace),
            |panel, result, _| {
                panel.builder.busy = false;
                if let Err(error) = result.and_then(|assigned| {
                    panel.workflows.retain(
                        |entry| !matches!(entry,Document::V2(existing) if existing.id==assigned.id),
                    );
                    panel.workflows.push(Document::V2(assigned.clone()));
                    panel.builder.open(assigned, true)
                }) {
                    panel.status_message = Some((error.to_string().into(), true));
                }
            },
        );
        Ok(())
    }

    pub fn create_from_template(
        &mut self,
        template: WorkflowGraph,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let directory = self.workflows_dir.clone();
        let window = window.window_handle();
        self.submit_scoped(
            cx,
            move || {
                save_workflow(&directory, &template)?;
                Ok(template)
            },
            move |panel, result, cx| match result {
                Ok(template) => {
                    panel.workflows.push(Document::Legacy(template.clone()));
                    panel
                        .workflows
                        .sort_by(|left, right| left.name().cmp(right.name()));
                    panel.status_message = window
                        .update(cx, |_, window, cx| {
                            panel.open_workflow(template, window, cx);
                        })
                        .err()
                        .map(|error| {
                            (
                                SharedString::from(format!(
                                    "Saved workflow but failed to open it: {error:#}"
                                )),
                                true,
                            )
                        });
                }
                Err(error) => {
                    panel.status_message = Some((
                        SharedString::from(format!("Failed to save workflow: {error:#}")),
                        true,
                    ));
                }
            },
        );
    }

    fn delete_saved_workflow(&mut self, workflow_id: Uuid, cx: &mut Context<Self>) {
        let directory = self.workflows_dir.clone();
        self.submit_scoped(
            cx,
            move || delete_workflow(&directory, workflow_id),
            move |panel, result, _| {
                if let Err(error) = result {
                    panel.status_message = Some((
                        SharedString::from(format!("Failed to delete workflow: {error:#}")),
                        true,
                    ));
                } else {
                    panel.status_message = None;
                    panel.workflows.retain(|document| {
                    !matches!(document, Document::Legacy(graph) if graph.id == workflow_id)
                });
                }
            },
        );
    }

    pub fn open_workflow(&mut self, workflow: WorkflowGraph, window: &mut Window, cx: &mut App) {
        let cwd = workflow
            .cwd
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.current_cwd(cx))
            .unwrap_or_else(|| PathBuf::from("."));
        let workflows_dir = self.workflows_dir.clone();

        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if let Err(error) = workspace.update(cx, |workspace, cx| {
                let view = cx.new(|cx| WorkflowView::new(workflow, workflows_dir, cwd, window, cx));
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            }) {
                log::warn!("failed to open WorkflowView in workspace: {error:#}");
            }
        });
    }

    fn current_cwd(&self, cx: &App) -> Option<PathBuf> {
        self.workspace
            .read_with(cx, |workspace, cx| resolve_workspace_cwd(workspace, cx))
            .ok()
    }
}

fn local_project_root(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let project = workspace.project().read(cx);
    project
        .visible_worktrees(cx)
        .next()
        .filter(|_| project.is_local())
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
}

fn resolve_workspace_cwd(workspace: &Workspace, cx: &App) -> PathBuf {
    workspace
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Focusable for WorkflowPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // The dock focuses this handle; the n8n shell owns the shortcut key contexts.
        if self.builder.uses_n8n_layout() {
            self.shell.read(cx).focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl EventEmitter<PanelEvent> for WorkflowPanel {}

impl Panel for WorkflowPanel {
    fn persistent_name() -> &'static str {
        "AI Workflows"
    }

    fn panel_key() -> &'static str {
        WORKFLOW_PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(280.0)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::ListTree)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("AI Workflows (Harness & Context Graph)")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        12
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if !active {
            self.flush_node_edits(cx);
        }
    }
}

impl Render for WorkflowPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.builder.uses_n8n_layout() {
            self.render_n8n(cx).into_any_element()
        } else {
            self.render_legacy(window, cx).into_any_element()
        }
    }
}

impl WorkflowPanel {
    fn render_n8n(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let nodes = self
            .builder
            .document
            .as_ref()
            .map(|graph| graph.nodes.iter().map(|node| node.id.clone()).collect())
            .unwrap_or_default();
        let models = self
            .builder
            .document
            .as_ref()
            .map(|graph| graph.nodes.clone())
            .unwrap_or_default();
        self.shell.update(cx, |shell, cx| {
            shell.set_nodes(nodes, cx);
            shell.set_node_models(models, cx);
        });
        v_flex()
            .key_context(WORKFLOW_PANEL_KEY)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .on_action(cx.listener(|panel, _: &crate::RunWorkflow, window, cx| {
                #[cfg(unix)]
                {
                    let result = panel.launch_builder(window, cx);
                    panel.report(result, cx);
                }
                #[cfg(not(unix))]
                {
                    let _ = window;
                    panel.report(Err(anyhow::anyhow!("Runs need a Unix host")), cx);
                }
            }))
            .on_action(cx.listener(|panel, _: &n8n::StopRun, _, cx| {
                #[cfg(unix)]
                {
                    let result = panel.stop_builder(cx);
                    panel.report(result, cx);
                }
                #[cfg(not(unix))]
                panel.report(Err(anyhow::anyhow!("Runs need a Unix host")), cx);
            }))
            .on_action(cx.listener(|panel, _: &n8n::OpenCanvas, window, cx| {
                panel.open_builder(window, cx);
            }))
            .when_some(self.status_message.clone(), |this, (message, is_error)| {
                this.child(
                    div().px_2().py_1().child(
                        Typography::new(message)
                            .size(LabelSize::XSmall)
                            .color(if is_error { Color::Error } else { Color::Muted }),
                    ),
                )
            })
            .when_some(self.catalog_notice.clone(), |this, notice| {
                this.child(
                    div().px_2().py_1().child(
                        Typography::new(notice)
                            .size(LabelSize::XSmall)
                            .color(Color::Warning),
                    ),
                )
            })
            .child(self.shell.clone())
    }

    fn render_legacy(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let panel_bg = cx.theme().colors().panel_background;

        let workflow_items: Vec<AnyElement> = self
            .workflows
            .iter()
            .enumerate()
            .filter(|(_, document)| match document {
                Document::V2(graph) => {
                    !self.builder.refresh_failed
                        && !self.builder.busy
                        && self
                            .builder
                            .library
                            .as_ref()
                            .is_some_and(|library| library.visible(graph))
                }
                _ => true,
            })
            .map(|(index, document)| {
                let workflow = match document {
                    Document::Legacy(workflow) => workflow,
                    Document::V2(graph)
                        if self.builder.enabled
                            && !self.builder.busy
                            && graph.workspace.is_none() =>
                    {
                        let graph = graph.clone();
                        return v_flex()
                            .child(
                                Typography::new(format!("{} · Read only", graph.name))
                                    .size(LabelSize::Small),
                            )
                            .child(
                                Button::new(
                                    SharedString::from(format!("assign-v2-{}", graph.id)),
                                    "Assign to this workspace",
                                )
                                .on_click(cx.listener(
                                    move |panel, _, _, cx| {
                                        panel.status_message = panel
                                            .assign_workspace(graph.clone(), cx)
                                            .err()
                                            .map(|error| (error.to_string().into(), true));
                                        cx.notify();
                                    },
                                )),
                            )
                            .into_any_element();
                    }
                    Document::V2(graph) if graph.workspace.is_some() && !self.builder.busy => {
                        let graph = graph.clone();
                        return Button::new(
                            SharedString::from(format!("wf-open-{}", graph.id)),
                            format!(
                                "V2 · {}{}",
                                if self.builder.enabled {
                                    ""
                                } else {
                                    "Read only · "
                                },
                                graph.name
                            ),
                        )
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.status_message = panel
                                .builder
                                .open(graph.clone(), true)
                                .err()
                                .map(|error| (error.to_string().into(), true));
                            if panel.status_message.is_none() {
                                panel.open_builder(window, cx);
                            }
                            cx.notify();
                        }))
                        .into_any_element();
                    }
                    Document::V2(_) | Document::N8n(_) | Document::Unsupported { .. } => {
                        let badge = match document {
                            Document::Unsupported { version, .. } => {
                                format!("Unsupported v{version}")
                            }
                            Document::N8n(_) => "n8n · Read only".to_owned(),
                            _ => "V2 · Read only".to_owned(),
                        };
                        return ListItem::new(SharedString::from(format!("wf-readonly-{index}")))
                            .spacing(ListItemSpacing::Dense)
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Typography::new(badge)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .child(
                                        Typography::new(document.name().to_owned())
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    ),
                            )
                            .into_any_element();
                    }
                };
                let workflow_id = workflow.id;
                let workflow_for_open = workflow.clone();
                let topology = workflow.analyze_topology().kind;
                let badge = match topology {
                    TopologyKind::Dag => "DAG",
                    TopologyKind::CyclicLoop => "LOOP",
                };
                let badge_color = match topology {
                    TopologyKind::Dag => Color::Accent,
                    TopologyKind::CyclicLoop => Color::Warning,
                };

                let original = ListItem::new(SharedString::from(format!("wf-item-{workflow_id}")))
                    .spacing(ListItemSpacing::Dense)
                    .start_slot(
                        Icon::new(IconName::ListTree)
                            .size(IconSize::Small)
                            .color(badge_color),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                Typography::new(badge)
                                    .size(LabelSize::XSmall)
                                    .color(badge_color),
                            )
                            .child(
                                Typography::new(workflow.name.clone())
                                    .size(LabelSize::Small)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .end_slot(
                        IconButton::new(
                            SharedString::from(format!("wf-delete-{workflow_id}")),
                            IconName::Trash,
                        )
                        .icon_size(IconSize::XSmall)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_saved_workflow(workflow_id, cx);
                        })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_workflow(workflow_for_open.clone(), window, cx);
                    }))
                    .into_any_element();
                if self.builder.enabled
                    && !self.builder.refresh_failed
                    && !self.builder.busy
                    && let Some(library) = &self.builder.library
                {
                    let profile = library.profile;
                    let workspace = library.workspace;
                    let epoch = self.scope_epoch;
                    let preview = Button::new(
                        SharedString::from(format!("assign-{workflow_id}")),
                        format!("Preview upgrade · {:?}", library.kind),
                    )
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        if panel.scope_epoch != epoch
                            || panel.builder.busy
                            || !panel.builder.enabled
                        {
                            return;
                        }
                        let path = panel.workflows_dir.join(format!("{workflow_id}.json"));
                        panel.submit_scoped(
                            cx,
                            move || {
                                crate::graph::preview_upgrade(&path, profile)?
                                    .in_workspace(workspace)
                            },
                            |panel, result, _| match result {
                                Ok(preview) => panel.builder.upgrade = Some(preview),
                                Err(error) => {
                                    panel.status_message = Some((error.to_string().into(), true))
                                }
                            },
                        );
                    }));
                    return v_flex().child(original).child(preview).into_any_element();
                }
                original
            })
            .collect();

        v_flex()
            .key_context("AiWorkflowPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(panel_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border_color)
                    .child(Typography::new("AI Workflows").size(LabelSize::Small))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                IconButton::new("wf-refresh", IconName::RotateCw)
                                    .icon_size(IconSize::XSmall)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh(cx);
                                    })),
                            )
                            .child(
                                IconButton::new("wf-new-loop", IconName::Plus)
                                    .icon_size(IconSize::Small)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_workflow(window,cx);
                                    })),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        Button::new("wf-tpl-loop", "+ AGENTS/Skill Loop")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_from_template(
                                    WorkflowGraph::template_agents_skill_loop(),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("wf-tpl-db", "+ DB -> AI")
                            .style(ButtonStyle::Subtle)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_from_template(
                                    WorkflowGraph::template_db_to_ai_graph(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
            .when_some(self.status_message.clone(), |element, (message, is_error)| {
                element.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(border_color)
                        .child(
                            Typography::new(message)
                                .size(LabelSize::XSmall)
                                .color(if is_error { Color::Error } else { Color::Muted }),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("wf-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.builder_controls(cx))
                    .when(workflow_items.is_empty(), |element| {
                        element.p_3().child(
                            Typography::new("Create a workflow from a template above to visualize AGENTS.md, Skills, Harness steps, and Loops.")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .children(workflow_items),
            )
            .when(!self.discovered_context_files.is_empty(), |element| {
                element.child(
                    v_flex()
                        .p_2()
                        .gap_1()
                        .border_t_1()
                        .border_color(border_color)
                        .child(
                            Typography::new("Detected Context / Skills")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .children(
                            self.discovered_context_files
                                .iter()
                                .take(6)
                                .map(|path| {
                                    Typography::new(path.clone())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Accent)
                                        .single_line()
                                        .truncate()
                                }),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod builder_activation {
    use super::*;

    use workflow_core::Node;

    #[gpui::test]
    fn one_workspace_action_owner(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let registered = [crate::init(cx), crate::init(cx)];
            assert_eq!(registered.into_iter().filter(|added| *added).count(), 1);
        });
    }

    #[test]
    fn fallback_keeps_unsaved_document() -> Result<()> {
        let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
        let unknown = graph
            .nodes
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("fixture"))?;
        unknown.node_type = "absent-plugin".into();
        unknown.configuration = serde_json::json!({"unrecognized":{"nested":true}});
        let mut state = BuilderState {
            document: Some(graph.clone()),
            ..Default::default()
        };
        state.set_enabled(true);
        assert!(!state.resolved(graph.nodes.first().context("Missing node")?));
        state.set_enabled(false);
        assert!(!state.enabled);
        state.set_enabled(true);
        assert_eq!(state.document, Some(graph));
        Ok(())
    }

    #[test]
    fn duplicate_template_rejected_and_copied_prompt_unchanged() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut store = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
        let mut draft = Template {
            name: "Reviewer".into(),
            prompt: "Review changes".into(),
            ..Default::default()
        };
        let id = store.save(None, draft.clone())?;
        draft.name = " reviewer ".into();
        assert!(store.save(None, draft.clone()).is_err());
        let instance: Node = store.instantiate(id, 1)?;
        draft.prompt = "New instructions".into();
        store.save(Some((id, 1)), draft)?;
        let preview = store.preview_upgrade(&instance)?;
        assert_eq!(preview.configuration["prompt"], "New instructions");
        assert_eq!(preview.id, instance.id);
        assert_eq!(instance.configuration["prompt"], "Review changes");
        let store = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
        assert_eq!(
            store.instantiate(id, 1)?.configuration["prompt"],
            "Review changes"
        );
        assert!(store.instantiate(id, 3).is_err());
        Ok(())
    }

    #[test]
    fn exported_secrets_and_personal_templates_exclude_company() -> Result<()> {
        let root = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let mut store = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
        let mut source = WorkflowGraph::template_agents_skill_loop().to_v2(store.profile)?;
        let node = source
            .nodes
            .first_mut()
            .ok_or_else(|| anyhow::anyhow!("fixture"))?;
        node.configuration = serde_json::json!({"type":"harness_step","prompt":"Review","token":"private-value","secret_ref":{"id":"private-value"}});
        node.worker = Some(Uuid::new_v4());
        let id = store.save(None, Template::from_node(node)?)?;
        let exported = store.export(id, 1)?;
        assert!(!exported.contains("private-value"));
        assert!(!exported.contains(&node.worker.context("worker")?.to_string()));
        assert!(TemplateStore::bind(root.path(), root.path(), Profile::Personal).is_err());
        let mut personal = TemplateStore::bind(root.path(), other.path(), Profile::Personal)?;
        assert!(personal.instantiate(id, 1).is_err());
        assert!(personal.latest().next().is_none());
        assert!(
            personal
                .import(&exported.replace("Review", "Bearer private-value"))
                .is_err()
        );
        personal.import(&exported)?;
        Ok(())
    }
}

#[test]
fn builder_activation_package_actor_lowers_to_native_role() -> Result<()> {
    let package: extension_host::WorkflowConfiguration = serde_json::from_str(include_str!(
        "../../../../extensions/workflow-builder/workflow.json"
    ))?;
    let schema = package
        .palette
        .iter()
        .find(|schema| schema.id == "planner")
        .ok_or_else(|| anyhow::anyhow!("missing planner"))?;
    let actor = crate::templates::preset(schema)?;
    let native = crate::templates::native_actor(&actor)?;
    assert_eq!(native.node_type, "harness_step");
    assert_eq!(actor.node_type, "planner");
    assert!(
        native.configuration["prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains("Planner"))
    );
    let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
    graph.edges.clear();
    graph.nodes = vec![native];
    workflow_core::validate(&graph, &workflow_core::Catalog::default())?;
    Ok(())
}

#[test]
fn builder_activation_upgrade_is_bound_to_workspace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
    let backup = std::fs::read(&path)?;
    let store = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
    let mut graph = crate::graph::preview_upgrade(&path, store.profile)?
        .in_workspace(store.workspace)?
        .confirm()?;
    assert!(store.owns(&graph));
    graph.workspace = Some(Uuid::new_v4());
    assert!(!store.owns(&graph));
    let original = std::fs::read(&path)?;
    std::fs::write(&path, serde_json::to_vec_pretty(&graph)?)?;
    assert!(crate::graph::restore_legacy(&path).is_err());
    std::fs::write(&path, original)?;
    crate::graph::restore_legacy(&path)?;
    assert_eq!(std::fs::read(&path)?, backup);
    Ok(())
}

#[test]
fn builder_activation_stale_save_preserves_unknown_nodes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
    graph.workspace = Some(Uuid::new_v4());
    let node = graph.nodes.first_mut().context("Missing node")?;
    node.x = 123.456;
    node.node_type = "missing".into();
    node.configuration = serde_json::json!({"custom":[1,2,3]});
    crate::graph::save_builder(root.path(), None, &graph)?;
    let mut changed = graph.clone();
    changed.name = "Another edit".into();
    crate::graph::save_builder(root.path(), Some(&graph), &changed)?;
    assert!(crate::graph::save_builder(root.path(), Some(&graph), &graph).is_err());
    assert_eq!(load_workflows(root.path())?, vec![Document::V2(changed)]);
    Ok(())
}

#[test]
fn builder_activation_domain_recipes_compile_with_the_installed_palette() -> Result<()> {
    let root = tempfile::tempdir()?;
    let library = TemplateStore::bind(root.path(), root.path(), Profile::Personal)?;
    let configuration: std::sync::Arc<extension_host::WorkflowConfiguration> =
        serde_json::from_str(include_str!(
            "../../../../extensions/workflow-builder/workflow.json"
        ))?;
    let mut catalog = workflow_core::Catalog::default();
    for schema in &configuration.palette {
        let node = preset(schema)?;
        catalog.register(&node.node_type, node.version, node.ports)?;
    }
    for id in ["youtube", "fullstack", "single-agent"] {
        let template = configuration
            .templates
            .iter()
            .find(|template| template.id == id)
            .context("Missing domain recipe")?;
        let mut state = BuilderState {
            library: Some(library.clone()),
            package: Some(WorkflowContribution {
                api_version: 1,
                version: "1.0.0".into(),
                digest: "0".repeat(64),
                entry: "workflow.json".into(),
                capabilities: vec!["editor".into(), "run".into()],
                configuration: configuration.clone(),
            }),
            enabled: true,
            ..Default::default()
        };
        state.start(&template.label, &template.nodes)?;
        let graph = state.document.as_ref().context("No graph")?;
        workflow_core::validate(graph, &catalog)?;
        assert!(graph.nodes.iter().all(|node| state.resolved(node)));
        assert_eq!(graph.nodes.len(), template.nodes.len());
    }
    Ok(())
}

#[test]
fn builder_activation_rejects_stale_templates_and_unsafe_imports() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = TemplateStore::bind(root.path(), root.path(), Profile::Personal)?;
    let mut stale = library.clone();
    let mut draft = Template {
        name: "Check build".into(),
        ..Default::default()
    };
    library.save(None, draft.clone())?;
    draft.name = "Other".into();
    assert!(stale.save(None, draft.clone()).is_err());
    draft
        .ports
        .push(draft.ports.first().context("Missing port")?.clone());
    assert!(library.import(&serde_json::to_string(&draft)?).is_err());
    draft.ports.pop();
    draft.prompt = "ghp_placeholder".into();
    assert!(library.import(&serde_json::to_string(&draft)?).is_err());
    draft.prompt = "sk-abcdef1234567890example".into();
    assert!(library.import(&serde_json::to_string(&draft)?).is_err());
    Ok(())
}

#[test]
fn builder_activation_rejects_basic_credentials_before_persistence() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
    let draft = Template {
        name: "Private".into(),
        prompt: "X-Auth: Basic ZmFrZTpmYWtl".into(),
        ..Default::default()
    };
    assert!(library.save(None, draft.clone()).is_err());
    assert!(library.import(&serde_json::to_string(&draft)?).is_err());
    assert!(library.latest().next().is_none());
    Ok(())
}

#[gpui::test]
fn builder_activation_switch_drops_company_form(cx: &mut gpui::TestAppContext) {
    exercise_root_switch(cx).expect("root switch");
}

#[cfg(test)]
fn exercise_root_switch(cx: &mut gpui::TestAppContext) -> Result<()> {
    cx.update(|cx| {
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
    });
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let company = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
    let personal = TemplateStore::bind(root.path(), other.path(), Profile::Personal)?;
    let legacy = WorkflowGraph::template_agents_skill_loop();
    let path = save_workflow(root.path(), &legacy)?;
    let company_root = root.path().to_path_buf();
    let personal_root = other.path().to_path_buf();
    let panel = cx.update(|cx| {
        cx.new(|cx| {
            WorkflowPanel::with_root(
                WeakEntity::new_invalid(),
                company_root.clone(),
                Some(company_root.clone()),
                company_root.clone(),
                cx,
            )
        })
    });
    cx.run_until_parked();
    let draft = Template {
        name: "Company only".into(),
        prompt: "Internal review".into(),
        ..Default::default()
    };
    let form = cx
        .add_empty_window()
        .update(|window, cx| TemplateForm::new(None, draft, window, cx))?;
    let preview =
        crate::graph::preview_upgrade(&path, company.profile)?.in_workspace(company.workspace)?;
    let graph = preview.graph().clone();
    panel.update(cx, |panel, cx| {
        assert!(
            panel
                .builder
                .library
                .as_ref()
                .is_some_and(|library| library.owns(&graph))
        );
        panel.set_builder_enabled(true, cx);
        panel.builder.document = Some(graph);
        panel.builder.upgrade = Some(preview);
        panel.builder.editing = Some(form);
        panel.set_builder_enabled(false, cx);
        panel.set_builder_enabled(true, cx);
        assert!(panel.builder.editing.is_some());
    });
    let malformed = root.path().join("invalid.json");
    std::fs::write(&malformed, b"{")?;
    panel.update(cx, |panel, cx| {
        panel.switch_root(Some(company_root.clone()), Some(company_root.clone()), cx)
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert!(
            panel
                .status_message
                .as_ref()
                .is_some_and(|(_, error)| *error)
        );
        assert!(panel.builder.refresh_failed);
        assert!(panel.builder.document.is_some());
        assert!(panel.builder.editing.is_some());
        assert!(panel.builder.upgrade.is_some());
    });
    std::fs::remove_file(malformed)?;
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(root.path().join("builder/.lock"))?;
    lock.try_lock()?;
    panel.update(cx, |panel, cx| {
        panel.switch_root(Some(company_root.clone()), Some(company_root.clone()), cx)
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert!(
            panel
                .status_message
                .as_ref()
                .is_some_and(|(_, error)| *error)
        );
        assert!(panel.builder.refresh_failed);
        assert!(panel.builder.document.is_some());
        assert!(panel.builder.editing.is_some());
        assert!(panel.builder.upgrade.is_some());
    });
    lock.unlock()?;
    panel.update(cx, |panel, cx| {
        panel.switch_root(Some(company_root.clone()), Some(company_root.clone()), cx)
    });
    cx.run_until_parked();
    panel.update(cx, |panel, cx| {
        assert!(panel.status_message.is_none());
        assert_eq!(
            panel
                .builder
                .editing
                .as_ref()
                .expect("form")
                .prompt
                .read(cx)
                .text(cx),
            "Internal review"
        );
        assert!(panel.builder.document.is_some());
        panel.submit_scoped(
            cx,
            move || Ok(company),
            |_, _, _| panic!("late Company callback applied"),
        );
        panel.switch_root(Some(personal_root.clone()), Some(personal_root), cx);
        assert!(panel.builder.editing.is_none());
        assert!(panel.builder.document.is_none());
        assert!(panel.builder.upgrade.is_none());
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert!(
            panel
                .builder
                .library
                .as_ref()
                .is_some_and(|library| library.profile == personal.profile
                    && library.latest().next().is_none())
        );
        assert!(!panel.builder.busy);
    });
    Ok(())
}

#[test]
fn builder_activation_recover_unassigned_in_original_profile_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let company = TemplateStore::bind(root.path(), root.path(), Profile::Company)?;
    let personal = TemplateStore::bind(root.path(), other.path(), Profile::Personal)?;
    let path = save_workflow(root.path(), &WorkflowGraph::template_agents_skill_loop())?;
    let graph = crate::graph::upgrade(&path, company.profile)?;
    assert!(company.visible(&graph));
    assert!(!company.owns(&graph));
    assert!(!personal.visible(&graph));
    assert!(
        crate::graph::assign_workspace(root.path(), &graph, personal.profile, personal.workspace)
            .is_err()
    );
    let assigned =
        crate::graph::assign_workspace(root.path(), &graph, company.profile, company.workspace)?;
    assert!(company.owns(&assigned));
    assert!(!personal.visible(&assigned));
    assert!(
        crate::graph::assign_workspace(root.path(), &graph, company.profile, company.workspace)
            .is_err()
    );
    assert_eq!(load_workflows(root.path())?, vec![Document::V2(assigned)]);
    crate::graph::restore_legacy(&path)?;
    Ok(())
}

#[test]
fn builder_activation_upgrade_preview_includes_access_settings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = TemplateStore::bind(root.path(), root.path(), Profile::Personal)?;
    let mut draft = Template {
        name: "Reviewer".into(),
        ..Default::default()
    };
    let id = library.save(None, draft.clone())?;
    let current = library.instantiate(id, 1)?;
    draft.harness = agent_harness::HarnessId::ClaudeCode;
    draft.permission = agent_harness::PermissionMode::Ask;
    draft.model = Some("example-model".into());
    draft.reasoning = Some(agent_harness::ReasoningLevel::High);
    library.save(Some((id, 1)), draft)?;
    let preview = upgrade_details(&current, &library.preview_upgrade(&current)?);
    for setting in [
        "read_only",
        "ask",
        "codex",
        "claude-code",
        "example-model",
        "high",
    ] {
        assert!(preview.contains(setting), "{setting} omitted");
    }
    Ok(())
}
