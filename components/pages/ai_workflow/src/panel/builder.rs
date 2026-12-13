use super::*;
use gpui::{Point, point};

use std::collections::HashSet;
use workflow_core::{Binding, Catalog, PortDirection, PortType};

pub enum GraphEdit {
    Move(String, Point<Pixels>),
    Connect(Edge),
    DeleteNode(String),
    DeleteWire(String),
    Undo,
}

#[derive(Clone, Copy)]
pub struct Viewport {
    pub offset: Point<Pixels>,
    pub zoom: f32,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            offset: point(px(70.), px(120.)),
            zoom: 1.,
        }
    }
}
impl Viewport {
    pub fn screen_to_world(&self, point: Point<Pixels>) -> Point<Pixels> {
        (point - self.offset) / self.zoom
    }
    fn screen(&self, world: Point<Pixels>) -> Point<Pixels> {
        world * self.zoom + self.offset
    }
}

fn file_node(path: &str) -> Result<Node> {
    let path = std::path::Path::new(path);
    ensure!(
        path.components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "Use a file within this project"
    );
    let label = path
        .file_name()
        .context("Choose a file")?
        .to_string_lossy()
        .to_string();
    Ok(Node {
        id: Uuid::new_v4().to_string(),
        label,
        node_type: "context_file".into(),
        version: 1,
        configuration: serde_json::json!({"type":"context_file","path":path}),
        x: 0.,
        y: 0.,
        ports: workflow_core::migrated_ports("context_file"),
        bindings: Default::default(),
        worker: None,
        policy: ExecutionPolicy::Automatic,
    })
}
impl BuilderState {
    fn graph(&self) -> Result<&GraphV2> {
        self.document.as_ref().context("Open a workflow")
    }
    fn editable(&self) -> Result<()> {
        ensure!(
            self.enabled && !self.busy && !self.refresh_failed,
            "Enable Builder and wait for this workspace to load"
        );
        ensure!(
            self.library.as_ref().is_some_and(|library| self
                .document
                .as_ref()
                .is_some_and(|graph| library.owns(graph))),
            "Workflow belongs to another workspace"
        );
        Ok(())
    }
    fn catalog(&self) -> Result<Catalog> {
        let mut catalog = Catalog::default();
        for schema in &self
            .package
            .as_ref()
            .context("Enable Builder")?
            .configuration
            .palette
        {
            catalog.register(&schema.id, 1, schema.ports.clone())?;
        }
        let mut seen = HashSet::new();
        for node in &self.graph()?.nodes {
            ensure!(
                self.resolved(node),
                "Restore {} v{} before connecting or running",
                node.node_type,
                node.version
            );
            if node.node_type.starts_with("template:")
                && seen.insert((&node.node_type, node.version))
            {
                catalog.register(&node.node_type, node.version, node.ports.clone())?;
            }
        }
        Ok(catalog)
    }
    pub(super) fn checkpoint(&mut self) {
        if let Some(graph) = self.document.as_ref() {
            if self.undo.len() >= 50 {
                self.undo.pop_front();
            }
            self.undo.push_back((graph.clone(), self.selected.clone()));
        }
        self.proposal = None;
    }
    fn nudge(&self, dx: f32, dy: f32) -> Result<GraphEdit> {
        let node = self.selected()?;
        Ok(GraphEdit::Move(
            node.id.clone(),
            point(px(node.x + dx), px(node.y + dy)),
        ))
    }
    fn edit(&mut self, edit: GraphEdit) -> Result<()> {
        self.editable()?;
        let mut graph = self.graph()?.clone();
        let mut selected = self.selected.clone();
        match edit {
            GraphEdit::Undo => {
                let (mut prior, selection) = self.undo.pop_back().context("No edits to undo")?;
                prior.revision = graph.revision;
                self.document = Some(prior);
                self.selected = selection;
                self.proposal = None;
                return Ok(());
            }
            GraphEdit::Move(id, position) => {
                let node = graph
                    .nodes
                    .iter_mut()
                    .find(|node| node.id == id)
                    .context("Node no longer available")?;
                node.x = position.x.into();
                node.y = position.y.into();
                ensure!(node.x.is_finite() && node.y.is_finite(), "Invalid position");
                selected = Some(id);
            }
            GraphEdit::DeleteNode(id) => {
                graph.nodes.retain(|node| node.id != id);
                graph
                    .edges
                    .retain(|edge| edge.from.node != id && edge.to.node != id);
                for node in &mut graph.nodes {
                    node.bindings.retain(|_,binding| !matches!(binding,Binding::Output{source,..} if source.node==id));
                }
                selected = None;
            }
            GraphEdit::DeleteWire(id) => graph.edges.retain(|edge| edge.id != id),
            GraphEdit::Connect(edge) => {
                workflow_core::try_connect(&mut graph, edge, &self.catalog()?)?
            }
        }
        if self.graph()? != &graph {
            self.checkpoint();
            self.document = Some(graph);
            self.selected = selected;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn launch(&self) -> Result<crate::client::Launch> {
        self.editable()?;
        let mut revision = self.graph()?.clone();
        ensure!(
            Some(&revision) == self.saved.as_ref(),
            "Save this revision before running"
        );
        ensure!(!revision.nodes.is_empty(), "Add a node first");
        ensure!(
            revision.coordinator == CoordinatorRef::Local,
            "Choose a local workflow"
        );
        let package = self.package.as_ref().context("Enable Builder")?;
        ensure!(
            package
                .capabilities
                .iter()
                .any(|capability| capability == "run"),
            "Builder has no run capability"
        );
        workflow_core::validate(&revision, &self.catalog()?)?;
        for node in &mut revision.nodes {
            if node.node_type.starts_with("template:")
                || package
                    .configuration
                    .palette
                    .iter()
                    .any(|entry| entry.id == node.node_type && entry.category == "actor")
            {
                *node = crate::templates::native_actor(node)?;
            }
        }
        workflow_core::validate(&revision, &workflow_runtime::worker::runtime_catalog()?)?;
        Ok(crate::client::Launch {
            key: Uuid::new_v4(),
            owner: CoordinatorRef::Local,
            package_digest: package.digest.clone(),
            revision,
        })
    }
}

#[cfg(unix)]
use crate::client::{self, ApprovedRun};
#[cfg(unix)]
use agent_harness::CancellationToken;
#[cfg(unix)]
use workflow_runtime::providers::ProviderRef;

#[cfg(unix)]
#[derive(Default)]
pub(super) struct RunControls {
    task: Option<gpui::Task<()>>,
    active: Option<(ApprovedRun, CancellationToken)>,
    diffs: Vec<Uuid>,
    message: String,
}
#[cfg(unix)]
impl Drop for RunControls {
    fn drop(&mut self) {
        if let Some((_, token)) = &self.active {
            token.cancel();
        }
        // Let cancellation reach the daemon and release its package pin after a workspace change.
        if let Some(task) = self.task.take() {
            task.detach();
        }
    }
}

#[cfg(unix)]
impl WorkflowPanel {
    fn launch_builder(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        self.launch_builder_with(client::connect_local, window, cx)
    }

    fn launch_builder_with<F>(
        &mut self,
        connect: impl FnOnce(Uuid) -> F + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<client::Coordinator>> + Send + 'static,
    {
        if self.builder.run.active.is_some() {
            anyhow::bail!("Stop the active run before launching another")
        }
        let launch = self.builder.launch()?;
        let root = self.project_root.clone().context("Open a local project")?;
        let profile = launch.revision.profile;
        let provider = self.builder.provider;
        let approved = ApprovedRun::new(launch, root.clone(), provider)?;
        let key = approved.launch.key;
        let mut summary = format!(
            "Revision {} · {:?}\n{}\nProfile {} · Workspace {}\nLocal worker · 1 MiB per step · 5 minutes\n",
            approved.launch.revision.revision,
            self.builder
                .library
                .as_ref()
                .context("Profile missing")?
                .kind,
            root.display(),
            profile,
            approved.scope.workspace
        );
        for node in &approved.launch.revision.nodes {
            summary.push_str(&format!(
                "\n{} · {}\n{}",
                node.label, node.node_type, node.configuration
            ));
        }
        if let Some(reference) = provider {
            summary.push_str(&format!(
                "\nProvider endpoint {} · credential reference {}",
                reference.endpoint, reference.credential
            ));
        }
        summary.push_str("\nOnly grant trusted workflows. Agents can send committed project files and step outputs to the registered provider. Changes stay in a disposable checkout. Bun runs in Docker without network access.");
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "Grant access for this local run?",
            Some(&summary),
            &["Cancel", "Grant and run"],
            cx,
        );
        let store = ExtensionStore::try_global(cx).context("Extension host unavailable")?;
        let token = CancellationToken::new();
        self.builder.run.active = Some((approved.clone(), token.clone()));
        self.builder.run.message = "Waiting for access".into();
        self.builder.run.task = Some(cx.spawn(async move |this, cx| {
            let mut pinned = false;
            let mut uncertain = false;
            let result: Result<Option<client::RunReport>> = async {
                if answer.await? != 1 || token.is_cancelled() {
                    return Ok(None);
                }
                this.update(cx, |panel, cx| {
                    panel.builder.editable()?;
                    ensure!(
                        panel.builder.graph()?.id == approved.launch.revision.id
                            && panel.builder.graph()?.revision == approved.launch.revision.revision
                            && panel.builder.document == panel.builder.saved,
                        "Review this changed revision again"
                    );
                    panel.builder.run.message = "Running locally…".into();
                    panel.builder.run.diffs.clear();
                    cx.notify();
                    Ok::<_, anyhow::Error>(())
                })??;
                let package = store
                    .update(cx, |store, cx| store.pin_workflow(key, cx))
                    .await?;
                pinned = true;
                ensure!(
                    package.digest == approved.launch.package_digest,
                    "Builder changed. Review again"
                );
                if token.is_cancelled() {
                    return Ok(None);
                }
                let client = gpui_tokio::Tokio::spawn_result(cx, connect(profile)).await?;
                uncertain = true;
                let report = gpui_tokio::Tokio::spawn_result(cx, async move {
                    approved.execute(client, token).await
                })
                .await?;
                uncertain = false;
                Ok(Some(report))
            }
            .await;
            if result.as_ref().err().is_some_and(|error| {
                matches!(
                    error.downcast_ref(),
                    Some(
                        client::CoordinatorError::Invalid
                            | client::CoordinatorError::Denied
                            | client::CoordinatorError::Conflict
                    )
                )
            }) {
                uncertain = false;
            }
            let release = if pinned && !uncertain {
                store
                    .update(cx, |store, cx| store.release_workflow(key, cx))
                    .await
            } else {
                Ok(())
            };
            if let Err(error) = this.update(cx, |panel, cx| {
                let controls = &mut panel.builder.run;
                if !controls
                    .active
                    .as_ref()
                    .is_some_and(|(run, _)| run.launch.key == key)
                {
                    return;
                }
                if !uncertain {
                    controls.active = None;
                }
                controls.task = None;
                controls.message = match result {
                    Ok(Some(report)) => {
                        controls.diffs = report.diffs;
                        format!(
                            "{:?} · {} {}",
                            report.status,
                            report.run,
                            report.failure.unwrap_or_default()
                        )
                    }
                    Ok(None) => "Launch canceled".into(),
                    Err(error) => format!(
                        "{error:#}{}",
                        if uncertain {
                            " · Outcome unknown. Stop to reconcile this launch."
                        } else {
                            ""
                        }
                    ),
                };
                if let Err(error) = release {
                    controls
                        .message
                        .push_str(&format!(" · Failed to release package pin: {error}"));
                }
                cx.notify();
            }) {
                log::warn!("Workflow panel closed: {error}")
            }
        }));
        Ok(())
    }

    fn stop_builder(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let controls = &mut self.builder.run;
        let (approved, cancel) = controls.active.clone().context("No active run")?;
        cancel.cancel();
        controls.message = "Stopping…".into();
        if controls.task.is_none() {
            let store = ExtensionStore::try_global(cx).context("Extension host unavailable")?;
            let key = approved.launch.key;
            let task = gpui_tokio::Tokio::spawn_result(cx, async move {
                let client = client::connect_local(approved.scope.profile).await?;
                approved.execute(client, cancel).await
            });
            controls.task = Some(cx.spawn(async move |this, cx| {
                let result = task.await;
                let release = if result.is_ok() {
                    store
                        .update(cx, |store, cx| store.release_workflow(key, cx))
                        .await
                } else {
                    Ok(())
                };
                if let Err(error) = this.update(cx, |panel, cx| {
                    let controls = &mut panel.builder.run;
                    if !controls
                        .active
                        .as_ref()
                        .is_some_and(|(run, _)| run.launch.key == key)
                    {
                        return;
                    }
                    controls.task = None;
                    controls.message = match result {
                        Ok(report) => {
                            controls.active = None;
                            controls.diffs = report.diffs;
                            format!("{:?} · {}", report.status, report.run)
                        }
                        Err(error) => format!("Stop failed. Retry Stop · {error}"),
                    };
                    if let Err(error) = release {
                        controls
                            .message
                            .push_str(&format!(" · Pin release failed: {error}"));
                    }
                    cx.notify();
                }) {
                    log::warn!("Workflow panel closed: {error}")
                }
            }));
        }
        Ok(())
    }

    fn review_patch(&mut self, id: Uuid, window: &Window, cx: &mut Context<Self>) -> Result<()> {
        let library = self
            .builder
            .library
            .as_ref()
            .context("Profile unavailable")?;
        let scope = workflow_runtime::artifacts::Scope {
            profile: library.profile,
            workspace: library.workspace,
        };
        ensure!(
            self.builder.run.diffs.contains(&id),
            "Review the latest run"
        );
        let task = gpui_tokio::Tokio::spawn_result(cx, client::connect_local(scope.profile));
        self.builder.review = Some(cx.spawn_in(window, async move |this, cx| {
            let result: Result<_> = async {
                let client = task.await?;
                cx.update(|window, cx| {
                    crate::local_services::review_diff(client, scope, id, client::QUOTA, window, cx)
                })?
                .await
            }
            .await;
            if let Err(error) = this.update(cx, |panel, cx| {
                panel.status_message = Some(match result {
                    Ok(Some(_)) => ("Diff approved · checkout unchanged".into(), false),
                    Ok(None) => ("Review canceled".into(), false),
                    Err(error) => (error.to_string().into(), true),
                });
                cx.notify();
            }) {
                log::warn!("Workflow panel closed: {error}")
            }
        }));
        Ok(())
    }
}

use crate::RunWorkflow;
use gpui::{Hsla, KeyDownEvent, MouseButton, PathBuilder, canvas};

pub(crate) struct BuilderCanvas {
    panel: WeakEntity<WorkflowPanel>,
    _subscription: gpui::Subscription,
    document: Uuid,
    viewport: Viewport,
    drag: Option<Drag>,
    source: Option<Endpoint>,
    wire: Option<String>,
    port: usize,
    palette: Option<usize>,
    settings: Option<Settings>,
    error: Option<String>,
}
enum Drag {
    Add(usize),
    Node(String, Point<Pixels>, Point<Pixels>),
    Pan(Point<Pixels>, Point<Pixels>),
    Wire(Point<Pixels>, Point<Pixels>),
}
struct Settings {
    node: Node,
    worker: Entity<Editor>,
    prompt: Entity<Editor>,
    endpoint: Entity<Editor>,
    credential: Entity<Editor>,
}
impl WorkflowPanel {
    pub(super) fn open_builder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let panel = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            if let Err(error) = workspace.update(cx, |workspace, cx| {
                let Some(panel) = panel.upgrade() else { return };
                let existing = workspace
                    .items_of_type::<WorkflowView>(cx)
                    .find(|view| view.read(cx).builder.is_some());
                if let Some(existing) = existing {
                    workspace.activate_item(&existing, true, true, window, cx);
                    return;
                }
                let view = cx.new(|cx| WorkflowView::new_builder(&panel, window, cx));
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            }) {
                log::warn!("Cannot open workflow workspace: {error}")
            }
        })
    }
}
impl BuilderCanvas {
    fn reset(&mut self) {
        self.source = None;
        self.wire = None;
        self.settings = None;
        self.drag = None;
        self.palette = None;
        self.port = 0;
        self.error = None;
    }
    fn change<T>(
        &self,
        cx: &mut Context<WorkflowView>,
        change: impl FnOnce(&mut WorkflowPanel, &mut Context<WorkflowPanel>) -> Result<T>,
    ) -> Result<T> {
        self.panel.update(cx, |panel, cx| {
            ensure!(
                panel.builder.graph()?.id == self.document,
                "Workflow changed"
            );
            let result = change(panel, cx);
            cx.notify();
            result
        })?
    }
    fn choose(&mut self, id: String, cx: &mut Context<WorkflowView>) -> Result<()> {
        self.change(cx, |panel, _| {
            panel.builder.selected = Some(id);
            panel.builder.proposal = None;
            Ok(())
        })?;
        self.port = 0;
        self.settings = None;
        self.wire = None;
        Ok(())
    }
    fn handle_port(&mut self, endpoint: Endpoint, cx: &mut Context<WorkflowView>) -> Result<()> {
        let source = self.source.clone();
        let connected = self.change(cx, |panel, _| {
            let state = &mut panel.builder;
            state.editable()?;
            let graph = state.graph()?;
            let port = find_port(graph, &endpoint)?;
            if source.is_none() {
                ensure!(
                    port.direction == PortDirection::Output,
                    "Start at an output"
                );
                return Ok(false);
            }
            let from = source.context("Choose an output")?;
            let kind = if find_port(graph, &from)?.kind == PortType::Flow {
                EdgeKind::Flow
            } else {
                EdgeKind::Data
            };
            let branch = branch(&from, &kind);
            state.edit(GraphEdit::Connect(Edge {
                id: Uuid::new_v4().to_string(),
                from,
                to: endpoint.clone(),
                kind,
                branch,
            }))?;
            Ok(true)
        })?;
        self.source = (!connected).then_some(endpoint);
        self.wire = None;
        self.drag = None;
        Ok(())
    }
    fn configure(&mut self, window: &mut Window, cx: &mut Context<WorkflowView>) -> Result<()> {
        let (node, endpoint, credential) = self.change(cx, |panel, _| {
            panel.builder.editable()?;
            #[cfg(unix)]
            let (endpoint, credential) = panel
                .builder
                .provider
                .map(|provider| {
                    (
                        provider.endpoint.to_string(),
                        provider.credential.to_string(),
                    )
                })
                .unwrap_or_default();
            #[cfg(not(unix))]
            let (endpoint, credential) = (String::new(), String::new());
            Ok((panel.builder.selected()?.clone(), endpoint, credential))
        })?;
        let mut input = |text: String| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(text, window, cx);
                editor
            })
        };
        let fields = Settings {
            worker: input(
                node.worker
                    .map(|worker| worker.to_string())
                    .unwrap_or_default(),
            ),
            prompt: input(
                node.configuration
                    .get("prompt")
                    .or_else(|| node.configuration.get("path"))
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .into(),
            ),
            endpoint: input(endpoint),
            credential: input(credential),
            node,
        };
        window.focus(&fields.worker.focus_handle(cx), cx);
        self.reset();
        self.settings = Some(fields);
        Ok(())
    }
    fn apply_settings(&mut self, cx: &mut Context<WorkflowView>) -> Result<()> {
        let fields = self.settings.as_ref().context("Open settings")?;
        let mut node = fields.node.clone();
        let uuid = |editor: &Entity<Editor>| -> Result<_> {
            let text = editor.read(cx).text(cx);
            if text.trim().is_empty() {
                return Ok(None);
            }
            let id = Uuid::parse_str(text.trim()).context("Enter a UUID, never an API key")?;
            ensure!(!id.is_nil(), "Enter a nonzero UUID");
            Ok(Some(id))
        };
        node.worker = uuid(&fields.worker)?;
        let prompt = fields.prompt.read(cx).text(cx);
        let actor = node.configuration["type"] == "harness_step";
        if actor {
            node.configuration["prompt"] = prompt.into();
            crate::templates::Template::from_node(&node)?.validate()?;
        } else if node.node_type == "context_file" {
            let file = file_node(&prompt)?;
            node.configuration = file.configuration;
            node.label = file.label;
        }
        let endpoint = uuid(&fields.endpoint)?;
        let credential = uuid(&fields.credential)?;
        ensure!(
            endpoint.is_some() == credential.is_some(),
            "Supply both registered IDs or leave both blank"
        );
        self.change(cx, |panel, _| {
            let state = &mut panel.builder;
            state.editable()?;
            ensure!(state.selected()?.id == node.id, "Select the same node");
            state.checkpoint();
            let active = state
                .document
                .as_mut()
                .and_then(|graph| graph.nodes.iter_mut().find(|active| active.id == node.id))
                .context("Select a node")?;
            node.x = active.x;
            node.y = active.y;
            *active = node;
            #[cfg(unix)]
            {
                state.provider =
                    endpoint
                        .zip(credential)
                        .map(|(endpoint, credential)| ProviderRef {
                            profile: state
                                .library
                                .as_ref()
                                .map(|library| library.profile)
                                .unwrap_or_default(),
                            harness: agent_harness::HarnessId::ClaudeCode,
                            endpoint,
                            credential,
                        });
            }
            Ok(())
        })?;
        self.settings = None;
        Ok(())
    }
}

fn find_port<'a>(graph: &'a GraphV2, endpoint: &Endpoint) -> Result<&'a workflow_core::Port> {
    graph
        .nodes
        .iter()
        .find(|node| node.id == endpoint.node)
        .and_then(|node| node.ports.iter().find(|port| port.name == endpoint.port))
        .context("Choose an available port")
}
fn branch(from: &Endpoint, kind: &EdgeKind) -> EdgeBranch {
    match (from.port.as_str(), kind) {
        ("true", EdgeKind::Flow) => EdgeBranch::OnTrue,
        ("false", EdgeKind::Flow) => EdgeBranch::OnFalse,
        _ => EdgeBranch::Always,
    }
}

#[derive(Clone, Copy)]
enum ActionKind {
    Undo,
    Delete,
    Reverse,
    Flow,
    Data,
    Async,
    Bidi,
    Save,
    Run,
    Stop,
    Patch(Uuid),
    Settings,
    Apply,
    Claude,
    Palette,
    Add(usize),
    Zoom(f32),
    Cancel,
}

impl WorkflowView {
    fn new_builder(
        panel: &Entity<WorkflowPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let document = panel
            .read(cx)
            .builder
            .document
            .as_ref()
            .map(|graph| graph.id)
            .unwrap_or_default();
        let mut view = Self::new(
            WorkflowGraph {
                id: document,
                name: "Workflow Builder".into(),
                description: String::new(),
                cwd: None,
                nodes: Vec::new(),
                edges: Vec::new(),
            },
            PathBuf::new(),
            PathBuf::new(),
            window,
            cx,
        );
        view.builder =
            Some(BuilderCanvas {
                panel: panel.downgrade(),
                _subscription: cx.observe(panel, |view, panel, cx| {
                    if let Some(canvas) = view.builder.as_mut() {
                        let state = &panel.read(cx).builder;
                        let document = state
                            .document
                            .as_ref()
                            .map(|graph| graph.id)
                            .unwrap_or_default();
                        if document != canvas.document || !state.enabled || state.refresh_failed {
                            canvas.reset();
                            canvas.viewport = Viewport::default();
                            canvas.document = document;
                        }
                        if canvas.settings.as_ref().is_some_and(|settings| {
                            Some(&settings.node.id) != state.selected.as_ref()
                        }) {
                            canvas.settings = None;
                        }
                    }
                    cx.notify();
                }),
                document,
                viewport: Viewport::default(),
                drag: None,
                source: None,
                wire: None,
                settings: None,
                port: 0,
                palette: None,
                error: None,
            });
        view
    }

    pub fn apply_edit(&mut self, edit: GraphEdit, cx: &mut Context<Self>) -> Result<()> {
        self.builder
            .as_ref()
            .context("Open Builder")?
            .change(cx, |panel, _| panel.builder.edit(edit))?;
        cx.notify();
        Ok(())
    }

    fn interact(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut BuilderCanvas, &mut Window, &mut Context<Self>) -> Result<()>,
    ) {
        if let Some(canvas) = self.builder.as_mut() {
            self.focus_handle.focus(window, cx);
            canvas.error = action(canvas, window, cx)
                .err()
                .map(|error| error.to_string());
            cx.notify();
        }
    }
}

impl BuilderState {
    fn choices(&self) -> Vec<(String, Result<Node>)> {
        let mut choices = vec![("File · AGENTS.md".into(), file_node("AGENTS.md"))];
        if let Some(library) = &self.library {
            choices.extend(library.latest().into_iter().map(|(id, version, draft)| {
                (
                    format!("My Nodes · {}", draft.name),
                    library.instantiate(id, version),
                )
            }));
        }
        if let Some(package) = &self.package {
            choices.extend(
                package
                    .configuration
                    .palette
                    .iter()
                    .map(|schema| (schema.label.clone(), preset(schema))),
            );
        }
        choices
    }

    fn rewire(&self, id: &str, action: ActionKind) -> Result<Edge> {
        let graph = self.graph()?;
        let mut edge = graph
            .edges
            .iter()
            .find(|edge| edge.id == id)
            .context("Select a wire")?
            .clone();
        edge.kind = match action {
            ActionKind::Flow => EdgeKind::Flow,
            ActionKind::Data => EdgeKind::Data,
            ActionKind::Async => EdgeKind::Async,
            ActionKind::Bidi => EdgeKind::Bidi {
                initiator: edge.from.node.clone(),
                max_turns: 4,
                timeout_ms: 60000,
            },
            ActionKind::Reverse => {
                let kind = &find_port(graph, &edge.from)?.kind;
                std::mem::swap(&mut edge.from, &mut edge.to);
                for (endpoint, direction) in [
                    (&mut edge.from, PortDirection::Output),
                    (&mut edge.to, PortDirection::Input),
                ] {
                    let node = graph
                        .nodes
                        .iter()
                        .find(|node| node.id == endpoint.node)
                        .context("Missing node")?;
                    let mut matches = node
                        .ports
                        .iter()
                        .filter(|port| port.direction == direction && &port.kind == kind);
                    endpoint.port = matches
                        .next()
                        .context("No compatible reverse port")?
                        .name
                        .clone();
                    ensure!(matches.next().is_none(), "Choose a specific branch instead");
                }
                edge.kind
            }
            _ => anyhow::bail!("Choose a wire operation"),
        };
        let data = edge.kind == EdgeKind::Data;
        if data != (find_port(graph, &edge.from)?.kind != PortType::Flow) {
            let from = graph
                .nodes
                .iter()
                .find(|node| node.id == edge.from.node)
                .context("Missing source")?;
            let to = graph
                .nodes
                .iter()
                .find(|node| node.id == edge.to.node)
                .context("Missing destination")?;
            let mut pairs = from
                .ports
                .iter()
                .filter(|port| {
                    port.direction == PortDirection::Output && (port.kind != PortType::Flow) == data
                })
                .flat_map(|output| {
                    to.ports
                        .iter()
                        .filter(move |input| {
                            input.direction == PortDirection::Input && input.kind == output.kind
                        })
                        .map(move |input| (output, input))
                });
            let (output, input) = pairs
                .next()
                .context("No compatible ports for that wire type")?;
            ensure!(
                pairs.next().is_none(),
                "Several port pairs match. Connect the specific ports instead"
            );
            edge.from.port = output.name.clone();
            edge.to.port = input.name.clone();
        }
        edge.branch = branch(&edge.from, &edge.kind);
        Ok(edge)
    }
}

impl BuilderCanvas {
    fn add(
        &mut self,
        index: usize,
        drop: Option<Point<Pixels>>,
        cx: &mut Context<WorkflowView>,
    ) -> Result<()> {
        let position = self
            .viewport
            .screen_to_world(drop.unwrap_or(point(px(120.), px(100.))));
        self.change(cx, |panel, _| {
            panel.builder.editable()?;
            let node = panel
                .builder
                .choices()
                .into_iter()
                .nth(index)
                .context("Preset unavailable")?
                .1?;
            let mut x = f32::from(position.x);
            let mut y = f32::from(position.y);
            if drop.is_none() {
                let mut obstacles: Vec<_> = panel
                    .builder
                    .graph()?
                    .nodes
                    .iter()
                    .filter(|other| (other.x - x).abs() < WIDTH + 22.)
                    .collect();
                obstacles.sort_by(|a, b| a.y.total_cmp(&b.y));
                for other in obstacles {
                    if y < other.y + height(other) + 22. && y + height(&node) + 22. > other.y {
                        y = other.y + height(other) + 22.;
                    }
                }
            } else {
                x -= WIDTH / 2.;
                y -= height(&node) / 2.;
            }
            panel.builder.insert(node)?;
            let node = panel
                .builder
                .document
                .as_mut()
                .and_then(|graph| graph.nodes.last_mut())
                .context("Could not insert node")?;
            node.x = x;
            node.y = y;
            Ok(())
        })?;
        self.reset();
        Ok(())
    }
    fn action(
        &mut self,
        action: ActionKind,
        window: &mut Window,
        cx: &mut Context<WorkflowView>,
    ) -> Result<()> {
        use ActionKind::*;
        match action {
            Cancel => self.reset(),
            Zoom(delta) => self.viewport.zoom = (self.viewport.zoom + delta).clamp(0.5, 1.75),
            Palette => {
                self.reset();
                self.palette = Some(0);
            }
            Add(index) => self.add(index, None, cx)?,
            Settings => self.configure(window, cx)?,
            Apply => self.apply_settings(cx)?,
            Claude => {
                self.settings
                    .as_mut()
                    .context("Open settings")?
                    .node
                    .configuration["harness"] = "claude-code".into()
            }
            Save => self.change(cx, |panel, cx| {
                panel.builder.editable()?;
                panel.status_message = None;
                if panel.builder.document != panel.builder.saved {
                    panel.save_draft(cx)?;
                }
                Ok(())
            })?,
            #[cfg(unix)]
            Run => self.change(cx, |panel, cx| panel.launch_builder(window, cx))?,
            #[cfg(unix)]
            Stop => self.change(cx, |panel, cx| panel.stop_builder(cx))?,
            #[cfg(unix)]
            Patch(id) => self.change(cx, |panel, cx| panel.review_patch(id, window, cx))?,
            #[cfg(not(unix))]
            Run | Stop | Patch(_) => anyhow::bail!("Local execution requires macOS or Linux"),
            _ => {
                self.change(cx, |panel, _| {
                    let state = &mut panel.builder;
                    let edit = match action {
                        Undo => GraphEdit::Undo,
                        Delete => {
                            if let Some(id) = self.wire.clone() {
                                GraphEdit::DeleteWire(id)
                            } else {
                                GraphEdit::DeleteNode(state.selected()?.id.clone())
                            }
                        }
                        _ => GraphEdit::Connect(
                            state.rewire(self.wire.as_deref().context("Select a wire")?, action)?,
                        ),
                    };
                    state.edit(edit)
                })?;
                if matches!(action, Delete | Undo) {
                    self.reset()
                }
            }
        }
        Ok(())
    }
    fn handles_key(&self, event: &KeyDownEvent, cx: &App) -> bool {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let plain = modifiers == gpui::Modifiers::none();
        if plain && key == "escape" {
            return true;
        }
        let Some(panel) = self.panel.upgrade() else {
            return false;
        };
        let state = &panel.read(cx).builder;
        if state.refresh_failed || !state.enabled {
            return plain && key == "s";
        }
        if self.palette.is_some() {
            return plain && matches!(key, "up" | "down" | "enter");
        }
        if modifiers == gpui::Modifiers::command() || modifiers == gpui::Modifiers::control() {
            return matches!(key, "s" | "z" | "enter");
        }
        if modifiers == gpui::Modifiers::shift() {
            return matches!(key, "up" | "down" | "left" | "right" | "tab" | "+");
        }
        plain
            && matches!(
                key,
                "a" | "w"
                    | "delete"
                    | "backspace"
                    | "="
                    | "+"
                    | "-"
                    | "f"
                    | "d"
                    | "b"
                    | "r"
                    | "y"
                    | "s"
                    | "tab"
                    | "left"
                    | "right"
                    | "up"
                    | "down"
                    | "e"
                    | "p"
                    | "enter"
                    | "c"
            )
    }
    fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<WorkflowView>,
    ) -> Result<()> {
        use ActionKind::*;
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "escape" {
            self.reset();
            return Ok(());
        }
        let panel = self.panel.upgrade().context("Panel closed")?;
        let state = &panel.read(cx).builder;
        if !state.enabled || state.refresh_failed {
            if key == "s" && !modifiers.platform && !modifiers.control {
                return self.action(Stop, window, cx);
            }
            return Ok(());
        }
        if let Some(index) = self.palette {
            let count = self.change(cx, |panel, _| Ok(panel.builder.choices().len()))?;
            match key {
                "up" => self.palette = Some((index + count - 1) % count),
                "down" => self.palette = Some((index + 1) % count),
                "enter" => self.action(Add(index), window, cx)?,
                _ => {}
            }
            return Ok(());
        }
        if modifiers.platform || modifiers.control {
            return match key {
                "z" => self.action(Undo, window, cx),
                "s" => self.action(Save, window, cx),
                "enter" => self.action(Run, window, cx),
                _ => Ok(()),
            };
        }
        let action = match key {
            "a" => Palette,
            "w" => Settings,
            "delete" | "backspace" => Delete,
            "=" | "+" => Zoom(0.1),
            "-" => Zoom(-0.1),
            "f" => Flow,
            "d" => Data,
            "b" => Bidi,
            "r" => Reverse,
            "y" => Async,
            "s" => Stop,
            "tab" => {
                let id = self.change(cx, |panel, _| {
                    let state = &panel.builder;
                    let nodes = &state.graph()?.nodes;
                    ensure!(!nodes.is_empty(), "Press A to add a node");
                    let current = nodes
                        .iter()
                        .position(|node| Some(&node.id) == state.selected.as_ref());
                    let index = current.map_or(0, |index| {
                        if modifiers.shift {
                            (index + nodes.len() - 1) % nodes.len()
                        } else {
                            (index + 1) % nodes.len()
                        }
                    });
                    Ok(nodes.get(index).context("Select node")?.id.clone())
                })?;
                return self.choose(id, cx);
            }
            "left" | "right" | "up" | "down" => {
                let (dx, dy) = match key {
                    "left" => (-16., 0.),
                    "right" => (16., 0.),
                    "up" => (0., -16.),
                    _ => (0., 16.),
                };
                if modifiers.shift {
                    self.viewport.offset += point(px(dx * 3.), px(dy * 3.));
                    return Ok(());
                }
                return self.change(cx, |panel, _| {
                    panel.builder.edit(panel.builder.nudge(dx, dy)?)
                });
            }
            "e" => {
                let wire = self.change(cx, |panel, _| {
                    let edges = &panel.builder.graph()?.edges;
                    ensure!(!edges.is_empty(), "No wires yet");
                    let next = edges
                        .iter()
                        .position(|edge| Some(&edge.id) == self.wire.as_ref())
                        .map_or(0, |index| (index + 1) % edges.len());
                    Ok(edges.get(next).context("Select wire")?.id.clone())
                })?;
                self.reset();
                self.wire = Some(wire);
                return Ok(());
            }
            "p" => {
                self.port = self.port.wrapping_add(1);
                return Ok(());
            }
            "enter" | "c" => {
                let endpoint = self.change(cx, |panel, _| {
                    let node = panel.builder.selected()?;
                    let port = node
                        .ports
                        .get(self.port % node.ports.len().max(1))
                        .context("Select a port")?;
                    Ok(Endpoint {
                        node: node.id.clone(),
                        port: port.name.clone(),
                    })
                })?;
                return self.handle_port(endpoint, cx);
            }
            _ => return Ok(()),
        };
        self.action(action, window, cx)
    }
}

fn control(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    action: ActionKind,
    cx: &Context<WorkflowView>,
) -> AnyElement {
    Button::new(id.into(), label.into())
        .on_click(cx.listener(move |view, _, window, cx| {
            view.interact(window, cx, |canvas, window, cx| {
                canvas.action(action, window, cx)
            })
        }))
        .into_any_element()
}

const WIDTH: f32 = 190.;
fn height(node: &Node) -> f32 {
    (node.ports.len() as f32 * 23.).max(102.)
}
fn position(node: &Node) -> Point<Pixels> {
    point(px(node.x), px(node.y))
}
fn handle(node: &Node, port: &workflow_core::Port) -> Point<Pixels> {
    let side = node
        .ports
        .iter()
        .filter(|other| other.direction == port.direction);
    let count = side.clone().count();
    let index = side
        .clone()
        .position(|other| other.name == port.name)
        .unwrap_or_default();
    let y = height(node) * (index + 1) as f32 / (count + 1) as f32;
    let inset = if diamond(node) {
        (y / height(node) - 0.5).abs() * WIDTH
    } else {
        0.
    };
    point(
        px(if port.direction == PortDirection::Input {
            inset
        } else {
            WIDTH - inset
        }),
        px(y),
    )
}
fn diamond(node: &Node) -> bool {
    node.configuration["shape"] == "decision" || node.node_type == "condition_loop"
}
fn wire_label(edge: &Edge) -> &'static str {
    match edge.branch {
        EdgeBranch::OnTrue => "Yes",
        EdgeBranch::OnFalse => "No",
        _ => match edge.kind {
            EdgeKind::Flow => "→",
            EdgeKind::Data => "Data",
            EdgeKind::Async => "Async",
            EdgeKind::Bidi { .. } => "⇄",
        },
    }
}

fn paint_wire(
    start: Point<Pixels>,
    end: Point<Pixels>,
    color: Hsla,
    bidi: bool,
    window: &mut Window,
) {
    let span = ((end.x - start.x).abs() * 0.5).max(px(48.));
    let first = point(start.x + span, start.y);
    let last = point(end.x - span, end.y);
    let mut stroke = PathBuilder::stroke(px(2.5));
    stroke.move_to(start);
    stroke.cubic_bezier_to(end, first, last);
    if let Ok(path) = stroke.build() {
        window.paint_path(path, color)
    }
    crate::canvas_view::paint_arrowhead(window, last, end, color);
    if bidi {
        crate::canvas_view::paint_arrowhead(window, first, start, color)
    }
}

impl BuilderCanvas {
    fn node(
        &self,
        node: &Node,
        selected: bool,
        resolved: bool,
        cx: &Context<WorkflowView>,
    ) -> AnyElement {
        let zoom = self.viewport.zoom;
        let origin = self.viewport.screen(position(node));
        let colors = cx.theme().colors();
        let trigger = node.configuration["shape"] == "trigger";
        let color = if selected {
            colors.border_focused
        } else if trigger {
            cx.theme().status().success
        } else if diamond(node) {
            cx.theme().status().warning
        } else {
            colors.border
        };
        let background = colors.elevated_surface_background;
        let id = node.id.clone();
        let mut element = v_flex()
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .w(px(WIDTH * zoom))
            .h(px(height(node) * zoom))
            .items_center()
            .justify_center()
            .debug_selector(|| format!("node-{}", node.node_type))
            .id(SharedString::from(format!("node-{id}")))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.interact(window, cx, |canvas, _, cx| {
                        canvas.choose(id.clone(), cx)?;
                        canvas.drag =
                            Some(Drag::Node(id.clone(), event.position, Point::default()));
                        Ok(())
                    })
                }),
            );
        if diamond(node) {
            element = element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (mut path, paint) in [
                            (PathBuilder::fill(), background),
                            (PathBuilder::stroke(px(2.5)), color),
                        ] {
                            path.move_to(point(bounds.left(), bounds.center().y));
                            path.line_to(point(bounds.center().x, bounds.top()));
                            path.line_to(point(bounds.right(), bounds.center().y));
                            path.line_to(point(bounds.center().x, bounds.bottom()));
                            path.close();
                            if let Ok(path) = path.build() {
                                window.paint_path(path, paint)
                            }
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        } else {
            element = element
                .bg(background)
                .border_2()
                .border_color(color)
                .rounded(px(if trigger { height(node) } else { 18. } * zoom));
        }
        let badge = node.configuration["icon"].as_str().unwrap_or(if trigger {
            "▶"
        } else if diamond(node) {
            "◇"
        } else {
            "◆"
        });
        element = element
            .child(
                div()
                    .text_color(if selected {
                        colors.text_accent
                    } else {
                        colors.text_muted
                    })
                    .child(badge.to_owned()),
            )
            .child(
                div()
                    .max_w(px(if diamond(node) { 110. } else { 148. } * zoom))
                    .truncate()
                    .child(node.label.clone()),
            )
            .child(
                Typography::new(if !resolved {
                    "Unresolved"
                } else if node.worker.is_some() {
                    "Assigned"
                } else {
                    "Local"
                })
                .size(LabelSize::XSmall)
                .color(if resolved { Color::Muted } else { Color::Error }),
            );
        for (index, port) in node.ports.iter().enumerate() {
            let endpoint = Endpoint {
                node: node.id.clone(),
                port: port.name.clone(),
            };
            let target = endpoint.clone();
            let offset = handle(node, port) * zoom;
            let active = self.source.as_ref() == Some(&endpoint)
                || (selected && self.port % node.ports.len() == index);
            let flow = port.kind == PortType::Flow;
            let output = port.direction == PortDirection::Output;
            let label = match port.name.as_str() {
                "true" => "Yes",
                "false" => "No",
                _ => "",
            };
            let fill = if active {
                colors.text_accent
            } else if !flow {
                cx.theme().status().warning
            } else {
                colors.text_muted
            };
            element = element.child(
                div()
                    .absolute()
                    .debug_selector(|| format!("{}-{}", node.node_type, port.name))
                    .id(SharedString::from(format!("port-{}-{index}", node.id)))
                    .left(offset.x - px(12.))
                    .top(offset.y - px(12.))
                    .size(px(24.))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|style| style.bg(colors.element_hover).rounded_full())
                    .child(
                        div()
                            .size(px(if active { 16. } else { 13. }))
                            .rounded(px(if flow { 9. } else { 2. }))
                            .border_2()
                            .border_color(background)
                            .bg(fill),
                    )
                    .when(!label.is_empty(), |element| {
                        element.child(
                            div()
                                .absolute()
                                .left(px(21.))
                                .bg(colors.editor_background)
                                .child(Typography::new(label).size(LabelSize::XSmall)),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if output {
                                view.interact(window, cx, |canvas, _, cx| {
                                    canvas.source = None;
                                    canvas.handle_port(endpoint.clone(), cx)?;
                                    canvas.drag =
                                        Some(Drag::Wire(event.position, Point::default()));
                                    Ok(())
                                });
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            if !output {
                                cx.stop_propagation();
                                view.interact(window, cx, |canvas, _, cx| {
                                    canvas.drag = None;
                                    canvas.handle_port(target.clone(), cx)
                                });
                            }
                        }),
                    ),
            );
        }
        element.into_any_element()
    }

    fn board(
        &self,
        state: &BuilderState,
        graph: &GraphV2,
        origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
        cx: &Context<WorkflowView>,
    ) -> AnyElement {
        let mut preview;
        let graph = if let Some(Drag::Node(id, _, delta)) = &self.drag {
            preview = graph.clone();
            if let Some(node) = preview.nodes.iter_mut().find(|node| node.id == *id) {
                node.x += f32::from(delta.x) / self.viewport.zoom;
                node.y += f32::from(delta.y) / self.viewport.zoom;
            }
            &preview
        } else {
            graph
        };
        let mut points = std::collections::HashMap::new();
        for node in &graph.nodes {
            for port in &node.ports {
                points.insert(
                    Endpoint {
                        node: node.id.clone(),
                        port: port.name.clone(),
                    },
                    self.viewport.screen(position(node) + handle(node, port)),
                );
            }
        }
        let mut wires = Vec::new();
        let mut labels = Vec::new();
        let mut wire_bar = None;
        let colors = cx.theme().colors();
        for edge in &graph.edges {
            let (Some(&start), Some(&end)) = (points.get(&edge.from), points.get(&edge.to)) else {
                continue;
            };
            let chosen = self.wire.as_ref() == Some(&edge.id);
            let color = if chosen {
                colors.text_accent
            } else if edge.kind == EdgeKind::Data {
                cx.theme().status().warning
            } else {
                colors.text_muted
            };
            wires.push((
                start,
                end,
                color,
                matches!(edge.kind, EdgeKind::Bidi { .. }),
            ));
            let middle = (start + end) * 0.5;
            if chosen {
                use ActionKind::*;
                let mut bar = h_flex()
                    .debug_selector(|| "wire-controls".into())
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                for (label, action) in [
                    ("Flow", Flow),
                    ("Data", Data),
                    ("Async", Async),
                    ("Bidi", Bidi),
                    ("Reverse", Reverse),
                    ("Delete wire", Delete),
                ] {
                    bar = bar.child(control(label, label, action, cx));
                }
                wire_bar = Some(
                    gpui::anchored()
                        .position_mode(gpui::AnchoredPositionMode::Local)
                        .position(middle + point(px(-150.), px(18.)))
                        .snap_to_window()
                        .child(bar),
                );
            }
            let id = edge.id.clone();
            labels.push(
                div()
                    .debug_selector(|| "wire-chip".into())
                    .absolute()
                    .left(middle.x - px(20.))
                    .top(middle.y - px(13.))
                    .w(px(40.))
                    .h(px(26.))
                    .rounded_md()
                    .bg(colors.editor_background)
                    .text_color(color)
                    .border_1()
                    .border_color(if chosen { color } else { colors.border })
                    .id(SharedString::from(format!("wire-{id}")))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(wire_label(edge))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.interact(window, cx, |canvas, _, _| {
                                canvas.reset();
                                canvas.wire = Some(id.clone());
                                Ok(())
                            });
                        }),
                    ),
            );
        }
        if let Some(Drag::Wire(_, delta)) = &self.drag
            && let Some(&start) = self
                .source
                .as_ref()
                .and_then(|endpoint| points.get(endpoint))
        {
            wires.push((start, start + *delta, colors.text_accent, false));
        }
        div()
            .id("builder-board")
            .relative()
            .overflow_hidden()
            .size_full()
            .flex_1()
            .min_w_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (start, end, color, bidi) in wires {
                            paint_wire(
                                bounds.origin + start,
                                bounds.origin + end,
                                color,
                                bidi,
                                window,
                            );
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .children(labels)
            .children(graph.nodes.iter().map(|node| {
                self.node(
                    node,
                    state.selected.as_ref() == Some(&node.id),
                    state.resolved(node),
                    cx,
                )
            }))
            .children(wire_bar)
            .when(graph.nodes.is_empty(), |board| {
                board.child(div().p_6().child("Press A to open the Node Palette"))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                    view.interact(window, cx, |canvas, _, cx| {
                        canvas.reset();
                        canvas.change(cx, |panel, _| {
                            panel.builder.selected = None;
                            panel.builder.proposal = None;
                            Ok(())
                        })?;
                        canvas.drag = Some(Drag::Pan(event.position, canvas.viewport.offset));
                        Ok(())
                    });
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && let Some(canvas) = view.builder.as_mut()
                    && let Some(drag) = canvas.drag.as_mut()
                {
                    match drag {
                        Drag::Node(_, origin, delta) | Drag::Wire(origin, delta) => {
                            *delta = event.position - *origin
                        }
                        Drag::Add(_) => {}
                        Drag::Pan(origin, offset) => {
                            canvas.viewport.offset = *offset + event.position - *origin
                        }
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseUpEvent, window, cx| {
                    view.interact(window, cx, |canvas, _, cx| {
                        let drag = canvas.drag.take();
                        if let Some(Drag::Add(index)) = drag {
                            return canvas.add(index, Some(event.position - origin.get()), cx);
                        }
                        if let Some(Drag::Node(id, origin, _)) = drag {
                            let delta = (event.position - origin) / canvas.viewport.zoom;
                            canvas.change(cx, |panel, _| {
                                let node = panel.builder.selected()?;
                                ensure!(node.id == id, "Select the node again");
                                panel
                                    .builder
                                    .edit(GraphEdit::Move(id, position(node) + delta))
                            })?;
                        }
                        Ok(())
                    });
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if let Some(canvas) = view.builder.as_mut()
                        && canvas.drag.take().is_some()
                    {
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

impl WorkflowView {
    pub(crate) fn render_builder(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        use ActionKind::*;
        let Some(canvas) = self.builder.as_ref() else {
            return div().into_any_element();
        };
        let Some(panel) = canvas.panel.upgrade() else {
            return div().child("Open AI Workflows").into_any_element();
        };
        let panel = panel.read(cx);
        let state = &panel.builder;
        let Ok(graph) = state.graph() else {
            return div()
                .p_4()
                .child("Choose a workflow in AI Workflows")
                .into_any_element();
        };
        let colors = cx.theme().colors();
        let mut root = v_flex()
            .key_context("WorkflowBuilder")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(colors.editor_background)
            .border_1()
            .border_color(if self.focus_handle.is_focused(window) {
                colors.border_focused
            } else {
                colors.border
            })
            .on_action(cx.listener(|view, _: &RunWorkflow, window, cx| {
                view.interact(window, cx, |canvas, window, cx| {
                    canvas.action(Run, window, cx)
                });
            }))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if let Some(settings) = view
                    .builder
                    .as_ref()
                    .and_then(|canvas| canvas.settings.as_ref())
                {
                    let key = event.keystroke.key.as_str();
                    let modifiers = event.keystroke.modifiers;
                    let control = modifiers == gpui::Modifiers::control();
                    if key == "tab"
                        && (modifiers == gpui::Modifiers::none()
                            || modifiers == gpui::Modifiers::shift())
                    {
                        let mut fields = vec![&settings.worker];
                        if settings.node.configuration["type"] == "harness_step"
                            || settings.node.node_type == "context_file"
                        {
                            fields.push(&settings.prompt);
                        }
                        fields.extend([&settings.endpoint, &settings.credential]);
                        let index = fields
                            .iter()
                            .position(|field| field.focus_handle(cx).is_focused(window));
                        let step = if event.keystroke.modifiers.shift {
                            fields.len() - 1
                        } else {
                            1
                        };
                        if let Some(field) =
                            fields.get(index.map_or(0, |index| (index + step) % fields.len()))
                        {
                            window.focus(&field.focus_handle(cx), cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    if control
                        && key == "h"
                        && settings.node.configuration["type"] == "harness_step"
                    {
                        cx.stop_propagation();
                        if let Some(canvas) = view.builder.as_mut() {
                            canvas.error = canvas
                                .action(Claude, window, cx)
                                .err()
                                .map(|error| error.to_string());
                        }
                        cx.notify();
                        return;
                    }
                    if control && key == "enter" {
                        cx.stop_propagation();
                        view.interact(window, cx, |canvas, window, cx| {
                            canvas.action(Apply, window, cx)
                        });
                        return;
                    }
                }
                if (view.focus_handle.is_focused(window) || event.keystroke.key == "escape")
                    && view
                        .builder
                        .as_ref()
                        .is_some_and(|canvas| canvas.handles_key(event, cx))
                {
                    cx.stop_propagation();
                    view.interact(window, cx, |canvas, window, cx| {
                        canvas.key(event, window, cx)
                    });
                }
            }));
        if state.refresh_failed {
            #[cfg(unix)]
            if state.run.active.is_some() {
                root = root.child(control("stop", "Stop", Stop, cx));
            }
            return root
                .child("Refresh AI Workflows to verify this workspace")
                .into_any_element();
        }
        let mut toolbar = h_flex()
            .flex_wrap()
            .gap_1()
            .p_1()
            .bg(colors.toolbar_background)
            .child(Typography::new(format!(
                "{} · v{}{}",
                graph.name,
                graph.revision,
                if state.document != state.saved {
                    " *"
                } else {
                    ""
                }
            )));
        if state.enabled && !state.refresh_failed {
            for (id, title, action) in [
                ("add", "+ Node", Palette),
                ("settings", "Worker settings", Settings),
                ("save", "Save", Save),
                ("undo", "Undo", Undo),
                ("delete", "Delete", Delete),
                ("minus", "−", Zoom(-0.1)),
                ("plus", "+", Zoom(0.1)),
                ("run", "Run", Run),
            ] {
                toolbar = toolbar.child(control(id, title, action, cx));
            }
        }
        #[cfg(unix)]
        {
            if state.run.active.is_some() {
                toolbar = toolbar.child(control("stop", "Stop", Stop, cx));
            }
            for (index, id) in state.run.diffs.iter().enumerate() {
                toolbar = toolbar.child(control(
                    format!("diff-{id}"),
                    format!("Review diff {}", index + 1),
                    Patch(*id),
                    cx,
                ));
            }
        }
        root = root.child(toolbar);
        if !state.enabled {
            root = root.child(div().p_2().child("Builder disabled · read only"));
        }
        if let Some(error) = &canvas.error {
            root = root.child(Typography::new(error.clone()).color(Color::Error));
        } else if let Some((message, true)) = &panel.status_message {
            root = root.child(Typography::new(message.clone()).color(Color::Error));
        }
        #[cfg(unix)]
        if !state.run.message.is_empty() {
            root = root.child(Typography::new(state.run.message.clone()).size(LabelSize::Small));
        }
        if !state.enabled {
            return root
                .child(
                    div().p_3().children(
                        graph
                            .nodes
                            .iter()
                            .map(|node| div().child(node.label.clone())),
                    ),
                )
                .into_any_element();
        }
        // The palette closes on drop. Measure from the origin the board will have after it closes.
        let origin = std::rc::Rc::new(std::cell::Cell::new(Point::default()));
        let layout_origin = origin.clone();
        let mut main = h_flex().relative().flex_1().min_h_0().w_full().child(
            gpui::canvas(
                move |bounds, _, _| layout_origin.set(bounds.origin),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
        if let Some(index) = canvas.palette {
            let mut palette = v_flex()
                .id("node-palette")
                .h_full()
                .overflow_y_scroll()
                .w(px(208.))
                .p_2()
                .gap_1()
                .bg(colors.panel_background)
                .child("Node Palette");
            for (position, (label, _)) in state.choices().into_iter().enumerate() {
                palette = palette.child(
                    div()
                        .w_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, _, _| {
                                if let Some(canvas) = view.builder.as_mut() {
                                    canvas.drag = Some(Drag::Add(position));
                                }
                            }),
                        )
                        .child(control(
                            format!("choice-{position}"),
                            format!("{} {label}", if index == position { "›" } else { "+" }),
                            Add(position),
                            cx,
                        )),
                );
            }
            main = main.child(palette);
        }
        main = main.child(canvas.board(state, graph, origin, cx));
        if let Some(settings) = &canvas.settings {
            let mut drawer = v_flex()
                .id("worker-settings")
                .h_full()
                .overflow_y_scroll()
                .w(px(290.))
                .p_3()
                .gap_2()
                .bg(colors.panel_background)
                .child(format!("{} · Worker settings", settings.node.label))
                .child("Worker UUID · blank uses this Mac")
                .child(div().h(px(30.)).child(settings.worker.clone()));
            if settings.node.configuration["type"] == "harness_step" {
                drawer = drawer
                    .child("Prompt · no secrets")
                    .child(div().h(px(36.)).child(settings.prompt.clone()))
                    .child(format!(
                        "Harness · {}",
                        settings.node.configuration["harness"]
                    ))
                    .child(control("claude", "Use Claude Code · Ctrl-H", Claude, cx));
            } else if settings.node.node_type == "context_file" {
                drawer = drawer
                    .child("Project file")
                    .child(div().h(px(30.)).child(settings.prompt.clone()));
            }
            main = main.child(
                drawer
                    .child("Registered provider · this profile only")
                    .child("Endpoint UUID")
                    .child(div().h(px(30.)).child(settings.endpoint.clone()))
                    .child("Credential UUID · never paste keys")
                    .child(div().h(px(30.)).child(settings.credential.clone()))
                    .child(control("apply", "Apply settings · Ctrl-Enter", Apply, cx))
                    .child(control("cancel", "Cancel", Cancel, cx)),
            );
        }
        let mut footer = format!(
            "{:.0}% · A Add · Tab Select · Arrows Move · P Port · C Connect · E Wire · W Worker · Esc Cancel",
            canvas.viewport.zoom * 100.
        );
        if let Ok(node) = state.selected()
            && let Some(port) = node.ports.get(canvas.port % node.ports.len().max(1))
        {
            footer = format!(
                "{} · {} {:?} {:?}  |  {footer}",
                node.label, port.name, port.direction, port.kind
            );
        }
        if let Some(source) = &canvas.source {
            footer = format!("Connecting {} → choose input · {footer}", source.port);
        }
        root.child(main)
            .child(
                div()
                    .p_1()
                    .bg(colors.toolbar_background)
                    .child(Typography::new(footer).size(LabelSize::XSmall)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod builder_canvas {
    use super::*;

    fn fixture(root: &std::path::Path) -> Result<BuilderState> {
        let mut state = BuilderState {
            enabled: true,
            library: Some(TemplateStore::bind(root, root, Profile::Personal)?),
            package: Some(WorkflowContribution {
                api_version: 1,
                version: "1.0.0".into(),
                digest: "0".repeat(64),
                entry: "workflow.json".into(),
                capabilities: vec!["editor".into(), "run".into()],
                configuration: serde_json::from_str(include_str!(
                    "../../../../../extensions/workflow-builder/workflow.json"
                ))?,
            }),
            ..Default::default()
        };
        state.start("Test", &["agent".into(), "bun".into()])?;
        Ok(state)
    }

    #[test]
    fn failed_rewire_keeps_original() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        let original = state.document.clone();
        let mut edge = state.graph()?.edges.first().context("wire")?.clone();
        edge.from.port = "output".into();
        assert!(state.edit(GraphEdit::Connect(edge)).is_err());
        assert_eq!(state.document, original);
        Ok(())
    }

    #[test]
    fn wire_conversion_uses_the_only_matching_pair_or_preserves_the_edge() -> Result<()> {
        for ambiguous in [false, true] {
            let root = tempfile::tempdir()?;
            let mut state = fixture(root.path())?;
            let library = state.library.as_mut().context("library")?;
            let mut template = Template {
                name: "Receiver".into(),
                ..Default::default()
            };
            for name in if ambiguous {
                vec!["body", "title"]
            } else {
                vec!["body"]
            } {
                template.ports.push(workflow_core::Port {
                    name: name.into(),
                    direction: PortDirection::Input,
                    kind: PortType::Text,
                    required: false,
                });
            }
            let id = library.save(None, template)?;
            let receiver = library.instantiate(id, 1)?;
            let graph = state.document.as_mut().context("graph")?;
            let wire = graph.edges.first_mut().context("wire")?;
            wire.to.node = receiver.id.clone();
            let original = wire.clone();
            *graph.nodes.last_mut().context("receiver")? = receiver;
            let converted = state.rewire(&original.id, ActionKind::Data);
            if ambiguous {
                assert!(converted.is_err());
                assert_eq!(state.graph()?.edges.first(), Some(&original));
                continue;
            }
            state.edit(GraphEdit::Connect(converted?))?;
            let data = state.graph()?.edges.first().context("data")?;
            assert_eq!(data.from.port, "output");
            assert_eq!(data.to.port, "body");
            assert_eq!(data.kind, EdgeKind::Data);
            state.edit(GraphEdit::Connect(
                state.rewire(&original.id, ActionKind::Flow)?,
            ))?;
            assert_eq!(state.graph()?.edges.first(), Some(&original));
        }
        Ok(())
    }

    #[test]
    fn undo_delete_restores_ports() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        let original = state.document.clone();
        state.edit(GraphEdit::DeleteNode(state.selected()?.id.clone()))?;
        assert!(state.graph()?.edges.is_empty());
        state.edit(GraphEdit::Undo)?;
        assert_eq!(state.document, original);
        Ok(())
    }

    #[test]
    fn keyboard_and_drag_create_equal_graphs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        let id = state.selected()?.id.clone();
        state.edit(state.nudge(16., -16.)?)?;
        let keyboard = state.document.clone();
        state.edit(GraphEdit::Undo)?;
        let viewport = Viewport {
            offset: point(px(48.), px(80.)),
            zoom: 0.5,
        };
        state.edit(GraphEdit::Move(
            id,
            viewport.screen_to_world(point(px(56.), px(72.))),
        ))?;
        assert_eq!(state.document, keyboard);
        Ok(())
    }

    #[test]
    fn reopening_preserves_positions() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.edit(state.nudge(37., 94.)?)?;
        crate::graph::save_builder(root.path(), None, state.graph()?)?;
        let Some(Document::V2(graph)) = load_workflows(root.path())?.pop() else {
            anyhow::bail!("Missing graph")
        };
        assert_eq!(
            graph.nodes.first().map(|node| (node.x, node.y)),
            Some((37., 94.))
        );
        let mut state = BuilderState {
            library: TemplateStore::open(root.path(), root.path())?,
            ..Default::default()
        };
        state.open(graph.clone(), true)?;
        assert!(state.edit(state.nudge(1., 1.)?).is_err());
        assert_eq!(state.graph()?, &graph);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn launch_uses_one_revision() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.saved = state.document.clone();
        let launch = state.launch()?;
        state.edit(GraphEdit::DeleteNode(state.selected()?.id.clone()))?;
        assert_eq!(launch.revision.nodes.len(), 2);
        assert_eq!(
            launch.revision.nodes.first().context("agent")?.node_type,
            "harness_step"
        );
        assert_eq!(
            state
                .saved
                .as_ref()
                .context("saved")?
                .nodes
                .first()
                .context("agent")?
                .node_type,
            "agent"
        );
        assert!(state.launch().is_err());
        Ok(())
    }
    #[gpui::test]
    fn native_builder_shortcuts(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let root = tempfile::tempdir().expect("root");
        let path = root.path().to_owned();
        let panel = cx.update(|cx| {
            cx.new(|cx| {
                WorkflowPanel::with_root(
                    WeakEntity::new_invalid(),
                    path.clone(),
                    Some(path.clone()),
                    path,
                    cx,
                )
            })
        });
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel.builder = fixture(root.path()).expect("fixture")
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| WorkflowView::new_builder(&panel, window, cx));
        view.update_in(cx, |view, window, cx| view.focus_handle.focus(window, cx));
        let keys = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _watch = cx.update(|_, cx| {
            cx.observe_keystrokes({
                let keys = keys.clone();
                move |event, _, _| keys.borrow_mut().push(event.keystroke.key.clone())
            })
        });
        cx.simulate_keystrokes("cmd-k cmd-shift-s ctrl-tab");
        assert_eq!(keys.borrow().as_slice(), ["k", "s", "tab"]);
        let toggled = std::rc::Rc::new(std::cell::Cell::new(false));
        cx.update(|_, cx| {
            cx.bind_keys([gpui::KeyBinding::new(
                "cmd-b",
                workspace::ToggleLeftDock,
                None,
            )]);
            let toggled = toggled.clone();
            cx.on_action(move |_: &workspace::ToggleLeftDock, _| toggled.set(true));
        });
        cx.simulate_keystrokes("cmd-b");
        assert!(toggled.get());
        let first = point(px(140.), px(200.));
        let end = point(px(172.), px(212.));
        cx.simulate_mouse_down(first, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(first, MouseButton::Left, Default::default());
        assert!(panel.read_with(cx, |panel, _| panel.builder.undo.is_empty()));
        cx.simulate_mouse_down(first, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        assert_eq!(
            panel.read_with(cx, |panel, _| panel.builder.selected().expect("agent").x),
            32.
        );
        cx.simulate_keystrokes("cmd-z right");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel.builder.selected().expect("agent").x),
            16.
        );
        cx.simulate_keystrokes("e");
        let chip = cx.debug_bounds("wire-chip").expect("wire");
        let toolbar = cx.debug_bounds("wire-controls").expect("controls");
        assert!((toolbar.center().y - chip.center().y).abs() < px(90.));
        cx.simulate_keystrokes("delete");
        assert!(panel.read_with(cx, |panel, _| {
            panel.builder.graph().expect("graph").edges.is_empty()
        }));
        let output = cx.debug_bounds("agent-out").expect("output").center();
        let input = cx.debug_bounds("bun-in").expect("input").center();
        cx.simulate_mouse_down(output, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(input, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(input, MouseButton::Left, Default::default());
        let drag = panel.read_with(cx, |panel, _| {
            panel
                .builder
                .graph()
                .expect("graph")
                .edges
                .first()
                .expect("dragged wire")
                .clone()
        });
        cx.simulate_keystrokes("cmd-z p c tab c");
        panel.read_with(cx, |panel, _| {
            let edge = panel
                .builder
                .graph()
                .expect("graph")
                .edges
                .first()
                .expect("keyboard wire");
            assert_eq!(edge.from, drag.from);
            assert_eq!(edge.to, drag.to);
        });
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .edges
                .len()),
            1
        );
        cx.simulate_keystrokes("delete cmd-z");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .nodes
                .len()),
            2
        );
        cx.simulate_keystrokes("shift-tab w tab");
        view.update_in(cx, |view, window, cx| {
            let settings = view
                .builder
                .as_ref()
                .expect("builder")
                .settings
                .as_ref()
                .expect("settings");
            assert!(settings.prompt.focus_handle(cx).is_focused(window));
        });
        cx.simulate_keystrokes("ctrl-h ctrl-enter");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .selected()
                .expect("agent")
                .configuration["harness"]
                .clone()),
            "claude-code"
        );
        cx.simulate_keystrokes("a enter");
        panel.read_with(cx, |panel, _| {
            let selected = panel.builder.selected().expect("file");
            assert!(
                selected.y >= 112. || selected.x >= 470.,
                "Added node must be clear of both existing nodes"
            );
        });
        cx.simulate_keystrokes("a");
        let choice = point(px(66.), px(85.));
        let target = point(px(610.), px(355.));
        cx.simulate_mouse_down(choice, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(target, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(target, MouseButton::Left, Default::default());
        let center = cx
            .debug_bounds("node-context_file")
            .expect("dropped node")
            .center();
        assert_eq!(center, target);
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .nodes
                .len()),
            4
        );
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .nodes
                .len()),
            3
        );
        cx.simulate_keystrokes("w");
        assert!(view.read_with(cx, |view, _| {
            view.builder.as_ref().expect("builder").settings.is_some()
        }));
        cx.simulate_keystrokes("escape");
        assert!(view.read_with(cx, |view, _| {
            view.builder.as_ref().expect("builder").settings.is_none()
        }));
        panel.update(cx, |panel, cx| {
            panel.builder.refresh_failed = true;
            cx.notify();
        });
        cx.simulate_keystrokes("a");
        assert!(view.read_with(cx, |view, _| {
            view.builder.as_ref().expect("builder").palette.is_none()
        }));
        panel.update(cx, |panel, cx| {
            panel.builder.refresh_failed = false;
            panel.set_builder_enabled(false, cx);
        });
        cx.simulate_keystrokes("delete");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .nodes
                .len()),
            3
        );
    }
    #[cfg(unix)]
    #[gpui::test]
    async fn fake_agent_grant_yields_reviewable_diff(cx: &mut gpui::TestAppContext) {
        run_fake_agent(false, cx).await.expect("agent journey");
    }

    #[cfg(unix)]
    #[gpui::test]
    #[ignore = "requires Docker and the pinned Bun image"]
    async fn reopened_agent_to_bun_preserves_read_only_fallback(cx: &mut gpui::TestAppContext) {
        run_fake_agent(true, cx)
            .await
            .expect("agent and Bun journey");
    }

    #[cfg(unix)]
    async fn run_fake_agent(chain_bun: bool, cx: &mut gpui::TestAppContext) -> Result<()> {
        use gpui_tokio::Tokio;
        use std::{fs, os::unix::fs::PermissionsExt, process::Command};
        cx.executor().allow_parking();
        let files = ::fs::FakeFs::new(cx.executor());
        let store = cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            extension::init(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            gpui_tokio::init(cx);
            extension_host::init(
                extension::ExtensionHostProxy::global(cx),
                files.clone(),
                ::client::Client::new(http_client::FakeHttpClient::with_200_response()),
                node_runtime::NodeRuntime::unavailable(),
                cx,
            );
            ExtensionStore::global(cx)
        });
        files.insert_tree("/builder",serde_json::json!({
            "extension.toml":include_str!("../../../../../extensions/workflow-builder/extension.toml"),
            "workflow.json":include_str!("../../../../../extensions/workflow-builder/workflow.json")
        })).await;
        let root = tempfile::tempdir()?;
        let project = root.path().join("project");
        fs::create_dir(&project)?;
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.email=local@example.invalid",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "initial",
                "--allow-empty",
            ],
        ] {
            ensure!(
                Command::new("git")
                    .current_dir(&project)
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args(args)
                    .status()?
                    .success(),
                "Prepare fixture"
            );
        }
        let script = root.path().join("fake-cli");
        fs::write(
            &script,
            r#"#!/bin/sh
echo candidate > change.txt
echo '{"type":"result","subtype":"success","result":"finished","session_id":"fake"}'
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let library = TemplateStore::bind(root.path(), &project, Profile::Personal)?;
        let provider = ProviderRef {
            profile: library.profile,
            harness: agent_harness::HarnessId::ClaudeCode,
            credential: Uuid::new_v4(),
            endpoint: Uuid::new_v4(),
        };
        let open_panel = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| {
                cx.new(|cx| {
                    WorkflowPanel::with_root(
                        WeakEntity::new_invalid(),
                        project.clone(),
                        Some(project.clone()),
                        root.path().to_owned(),
                        cx,
                    )
                })
            })
        };
        let panel = open_panel(cx);
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, _| panel.builder.enabled));
        store
            .update(cx, |store, cx| {
                store.install_workflow("/builder".into(), cx)
            })
            .await?;
        cx.run_until_parked();
        panel.update(cx, |panel, cx| -> Result<()> {
            ensure!(panel.builder.enabled, "Install not observed");
            let mut presets = vec!["agent".to_owned()];
            if chain_bun {
                presets.push("bun".into());
            }
            panel.builder.start("Installed workflow", &presets)?;
            panel
                .builder
                .document
                .as_mut()
                .context("draft")?
                .nodes
                .first_mut()
                .context("actor")?
                .configuration["harness"] = "claude-code".into();
            panel.save_draft(cx)
        })?;
        cx.run_until_parked();
        let saved = panel
            .read_with(cx, |panel, _| panel.builder.saved.clone())
            .context("save failed")?;
        drop(panel);
        let panel = open_panel(cx);
        cx.run_until_parked();
        let open = |panel: &mut WorkflowPanel| -> Result<()> {
            let Some(Document::V2(graph)) = panel.workflows.first() else {
                anyhow::bail!("Missing workflow")
            };
            ensure!(graph == &saved, "Saved graph changed");
            panel.builder.open(graph.clone(), true)
        };
        panel.update(cx, |panel, _| -> Result<()> {
            open(panel)?;
            panel.builder.provider = Some(provider);
            let launch = panel.builder.launch()?;
            assert!(
                ApprovedRun::new(
                    launch,
                    project.clone(),
                    Some(ProviderRef {
                        profile: Uuid::new_v4(),
                        ..provider
                    })
                )
                .is_err()
            );
            Ok(())
        })?;
        let path = root.path().join("daemon");
        let client = client::Coordinator::new(&path, provider.profile)?;
        let server = cx.update(|cx| {
            Tokio::handle(cx).spawn(async move {
                workflow_runtime::coordinator::serve_with_test_provider(&path, provider, script)
                    .await
            })
        });
        let window = cx.add_empty_window();
        let (launch, scope, task) = window.update(|window, cx| {
            panel.update(cx, |panel, cx| -> Result<_> {
                let connection = client.clone();
                panel.launch_builder_with(move |_| async move { Ok(connection) }, window, cx)?;
                let controls = &mut panel.builder.run;
                let (run, _) = controls.active.as_ref().context("No access request")?;
                Ok((
                    run.launch.clone(),
                    run.scope,
                    controls.task.take().context("No run task")?,
                ))
            })
        })?;
        window.run_until_parked();
        let (_, detail) = window.pending_prompt().context("No grant prompt")?;
        assert!(detail.contains(&provider.endpoint.to_string()));
        window.simulate_prompt_answer("Grant and run");
        task.await;
        let launch_key = launch.key;
        let diff = panel.read_with(window, |panel, _| -> Result<_> {
            let controls = &panel.builder.run;
            ensure!(
                controls.active.is_none() && controls.message.contains("Succeeded"),
                "Run failed: {}",
                controls.message
            );
            controls.diffs.first().copied().context("No diff artifact")
        })?;
        window
            .update(|_, cx| {
                Tokio::spawn_result(cx, async move {
                    let run = client.submit(launch).await?;
                    let artifacts = client.artifacts(scope)?;
                    let artifact = artifacts.lookup(diff).await?;
                    let patch = String::from_utf8(artifacts.read(&artifact, 65536).await?)?;
                    assert!(patch.contains("+candidate"));
                    let events = client.events(run, 0).await?;
                    assert_eq!(
                        events
                            .iter()
                            .filter(|event| matches!(
                                event,
                                workflow_core::RunEvent::Succeeded { .. }
                            ))
                            .count(),
                        if chain_bun { 2 } else { 1 }
                    );
                    if chain_bun {
                        let Some(workflow_core::RunEvent::Succeeded { outputs, .. }) =
                            events.last()
                        else {
                            anyhow::bail!("Missing Bun output")
                        };
                        let output = artifacts
                            .lookup(outputs.first().context("normalized")?.id)
                            .await?;
                        assert_eq!(artifacts.read(&output, 4096).await?, b"finished");
                    }
                    Ok(())
                })
            })
            .await?;
        assert!(!project.join("change.txt").exists());
        server.abort();
        store
            .update(cx, |store, cx| store.set_workflow_enabled(false, cx))
            .await?;
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, _| panel.builder.enabled));
        assert!(
            store
                .update(cx, |store, cx| store.pin_workflow(launch_key, cx))
                .await
                .is_err()
        );
        drop(panel);
        let fallback = open_panel(cx);
        cx.run_until_parked();
        fallback.update(cx, |panel, _| -> Result<()> {
            open(panel)?;
            assert!(!panel.builder.enabled && panel.builder.package.is_none());
            assert!(panel.builder.launch().is_err());
            assert!(panel.builder.edit(panel.builder.nudge(16., 0.)?).is_err());
            Ok(())
        })
    }
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires Docker and the pinned Bun image"]
    async fn builder_canvas_file_to_bun() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        let file = file_node("AGENTS.md")?;
        let graph = state.document.as_mut().context("draft")?;
        graph.edges.first_mut().context("wire")?.from.node = file.id.clone();
        *graph.nodes.first_mut().context("source")? = file;
        crate::graph::save_builder(root.path(), None, graph)?;
        let Some(Document::V2(reopened)) = load_workflows(root.path())?.pop() else {
            anyhow::bail!("Missing workflow")
        };
        state.document = None;
        state.open(reopened, true)?;
        let launch = state.launch()?;
        std::fs::write(root.path().join("AGENTS.md"), "  hello   \n  world  ")?;
        let path = root.path().join("runtime");
        let client = crate::client::Coordinator::new(&path, launch.revision.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let approved = crate::client::ApprovedRun::new(launch, root.path().to_owned(), None)?;
        let report = approved
            .execute(client.clone(), agent_harness::CancellationToken::new())
            .await?;
        assert_eq!(report.status, workflow_core::RunStatus::Succeeded);
        let events = client.events(report.run, 0).await?;
        let Some(workflow_core::RunEvent::Succeeded { outputs, .. }) = events.last() else {
            anyhow::bail!("missing output")
        };
        let artifacts = client.artifacts(approved.scope)?;
        let output = artifacts
            .lookup(outputs.first().context("normalized")?.id)
            .await?;
        assert_eq!(artifacts.read(&output, 4096).await?, b"hello world");
        server.abort();
        Ok(())
    }
}
