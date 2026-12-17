use super::*;
#[cfg(unix)]
#[path = "../threads.rs"]
mod threads;
use crate::{
    canvas_view::{Activity, Status},
    minimap::{MapDrag, Minimap},
};
use gpui::{Bounds, Point, point, size};
#[cfg(unix)]
use workflow_runtime::store::{Decision, Repair};

use crate::minimap::Viewport;
use std::collections::HashSet;
use workflow_core::{Binding, Catalog, PortDirection, PortType, RunEvent};

pub enum GraphEdit {
    Move(String, Point<Pixels>),
    Connect(Edge),
    DeleteNode(String),
    DeleteWire(String),
    Undo,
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
        type_version: 1.0,
        parameters: serde_json::json!({}),
        on_error: Default::default(),
        retry_on_fail: false,
        always_output_data: false,
        credential: None,
        configuration: serde_json::json!({"type":"context_file","path":path}),
        x: 0.,
        y: 0.,
        ports: workflow_core::migrated_ports("context_file"),
        bindings: Default::default(),
        worker: None,
        policy: ExecutionPolicy::Automatic,
        source: None,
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
    pub(super) fn launch(&self, runtime_root: &std::path::Path) -> Result<crate::client::Launch> {
        self.editable()?;
        let mut revision = self.graph()?.clone();
        ensure!(
            Some(&revision) == self.saved.as_ref(),
            "Save this revision before running"
        );
        ensure!(!revision.nodes.is_empty(), "Add a node first");
        let package = self.package.as_ref().context("Enable Builder")?;
        ensure!(
            package
                .capabilities
                .iter()
                .any(|capability| capability == "run"),
            "Builder has no run capability"
        );
        // n8n nodes are not in the palette catalog; the profile catalog below resolves them.
        if revision
            .nodes
            .iter()
            .any(|node| !node.node_type.contains('.'))
        {
            workflow_core::validate(&revision, &self.catalog()?)?;
        }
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
        workflow_core::validate(
            &revision,
            &workflow_runtime::worker::profile_catalog(runtime_root, revision.profile)?.0,
        )?;
        Ok(crate::client::Launch {
            key: Uuid::new_v4(),
            owner: revision.coordinator.clone(),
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
    threads: threads::Threads,
    task: Option<gpui::Task<()>>,
    active: Option<(ApprovedRun, CancellationToken)>,
    diffs: Vec<Uuid>,
    monitor: Option<Monitor>,
    message: String,
}
#[cfg(unix)]
struct Monitor {
    key: Uuid,
    document: GraphV2,
    sequence: usize,
    checkpoint_events: usize,
    // Keep a checkpoint before the latest batch so a reopened tab can catch up without replaying the run.
    previous: Activity,
    latest: client::RunDelta,
    finished: Option<Status>,
}

#[cfg(unix)]
impl Monitor {
    fn finish(&mut self, status: workflow_core::RunStatus) {
        self.finished = Some(if status == workflow_core::RunStatus::Succeeded {
            Status::Skipped
        } else {
            Status::Canceled
        });
    }

    fn advance(&mut self, delta: client::RunDelta) {
        self.checkpoint_events += self.latest.events.len();
        self.previous.apply_event_batch(&self.latest.events);
        if let Some((id, node)) = self.latest.dispatch.take() {
            self.previous.dispatch(id, node);
        }
        self.sequence += 1;
        self.latest = delta;
    }
}

#[cfg(unix)]
impl Drop for RunControls {
    fn drop(&mut self) {
        if let Some((run, token)) = &self.active
            && (!run.remote() || run.preview.is_none())
        {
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
    pub(super) fn launch_builder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.launch_builder_with(ApprovedRun::connect_and_submit, window, cx)
    }

    fn launch_builder_with<F>(
        &mut self,
        submit: impl FnOnce(ApprovedRun) -> F + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<(client::Coordinator, Uuid)>> + Send + 'static,
    {
        self.launch_scoped(submit, None, window, cx)
    }

    fn launch_scoped<F>(
        &mut self,
        submit: impl FnOnce(ApprovedRun) -> F + 'static,
        repair: Option<Repair>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<(client::Coordinator, Uuid)>> + Send + 'static,
    {
        let root = self.project_root.clone().context("Open a local project")?;
        let provider = self.builder.provider;
        let retrying = self.builder.run.active.is_some();
        let mut approved = if let Some((previous, cancel)) = &self.builder.run.active {
            ensure!(
                self.builder.run.task.is_none() && !cancel.is_cancelled(),
                "Stop the active run before launching another"
            );
            previous.clone()
        } else {
            ApprovedRun::new(
                self.builder.launch(&self.runtime_root)?,
                root.clone(),
                provider,
            )?
        };
        let saved_revision = approved.launch.revision.revision;
        if let Some(repair) = repair {
            ensure!(!retrying, "Stop the active run");
            approved.fork(repair, self.builder.run.threads.revision)?;
        }
        let profile = approved.scope.profile;
        let remote = approved.remote();
        let key = approved.launch.key;
        let kind = self
            .builder
            .library
            .as_ref()
            .context("Profile missing")?
            .kind;
        let answer = if !remote && !retrying {
            let mut summary = format!(
                "Revision {} · {:?}\n{}\nProfile {} · Workspace {}\nLocal worker · 1 MiB per step · 5 minutes\n",
                approved.launch.revision.revision,
                kind,
                root.display(),
                profile,
                approved.scope.workspace
            );
            if let Some(repair) = approved.repair {
                summary.push_str(&format!("\nFork checkpoint {}. Rerun these nodes and reuse unaffected completed outputs:\n",repair.parent));
                let plan = workflow_core::validate(
                    &approved.launch.revision,
                    &workflow_runtime::worker::profile_catalog(
                        &self.runtime_root,
                        approved.launch.revision.profile,
                    )?
                    .0,
                )?;
                for id in workflow_core::scheduler::repair_scope(&plan, &[repair.node])? {
                    if let Some(node) = plan
                        .graph
                        .nodes
                        .iter()
                        .find(|node| node.id == id.to_string())
                    {
                        summary.push_str(&format!("• {} · {id}\n", node.label));
                    }
                }
            }
            for node in &approved.launch.revision.nodes {
                summary.push_str(&format!(
                    "\n{} · {} · {}\n{}",
                    node.label, node.node_type, node.id, node.configuration
                ));
                if !node.bindings.is_empty() {
                    summary.push_str(&format!(
                        "\nBindings {}",
                        serde_json::to_string(&node.bindings)?
                    ));
                }
            }
            if approved.launch.revision.nodes.iter().any(external) {
                summary.push_str("\nRegistered adapters can send upstream files and results to their endpoints. CLI and Python run as you without a sandbox. Confirm only trusted targets and inputs.");
                for edge in &approved.launch.revision.edges {
                    summary.push_str(&format!(
                        "\n{} · {} → {} · {}",
                        edge.from.node, edge.from.port, edge.to.node, edge.to.port
                    ));
                }
            }
            if let Some(reference) = provider {
                summary.push_str(&format!(
                    "\nProvider endpoint {} · credential reference {}",
                    reference.endpoint, reference.credential
                ));
            }
            summary.push_str("\nOnly grant trusted workflows. Agents can send committed project files and step outputs to the registered provider. Changes stay in a disposable checkout. Bun runs in Docker without network access.");
            Some(window.prompt(
                gpui::PromptLevel::Warning,
                "Grant access for this local run?",
                Some(&summary),
                &["Cancel", "Grant and run"],
                cx,
            ))
        } else {
            None
        };
        let window = window.window_handle();
        let started_ms = super::workflow_data::now_ms();
        let store = ExtensionStore::try_global(cx).context("Extension host unavailable")?;
        let token = CancellationToken::new();
        self.builder.run.active = Some((approved.clone(), token.clone()));
        self.builder.run.message = "Waiting for access".into();
        self.builder.run.task = Some(cx.spawn(async move |this, cx| {
            let mut pinned = retrying;
            let mut uncertain = retrying;
            let result: Result<Option<client::RunReport>> = async {
                if let Some(answer) = answer {
                    if answer.await? != 1 {
                        return Ok(None);
                    }
                } else if !retrying {
                    let launch = approved.launch.clone();
                    let preview = gpui_tokio::Tokio::spawn_result(cx, async move {
                        workflow_runtime::remote::preflight(&launch).await
                    }).await?;
                    if token.is_cancelled() {
                        return Ok(None);
                    }
                    let summary = approved.transfer_summary(&preview)?;
                    this.update(cx, |panel, cx| {
                        panel.builder.run.message = "Review file transfer".into();
                        cx.notify();
                    })?;
                    let answer = window.update(cx, |_, window, cx| {
                        window.prompt(
                            gpui::PromptLevel::Warning,
                            "Transfer this snapshot and run on the server?",
                            Some(&summary),
                            &["Cancel", "Transfer and run"],
                            cx,
                        )
                    })?;
                    if answer.await? != 1 {
                        return Ok(None);
                    }
                    approved.preview = Some(std::sync::Arc::new(preview));
                }
                if token.is_cancelled() {
                    return Ok(None);
                }
                this.update(cx, |panel, cx| {
                    let document = if retrying {
                        let monitor = panel.builder.run.monitor.as_ref()
                            .filter(|monitor| monitor.key == key)
                            .context("Missing original run document")?;
                        ensure!(
                            panel.builder.library.as_ref().is_some_and(|library| library.owns(&monitor.document)),
                            "Switch back to the original workspace"
                        );
                        monitor.document.clone()
                    } else {
                        panel.builder.editable()?;
                        let document = panel.builder.graph()?;
                        ensure!(
                            document.id == approved.launch.revision.id
                                && document.revision == saved_revision
                                && document.coordinator == approved.launch.owner
                                && panel.builder.document == panel.builder.saved,
                            "Review this changed revision again"
                        );
                        document.clone()
                    };
                    panel.builder.run.active = Some((approved.clone(), token.clone()));
                    panel.builder.run.message = if remote {
                        "Server run · waiting for enrolled workers…"
                    } else {
                        "Running locally…"
                    }.into();
                    panel.builder.run.diffs.clear();
                    let mut previous = Activity::default();
                    previous.start(&document);
                    panel.builder.run.monitor = Some(Monitor {
                        key,
                        document,
                        previous,
                        sequence: 0,
                        checkpoint_events: 0,
                        latest: Default::default(),
                        finished: None,
                    });
                    cx.notify();
                    Ok::<_, anyhow::Error>(())
                })??;
                if !retrying {
                    let package = store
                        .update(cx, |store, cx| store.pin_workflow(key, cx))
                        .await?;
                    pinned = true;
                    ensure!(
                        package.digest == approved.launch.package_digest,
                        "Builder changed. Review again"
                    );
                }
                if token.is_cancelled() {
                    return Ok(None);
                }
                let submission = gpui_tokio::Tokio::spawn_result(cx, submit(approved.clone())).await;
                if let Err(error) = &submission {
                    uncertain = retrying || !(error.is::<client::ConnectionFailed>() || matches!(
                        error.downcast_ref(),
                        Some(
                            client::CoordinatorError::Invalid
                                | client::CoordinatorError::Denied
                                | client::CoordinatorError::Conflict
                        )
                    ));
                }
                let (client, run) = submission?;
                // Once the coordinator commits, even a denied status read must preserve ownership.
                uncertain = true;
                this.update(cx, |panel, cx| panel.observe_run(client.clone(), run, &approved.launch, cx))?;
                let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
                let task = gpui_tokio::Tokio::spawn_result(cx, async move {
                    approved
                        .monitor(client, run, token, move |delta| {
                            if sender.send(delta).is_err() {
                                log::debug!("Workflow monitor closed");
                            }
                        })
                        .await
                });
                while let Some(delta) = receiver.recv().await {
                    if let Err(error) = this.update(cx, |panel, cx| {
                        if let Some(monitor) = panel
                            .builder
                            .run
                            .monitor
                            .as_mut()
                            .filter(|monitor| monitor.key == key)
                        {
                            monitor.advance(delta);
                            cx.notify();
                        }
                    }) {
                        log::debug!("Workflow monitor closed: {error}");
                    }
                }
                let report = task.await?;
                uncertain = false;
                Ok(Some(report))
            }
            .await;
            let release = if pinned && !uncertain {
                store
                    .update(cx, |store, cx| store.release_workflow(key, cx))
                    .await
            } else {
                Ok(())
            };
            if let Err(error) = this.update(cx, |panel, cx| {
                if let Ok(Some(report)) = &result
                    && panel
                        .builder
                        .run
                        .active
                        .as_ref()
                        .is_some_and(|(run, _)| run.launch.key == key)
                {
                    panel.record_run(report, started_ms, cx);
                }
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
                if let Some(monitor) = controls
                    .monitor
                    .as_mut()
                    .filter(|monitor| monitor.key == key)
                {
                    match &result {
                        Ok(Some(report)) => monitor.finish(report.status),
                        Err(_) => monitor.finished = Some(Status::Waiting),
                        Ok(None) => monitor.finished = Some(Status::Canceled),
                    }
                }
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
                        if uncertain && remote {
                            " · Outcome unknown. Run to reconnect or Stop to cancel on the original server."
                        } else if uncertain {
                            " · Outcome unknown. Run to reconnect or Stop to cancel."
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

    pub(super) fn stop_builder(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.stop_builder_with(client::connect_local, cx)
    }

    fn stop_builder_with<F>(
        &mut self,
        connect: impl FnOnce(Uuid) -> F + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Result<()>
    where
        F: std::future::Future<Output = Result<client::Coordinator>> + Send + 'static,
    {
        let controls = &mut self.builder.run;
        let (approved, cancel) = controls.active.clone().context("No active run")?;
        cancel.cancel();
        controls.message = "Stopping…".into();
        if controls.task.is_none() {
            let store = ExtensionStore::try_global(cx).context("Extension host unavailable")?;
            let key = approved.launch.key;
            let task = gpui_tokio::Tokio::spawn_result(cx, async move {
                let client = if approved.remote() {
                    approved.server_client()?
                } else {
                    connect(approved.scope.profile).await?
                };
                if approved.remote() {
                    let preview = approved
                        .preview
                        .as_ref()
                        .context("Missing transfer approval")?;
                    if client
                        .cancel_launch(&approved.launch, preview)
                        .await?
                        .is_none()
                    {
                        return Ok(None);
                    }
                }
                let mut replay = Vec::new();
                let report = approved
                    .execute(client, cancel, |delta| replay.push(delta))
                    .await?;
                Ok(Some((report, replay, approved.remote())))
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
                        Ok(Some((report, replay, remote))) => {
                            controls.active = None;
                            controls.diffs = report.diffs;
                            if let Some(monitor) = controls
                                .monitor
                                .as_mut()
                                .filter(|monitor| monitor.key == key)
                            {
                                if remote {
                                    monitor.previous.start(&monitor.document);
                                    monitor.checkpoint_events = 0;
                                    monitor.latest = Default::default();
                                    for delta in replay {
                                        monitor.advance(delta);
                                    }
                                } else {
                                    let received =
                                        monitor.checkpoint_events + monitor.latest.events.len();
                                    monitor.advance(client::RunDelta {
                                        events: replay
                                            .into_iter()
                                            .flat_map(|delta| delta.events)
                                            .skip(received)
                                            .collect(),
                                        dispatch: None,
                                    });
                                }
                                monitor.finish(report.status);
                            }
                            format!("{:?} · {}", report.status, report.run)
                        }
                        Ok(None) => {
                            controls.active = None;
                            if let Some(monitor) = &mut controls.monitor {
                                monitor.finish(workflow_core::RunStatus::Canceled);
                            }
                            "Launch canceled before submission".into()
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
    pub(crate) activity: Activity,
    activity_version: Option<(Uuid, usize, Option<Status>)>,
    board_bounds: Bounds<Pixels>,
    map_large: bool,
    map_closed: bool,
    map_focus: bool,
    clock: std::time::Instant,
    drag: Option<Drag>,
    source: Option<Endpoint>,
    wire: Option<String>,
    port: usize,
    palette: Option<usize>,
    settings: Option<Settings>,
    #[cfg(unix)]
    thread_input: Option<Entity<Editor>>,
    error: Option<String>,
    #[cfg(test)]
    cards_built: std::cell::Cell<usize>,
}
enum Drag {
    Map(MapDrag),
    Add(usize),
    Node(String, Point<Pixels>, Point<Pixels>),
    Pan(Point<Pixels>, Point<Pixels>),
    Wire(Point<Pixels>, Point<Pixels>),
}
fn external(node: &Node) -> bool {
    #[cfg(unix)]
    {
        workflow_runtime::worker::adapters::EXTERNAL.contains(&node.node_type.as_str())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

struct Settings {
    thread: Entity<Editor>,
    node: Node,
    worker: Entity<Editor>,
    server: Entity<Editor>,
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
        self.map_focus = false;
        self.source = None;
        self.wire = None;
        self.settings = None;
        #[cfg(unix)]
        {
            self.thread_input = None;
        }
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
        self.map_focus = false;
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
        let (node, endpoint, credential, server) = self.change(cx, |panel, _| {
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
            let node = panel.builder.selected()?;
            let (endpoint, credential) = if external(node) {
                let value = |key: &str| {
                    node.configuration[key]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                };
                (value("endpoint"), value("credential"))
            } else {
                (endpoint, credential)
            };
            let server = match panel.builder.graph()?.coordinator {
                CoordinatorRef::Local => String::new(),
                CoordinatorRef::Server { server, .. } => server.to_string(),
            };
            Ok((node.clone(), endpoint, credential, server))
        })?;
        let mut input = |text: String| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(text, window, cx);
                editor
            })
        };
        let fields = Settings {
            thread: input(
                node.configuration["thread"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
            ),
            server: input(server),
            worker: input(
                node.worker
                    .map(|worker| worker.to_string())
                    .unwrap_or_default(),
            ),
            prompt: input(
                node.configuration
                    .get("prompt")
                    .or_else(|| node.configuration.get("path"))
                    .or_else(|| node.configuration.get("task"))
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
        let server = uuid(&fields.server)?;
        let prompt = fields.prompt.read(cx).text(cx);
        let actor = node.configuration["type"] == "harness_step";
        if actor {
            node.configuration["prompt"] = prompt.into();
            crate::templates::Template::from_node(&node)?.validate()?;
        } else if node.node_type == "context-bucket" {
            crate::templates::bind_context(&mut node, prompt, fields.thread.read(cx).text(cx))?;
        } else if matches!(
            node.node_type.as_str(),
            "context_file" | "document" | "voiceover" | "music"
        ) {
            let file = file_node(&prompt)?;
            node.configuration["path"] = file.configuration["path"].clone();
            node.label = file.label;
        }
        let endpoint = uuid(&fields.endpoint)?;
        let credential = uuid(&fields.credential)?;
        let adapter = external(&node);
        ensure!(
            adapter || endpoint.is_some() == credential.is_some(),
            "Supply both registered IDs or leave both blank"
        );
        self.change(cx, |panel, _| {
            let state = &mut panel.builder;
            state.editable()?;
            ensure!(state.selected()?.id == node.id, "Select the same node");
            #[cfg(unix)]
            if adapter {
                use workflow_runtime::{artifacts::Scope, worker::adapters};
                let graph = state.graph()?;
                let scope = Scope {
                    profile: graph.profile,
                    workspace: graph.workspace.context("Missing workspace")?,
                };
                let reference = adapters::Reference {
                    kind: node.node_type.clone(),
                    scope,
                    endpoint: endpoint.context("Enter a registered adapter UUID")?,
                    credential,
                };
                node.configuration = serde_json::to_value(reference)?;
                adapters::validate(&node, scope)?;
            }
            state.checkpoint();
            state.select_coordinator(server)?;
            let active = state
                .document
                .as_mut()
                .and_then(|graph| graph.nodes.iter_mut().find(|active| active.id == node.id))
                .context("Select a node")?;
            node.x = active.x;
            node.y = active.y;
            *active = node;
            #[cfg(unix)]
            if !adapter {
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
    Policy,
    #[cfg(unix)]
    Threads,
    #[cfg(unix)]
    Thread(threads::Action),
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
    Fit,
    ToggleMap,
    ResizeMap,
    Cancel,
}

impl WorkflowView {
    #[cfg(unix)]
    fn sync_activity(&mut self, panel: &Entity<WorkflowPanel>, cx: &mut Context<Self>) {
        let state = &panel.read(cx).builder;
        let Some(canvas) = self.builder.as_mut() else {
            return;
        };
        let monitor = state.run.monitor.as_ref().filter(|monitor| {
            state.enabled
                && !state.refresh_failed
                && Some(&monitor.document) == state.document.as_ref()
        });
        let version = monitor.map(|monitor| (monitor.key, monitor.sequence, monitor.finished));
        if canvas.activity_version == version {
            return;
        }
        canvas.activity_version = version;
        let Some(monitor) = monitor else {
            canvas.activity = Activity::default();
            return;
        };
        canvas.activity = monitor.previous.clone();
        let dispatch = monitor.latest.dispatch.clone();
        let finished = monitor.finished;
        let events = monitor.latest.events.clone();
        self.apply_events(&events, cx);
        if let Some(canvas) = self.builder.as_mut() {
            if let Some((id, node)) = dispatch {
                canvas.activity.dispatch(id, node);
            }
            if let Some(status) = finished {
                canvas.activity.finish(status);
            }
        }
    }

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
                    #[cfg(unix)]
                    view.sync_activity(&panel, cx);
                    cx.notify();
                }),
                document,
                viewport: Viewport::default(),
                activity: Activity::default(),
                activity_version: None,
                board_bounds: Bounds::default(),
                map_large: false,
                map_closed: false,
                map_focus: false,
                clock: std::time::Instant::now(),
                drag: None,
                source: None,
                wire: None,
                settings: None,
                #[cfg(unix)]
                thread_input: None,
                port: 0,
                palette: None,
                error: None,
                #[cfg(test)]
                cards_built: Default::default(),
            });
        #[cfg(unix)]
        view.sync_activity(panel, cx);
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
            choices.extend(library.latest().map(|(id, version, draft)| {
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
            Zoom(delta) => self
                .viewport
                .zoom_at(self.board_bounds.size.center(), 1. + delta),
            Fit => {
                let panel = self.panel.upgrade().context("Panel closed")?;
                self.viewport = Viewport::fit(
                    self.board_bounds.size,
                    graph_bounds(panel.read(cx).builder.graph()?),
                );
            }
            ToggleMap => {
                self.map_closed = !self.map_closed;
                self.map_focus = !self.map_closed;
            }
            ResizeMap => {
                self.map_closed = false;
                self.map_large = !self.map_large;
                self.map_focus = true;
            }
            Palette => {
                self.reset();
                self.palette = Some(0);
            }
            Add(index) => self.add(index, None, cx)?,
            Settings => self.configure(window, cx)?,
            Policy => {
                let node = &mut self.settings.as_mut().context("Open settings")?.node;
                node.policy = match node.policy {
                    ExecutionPolicy::Automatic => ExecutionPolicy::Manual,
                    ExecutionPolicy::Manual => ExecutionPolicy::Approval,
                    ExecutionPolicy::Approval => ExecutionPolicy::Automatic,
                }
            }
            #[cfg(unix)]
            Threads => {
                if self.thread_input.is_some() {
                    self.thread_input = None;
                } else {
                    self.reset();
                    self.thread_input = Some(cx.new(|cx| Editor::single_line(window, cx)));
                }
            }
            #[cfg(unix)]
            Thread(action) => self.thread_action(action, window, cx)?,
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
            return matches!(key, "up" | "down" | "left" | "right" | "tab" | "+" | "m");
        }
        plain
            && matches!(
                key,
                "a" | "w"
                    | "home"
                    | "m"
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
            "home" => Fit,
            "m" if modifiers.shift => ResizeMap,
            "m" => ToggleMap,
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
                if self.map_focus {
                    let board = self.board_bounds.size;
                    self.viewport.offset -=
                        point(board.width * (dx / 80.), board.height * (dy / 80.));
                    return Ok(());
                }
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

fn node_bounds(node: &Node) -> Bounds<Pixels> {
    Bounds::new(position(node), size(px(WIDTH), px(height(node))))
}

fn graph_bounds(graph: &GraphV2) -> Option<Bounds<Pixels>> {
    graph
        .nodes
        .iter()
        .map(node_bounds)
        .reduce(|a, b| a.union(&b))
}

/// Output labels for n8n-imported nodes (ports `out`, `out1`, ...), by node type.
fn n8n_output_label(node: &Node, name: &str, outputs: usize) -> String {
    let index = match name.strip_prefix("out") {
        Some("") => 0,
        Some(digits) => digits.parse::<usize>().unwrap_or(usize::MAX),
        None => {
            return if outputs > 1 {
                name.to_string()
            } else {
                String::new()
            };
        }
    };
    let kind = node
        .node_type
        .strip_prefix("n8n-nodes-base.")
        .unwrap_or_default();
    let named = match (kind, index) {
        ("if", 0) => Some("true"),
        ("if", 1) => Some("false"),
        ("splitInBatches", 0) => Some("done"),
        ("splitInBatches", 1) => Some("loop"),
        ("filter", 0) => Some("kept"),
        ("filter", 1) => Some("discarded"),
        _ => None,
    };
    if let Some(named) = named {
        return named.to_string();
    }
    if kind == "switch" && index.checked_add(1) == Some(outputs) {
        let parameters = &node.parameters;
        let rules = parameters
            .pointer("/rules/values")
            .or_else(|| parameters.get("rules"))
            .and_then(|rules| rules.as_array())
            .map(Vec::len);
        let fallback = parameters
            .pointer("/options/fallbackOutput")
            .or_else(|| parameters.get("fallbackOutput"));
        let last_is_fallback = rules == outputs.checked_sub(1)
            && !matches!(fallback, Some(value) if value.as_str().is_some_and(|text| text == "none") || value.is_number() || value.as_str().is_some_and(|text| text.trim().parse::<usize>().is_ok()));
        if last_is_fallback {
            return "fallback".to_string();
        }
    }
    if kind == "switch" {
        index.to_string()
    } else if outputs > 1 {
        index.saturating_add(1).to_string()
    } else {
        String::new()
    }
}

impl Status {
    fn color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Waiting => status.warning,
            Self::Active => status.info,
            Self::Completed => status.success,
            Self::Failed => status.error,
            Self::Skipped | Self::Canceled => cx.theme().colors().text_muted,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Active => "▶ Active",
            Self::Completed => "✓ Completed",
            Self::Failed => "! Failed",
            Self::Skipped => "Skipped",
            Self::Canceled => "Canceled",
        }
    }
}

fn paint_wire(
    start: Point<Pixels>,
    end: Point<Pixels>,
    color: Hsla,
    dashed: bool,
    bidi: bool,
    packets: u8,
    phase: f32,
    window: &mut Window,
) {
    let span = ((end.x - start.x).abs() * 0.5).max(px(48.));
    let first = point(start.x + span, start.y);
    let last = point(end.x - span, end.y);
    let mut stroke = PathBuilder::stroke(px(2.5));
    if dashed {
        stroke = stroke.dash_array(&[px(5.), px(4.)]);
    }
    stroke.move_to(start);
    stroke.cubic_bezier_to(end, first, last);
    if let Ok(path) = stroke.build() {
        window.paint_path(path, color)
    }
    for index in 0..packets {
        let t = if index == 0 { phase } else { 1. - phase };
        let u = 1. - t;
        let center = start * (u * u * u)
            + first * (3. * u * u * t)
            + last * (3. * u * t * t)
            + end * (t * t * t);
        let packet = Bounds::centered_at(center, size(px(7.), px(7.)));
        window.paint_quad(gpui::quad(
            packet,
            px(4.),
            gpui::white(),
            px(1.),
            color,
            Default::default(),
        ));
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
        pinned: bool,
        blocked: bool,
        cx: &Context<WorkflowView>,
    ) -> AnyElement {
        #[cfg(test)]
        self.cards_built.set(self.cards_built.get() + 1);
        let zoom = self.viewport.zoom;
        let origin = self.viewport.screen(position(node));
        let colors = cx.theme().colors();
        let trigger = node.configuration["shape"] == "trigger";
        let status = self.activity.status(&node.id);
        let color = if let Some(status) = status {
            status.color(cx)
        } else if selected {
            colors.border_focused
        } else if blocked {
            cx.theme().status().warning
        } else if trigger {
            cx.theme().status().success
        } else if diamond(node) {
            cx.theme().status().warning
        } else {
            colors.border
        };
        let background = if blocked && status.is_none() {
            cx.theme().status().warning_background
        } else {
            colors.elevated_surface_background
        };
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
                .when(!resolved || blocked, |card| card.border_dashed())
                .rounded(px(if trigger { height(node) } else { 18. } * zoom));
        }
        if zoom < 0.65 {
            return element
                .child(
                    div()
                        .text_size(px((14. * zoom).max(8.)))
                        .max_w(px(WIDTH * zoom))
                        .truncate()
                        .child(status.map_or_else(
                            || node.label.clone(),
                            |status| status.label().to_string(),
                        )),
                )
                .into_any_element();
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
            .when(blocked, |card| {
                card.child(
                    div()
                        .debug_selector(|| format!("blocked-{}", node.label))
                        .absolute()
                        .top(px(-9. * zoom))
                        .left(px(10. * zoom))
                        .child(
                            Typography::new("Blocked")
                                .size(LabelSize::XSmall)
                                .color(Color::Warning),
                        ),
                )
            })
            .when(
                node.source
                    .as_ref()
                    .and_then(|source| source.get("disabled"))
                    .and_then(serde_json::Value::as_bool)
                    == Some(true),
                |card| {
                    card.child(
                        div()
                            .debug_selector(|| format!("disabled-{}", node.label))
                            .absolute()
                            .bottom(px(-9. * zoom))
                            .left(px(10. * zoom))
                            .child(
                                Typography::new("Disabled")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                },
            )
            .when(pinned, |card| {
                card.child(
                    div()
                        .debug_selector(|| format!("pinned-{}", node.label))
                        .absolute()
                        .top(px(4. * zoom))
                        .right(px(10. * zoom))
                        .child(
                            Typography::new("Pinned")
                                .size(LabelSize::XSmall)
                                .color(Color::Info),
                        ),
                )
            })
            .child(
                Typography::new(if let Some(status) = status {
                    status.label()
                } else if !resolved {
                    "Unresolved"
                } else if node.worker.is_some() {
                    "Assigned"
                } else {
                    "Local"
                })
                .size(LabelSize::XSmall)
                .color(if resolved { Color::Muted } else { Color::Error }),
            );
        let branches = node
            .ports
            .iter()
            .filter(|port| port.direction == PortDirection::Output && port.name != "error")
            .count();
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
            let failure = output && port.name == "error";
            let label = match port.name.as_str() {
                "true" => "Yes".to_string(),
                "false" => "No".to_string(),
                "error" => "Error".to_string(),
                name if output => n8n_output_label(node, name, branches),
                _ => String::new(),
            };
            let fill = if active {
                colors.text_accent
            } else if failure {
                cx.theme().status().error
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
                                .debug_selector(|| {
                                    format!("label-{}-{}", node.node_type, port.name)
                                })
                                .absolute()
                                .left(px(21.))
                                .bg(colors.editor_background)
                                .child(Typography::new(label).size(LabelSize::XSmall).color(
                                    if failure {
                                        Color::Error
                                    } else {
                                        Color::Default
                                    },
                                )),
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

    fn minimap(
        &self,
        graph: &GraphV2,
        wires: Vec<(Point<Pixels>, Point<Pixels>, Hsla)>,
        cx: &Context<WorkflowView>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let mut header = h_flex()
            .items_center()
            .justify_between()
            .gap_1()
            .p_1()
            .child(
                Typography::new(format!("Mini Map  {:.0}%", self.viewport.zoom * 100.))
                    .size(LabelSize::Small),
            );
        if !self.map_closed {
            header = header.child(control(
                "size-map",
                if self.map_large { "↙" } else { "↗" },
                ActionKind::ResizeMap,
                cx,
            ));
        }
        header = header.child(control(
            "fold-map",
            if self.map_closed { "+" } else { "−" },
            ActionKind::ToggleMap,
            cx,
        ));
        let mut frame = v_flex()
            .absolute()
            .right(px(16.))
            .bottom(px(16.))
            .rounded_lg()
            .border_1()
            .bg(colors.elevated_surface_background)
            .border_color(if self.map_focus {
                colors.border_focused
            } else {
                colors.border
            })
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(cx.listener(|view, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && let Some(canvas) = view.builder.as_mut()
                    && let Some(Drag::Map(drag)) = &canvas.drag
                {
                    drag.pan(event.position, false, &mut canvas.viewport);
                    cx.notify();
                }
            }))
            .child(header);
        if !self.map_closed {
            let board = self.board_bounds.size;
            let width = if self.map_large {
                (board.width * 0.48).min(px(440.))
            } else {
                (board.width * 0.19).min(px(290.))
            }
            .max(px(200.))
            .min((board.width - px(32.)).max(px(1.)));
            let area = size(width, (width / 1.75).min(board.height * 0.38));
            let viewport = self.viewport;
            let map = if let Some(Drag::Map(drag)) = &self.drag {
                drag.map
            } else {
                Minimap::new(board, area, graph_bounds(graph), viewport)
            };
            let markers = graph
                .nodes
                .iter()
                .map(|node| {
                    let status = self.activity.status(&node.id);
                    let color = status.map(|status| status.color(cx)).unwrap_or_else(|| {
                        if diamond(node) {
                            cx.theme().status().warning
                        } else {
                            colors.text_accent
                        }
                    });
                    (node_bounds(node), color, status == Some(Status::Active))
                })
                .collect();
            let origin = std::rc::Rc::new(std::cell::Cell::new(Point::default()));
            let layout_origin = origin.clone();
            let wheel_origin = origin.clone();
            let accent = colors.text_accent;
            frame = frame.child(
                div()
                    .id("map")
                    .debug_selector(|| "mini-map".into())
                    .w(area.width)
                    .h(area.height)
                    .relative()
                    .overflow_hidden()
                    .cursor_pointer()
                    .bg(colors.editor_background)
                    .child(
                        canvas(
                            move |bounds, _, _| layout_origin.set(bounds.origin),
                            move |bounds, _, window, _| {
                                map.paint(bounds, viewport, markers, wires, accent, window);
                            },
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            view.interact(window, cx, |canvas, _, _| {
                                canvas.map_focus = true;
                                canvas.drag = Some(Drag::Map(MapDrag::begin(
                                    map,
                                    event.position,
                                    event.position - origin.get(),
                                    &mut canvas.viewport,
                                )));
                                Ok(())
                            });
                        }),
                    )
                    .on_scroll_wheel(cx.listener(
                        move |view, event: &gpui::ScrollWheelEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(canvas) = view.builder.as_mut() {
                                let world = map
                                    .transform
                                    .screen_to_world(event.position - wheel_origin.get());
                                let factor =
                                    (f32::from(event.delta.pixel_delta(px(20.)).y) * 0.002).exp();
                                canvas.viewport.zoom_at(board.center(), factor);
                                canvas.viewport.center_at(world, board);
                                cx.notify();
                            }
                        },
                    )),
            );
        }
        frame.into_any_element()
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
        let pinned: HashSet<&str> = graph
            .source
            .as_ref()
            .and_then(|source| source.get("pinData"))
            .and_then(|pins| pins.as_object())
            .map(|pins| pins.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut points = std::collections::HashMap::with_capacity(graph.nodes.len() * 2);
        for node in &graph.nodes {
            for port in &node.ports {
                points.insert(
                    (node.id.as_str(), port.name.as_str()),
                    position(node) + handle(node, port),
                );
            }
        }
        let lookup = |endpoint: &Endpoint| {
            points
                .get(&(endpoint.node.as_str(), endpoint.port.as_str()))
                .copied()
        };
        let board = self.board_bounds.size;
        let visible = self
            .viewport
            .visible(board)
            .dilate(px(14.) / self.viewport.zoom);
        let mut wires = Vec::new();
        let mut overview = Vec::with_capacity(if self.map_closed {
            0
        } else {
            graph.edges.len()
        });
        let mut labels = Vec::new();
        let mut wire_bar = None;
        let colors = cx.theme().colors();
        for edge in &graph.edges {
            let (Some(start), Some(end)) = (lookup(&edge.from), lookup(&edge.to)) else {
                continue;
            };
            let chosen = self.wire.as_ref() == Some(&edge.id);
            let active = self.activity.active(edge);
            let blocked = state.blocked.contains(&edge.to.node);
            let color = if active {
                Status::Active.color(cx)
            } else if chosen {
                colors.text_accent
            } else if blocked {
                cx.theme().status().warning
            } else if edge.kind == EdgeKind::Data {
                cx.theme().status().warning
            } else {
                colors.text_muted
            };
            if !self.map_closed {
                overview.push((start, end, color));
            }
            let start = self.viewport.screen(start);
            let end = self.viewport.screen(end);
            let span = ((end.x - start.x).abs() * 0.5).max(px(48.));
            if start.y.min(end.y) > board.height + px(14.)
                || start.y.max(end.y) < px(-14.)
                || start.x.min(end.x) - span > board.width
                || start.x.max(end.x) + span < px(0.)
            {
                continue;
            }
            wires.push((
                start,
                end,
                color,
                matches!(edge.kind, EdgeKind::Bidi { .. }),
                self.activity.packets(edge, cx.reduce_motion()),
                blocked,
            ));
            if self.viewport.zoom < 0.65 && !chosen {
                continue;
            }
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
            if middle.x < px(-20.)
                || middle.x > board.width + px(20.)
                || middle.y < px(-13.)
                || middle.y > board.height + px(13.)
            {
                continue;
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
            && let Some(start) = self.source.as_ref().and_then(lookup)
        {
            let start = self.viewport.screen(start);
            wires.push((start, start + *delta, colors.text_accent, false, 0, false));
        }
        let phase = (self.clock.elapsed().as_secs_f64() / 1.2).fract() as f32;
        let previous = self.board_bounds;
        let view = cx.weak_entity();
        div()
            .id("builder-board")
            .relative()
            .overflow_hidden()
            .size_full()
            .flex_1()
            .min_w_0()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        if previous != bounds {
                            window.defer(cx, move |_, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |view, cx| {
                                        if let Some(canvas) = view.builder.as_mut() {
                                            canvas.board_bounds = bounds;
                                            cx.notify();
                                        }
                                    });
                                }
                            });
                        }
                    },
                    move |bounds, _, window, _| {
                        if wires.iter().any(|wire| wire.4 > 0) {
                            window.request_animation_frame();
                        }
                        for (start, end, color, bidi, packets, dashed) in wires {
                            paint_wire(
                                bounds.origin + start,
                                bounds.origin + end,
                                color,
                                dashed,
                                bidi,
                                packets,
                                phase,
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
            .children(
                graph
                    .nodes
                    .iter()
                    .filter(|node| visible.intersects(&node_bounds(node)))
                    .map(|node| {
                        self.node(
                            node,
                            state.selected.as_ref() == Some(&node.id),
                            state.resolved(node),
                            pinned.contains(node.label.as_str()),
                            state.blocked.contains(&node.id),
                            cx,
                        )
                    }),
            )
            .children(wire_bar)
            .child(self.minimap(graph, overview, cx))
            .on_scroll_wheel(cx.listener(|view, event: &gpui::ScrollWheelEvent, _, cx| {
                if let Some(canvas) = view.builder.as_mut() {
                    let factor = (f32::from(event.delta.pixel_delta(px(20.)).y) * 0.002).exp();
                    canvas
                        .viewport
                        .zoom_at(event.position - canvas.board_bounds.origin, factor);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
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
                        Drag::Map(drag) => drag.pan(event.position, false, &mut canvas.viewport),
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
                        if let Some(Drag::Map(drag)) = drag {
                            drag.pan(event.position, true, &mut canvas.viewport);
                        }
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
                cx.listener(|view, event: &gpui::MouseUpEvent, _, cx| {
                    if let Some(canvas) = view.builder.as_mut()
                        && let Some(drag) = canvas.drag.take()
                    {
                        if let Drag::Map(drag) = drag {
                            drag.pan(event.position, true, &mut canvas.viewport);
                        }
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
                            || matches!(
                                settings.node.node_type.as_str(),
                                "context_file"
                                    | "document"
                                    | "voiceover"
                                    | "music"
                                    | "context-bucket"
                            )
                        {
                            fields.push(&settings.prompt);
                        }
                        if settings.node.node_type == "context-bucket" {
                            fields.push(&settings.thread);
                        }
                        fields.extend([&settings.endpoint, &settings.credential, &settings.server]);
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
                ("fit", "Fit", Fit),
                ("run", "Run", Run),
            ] {
                toolbar = toolbar.child(control(id, title, action, cx));
            }
        }
        #[cfg(unix)]
        {
            if state.enabled {
                let count = state.run.threads.waiting().len();
                toolbar = toolbar.child(control(
                    "threads",
                    if count == 0 {
                        "Threads".to_owned()
                    } else {
                        format!("Threads · {count} waiting")
                    },
                    Threads,
                    cx,
                ));
            }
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
        #[cfg(unix)]
        if let Some(input) = &canvas.thread_input {
            main = main.child(canvas.thread_drawer(state, input, cx));
        }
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
                .child(control(
                    "policy",
                    format!("Start · {:?}", settings.node.policy),
                    Policy,
                    cx,
                ))
                .child("Worker UUID · required on server")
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
            } else if settings.node.node_type == "context-bucket" {
                drawer = drawer
                    .child("Task · optional, no secrets")
                    .child(div().h(px(30.)).child(settings.prompt.clone()))
                    .child("Thread summary · optional, no secrets")
                    .child(div().h(px(30.)).child(settings.thread.clone()));
            } else if matches!(
                settings.node.node_type.as_str(),
                "context_file" | "document" | "voiceover" | "music"
            ) {
                drawer = drawer
                    .child("Project file")
                    .child(div().h(px(30.)).child(settings.prompt.clone()));
            }
            main = main.child(
                drawer
                    .child(if external(&settings.node) {
                        "Registered adapter · this workspace"
                    } else {
                        "Registered provider · this profile only"
                    })
                    .child("Endpoint UUID")
                    .child(div().h(px(30.)).child(settings.endpoint.clone()))
                    .child("Credential UUID · never paste keys")
                    .child(div().h(px(30.)).child(settings.credential.clone()))
                    .child("Workflow server UUID · blank runs locally")
                    .child(div().h(px(30.)).child(settings.server.clone()))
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
#[path = "../performance.rs"]
pub(crate) mod performance;

#[cfg(test)]
mod builder_canvas {
    use super::*;

    pub(super) fn fixture(root: &std::path::Path) -> Result<BuilderState> {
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

    #[cfg(unix)]
    #[gpui::test]
    async fn coordinator_ownership_reconnect_after_saved_owner_change(
        cx: &mut gpui::TestAppContext,
    ) {
        reconnect_after_edit(true, cx).await.expect("reconnect");
    }

    #[gpui::test]
    async fn the_shipped_package_selects_the_n8n_shell(cx: &mut gpui::TestAppContext) {
        let (_root, _panel, _view, window) = native_fixture(cx);
        install_builder(window).await.expect("install package");
        let package = window
            .update(|_, cx| ExtensionStore::global(cx).read(cx).workflow_contribution())
            .expect("package");
        assert_eq!(package.api_version, 2);
        let state = crate::panel::BuilderState {
            package: Some(package),
            ..Default::default()
        };
        assert!(state.uses_n8n_layout());
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn coordinator_ownership_denial_after_commit(cx: &mut gpui::TestAppContext) {
        reconnect_after_edit(false, cx)
            .await
            .expect("monitor denial");
    }

    #[cfg(unix)]
    async fn reconnect_after_edit(lose_ack: bool, cx: &mut gpui::TestAppContext) -> Result<()> {
        use gpui_tokio::Tokio;
        use workflow_runtime::{remote::coordinator_ownership::Fixture, worker::WorkerError};
        cx.executor().allow_parking();
        let (root, panel, _view, window) = native_fixture(cx);
        install_builder(window).await?;
        let fixture = window
            .update(|_, cx| Tokio::spawn_result(cx, Fixture::start()))
            .await?;
        let original = fixture.launch.revision.clone();
        std::fs::write(root.path().join("AGENTS.md"), "first")?;
        std::fs::write(root.path().join("second.txt"), "second")?;
        let client = fixture.client.clone();
        let stale = fixture.stale_client()?;
        let (key, task) = window.update(|window, cx| {
            panel.update(cx, |panel, cx| -> Result<_> {
                let state = &mut panel.builder;
                let library = state.library.as_mut().context("library")?;
                library.profile = original.profile;
                library.workspace = original.workspace.context("workspace")?;
                state.document = Some(original.clone());
                state.saved = state.document.clone();
                state.package = Some(
                    ExtensionStore::global(cx)
                        .read(cx)
                        .workflow_contribution()
                        .context("package")?,
                );
                panel.launch_builder_with(
                    move |approved: ApprovedRun| async move {
                        let run = approved.submit(&client).await?;
                        if lose_ack {
                            return Err(client::CoordinatorError::Unavailable.into());
                        }
                        Ok((stale, run))
                    },
                    window,
                    cx,
                )?;
                let controls = &mut panel.builder.run;
                Ok((
                    controls.active.as_ref().context("active")?.0.launch.key,
                    controls.task.take().context("task")?,
                ))
            })
        })?;
        window
            .condition(&panel, |panel, _| {
                panel.builder.run.message == "Review file transfer"
                    || panel.builder.run.active.is_none()
            })
            .await;
        window.simulate_prompt_answer("Transfer and run");
        task.await;
        let client = fixture.client.clone();
        let _server = window
            .update(|_, cx| {
                Tokio::spawn_result(cx, async move {
                    fixture.report_worker_failure(WorkerError::Quota).await?;
                    Ok(fixture)
                })
            })
            .await?;
        let retry = window.update(|window, cx| {
            panel.update(cx, |panel, cx| -> Result<_> {
                let state = &mut panel.builder;
                assert_eq!(
                    state.run.active.as_ref().map(|(run, _)| run.launch.key),
                    Some(key),
                    "{}",
                    state.run.message
                );
                state.select_coordinator(None)?;
                state.document.as_mut().context("document")?.revision += 1;
                state.saved = state.document.clone();
                panel.launch_builder_with(
                    move |approved: ApprovedRun| async move {
                        ensure!(approved.launch.key == key, "launch key changed");
                        let run = approved.submit(&client).await?;
                        Ok((client, run))
                    },
                    window,
                    cx,
                )?;
                panel.builder.run.task.take().context("retry")
            })
        })?;
        retry.await;
        panel.read_with(window, |panel, _| -> Result<()> {
            let controls = &panel.builder.run;
            assert!(controls.active.is_none(), "{}", controls.message);
            assert!(
                controls.message.contains("byte limit"),
                "{}",
                controls.message
            );
            assert_eq!(
                controls.monitor.as_ref().context("monitor")?.document,
                original
            );
            assert_eq!(panel.builder.graph()?.coordinator, CoordinatorRef::Local);
            Ok(())
        })
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn coordinator_ownership_denied_transfer(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let files = ::fs::FakeFs::new(cx.executor());
        let (root, panel, _view, window) = native_fixture(cx);
        std::fs::write(root.path().join("input.txt"), "approved input").expect("fixture");
        std::fs::write(root.path().join("unlisted.txt"), "private").expect("fixture");
        let worker = Uuid::new_v4();
        let server = Uuid::new_v4();
        let task = window.update(|window, cx| {
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            extension::init(cx);
            gpui_tokio::init(cx);
            extension_host::init(
                extension::ExtensionHostProxy::global(cx),
                files,
                ::client::Client::new(http_client::FakeHttpClient::with_200_response()),
                node_runtime::NodeRuntime::unavailable(),
                cx,
            );
            panel.update(cx, |panel, cx| {
                let state = &mut panel.builder;
                let graph = state.document.as_mut().expect("workflow");
                let mut file = file_node("input.txt").expect("file");
                file.worker = Some(worker);
                graph.nodes = vec![file];
                graph.edges.clear();
                state.select_coordinator(Some(server)).expect("server");
                state.saved = state.document.clone();
                panel
                    .launch_builder_with(|_| async { panic!("local fallback") }, window, cx)
                    .expect("launch");
                panel.builder.run.task.take().expect("retained task")
            })
        });
        window
            .condition(&panel, |panel, _| {
                panel.builder.run.message == "Review file transfer"
                    || panel.builder.run.active.is_none()
            })
            .await;
        let (_, detail) = window.pending_prompt().expect("transfer prompt");
        assert!(detail.contains(&server.to_string()) && detail.contains(&worker.to_string()));
        assert!(detail.contains("input.txt") && detail.contains("14 bytes"));
        assert!(!detail.contains("unlisted.txt") && !detail.contains("approved input"));
        window.simulate_prompt_answer("Cancel");
        task.await;
        panel.read_with(window, |panel, _| {
            assert!(panel.builder.run.active.is_none());
            assert_eq!(panel.builder.run.message, "Launch canceled");
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn coordinator_ownership_native_settings(cx: &mut gpui::TestAppContext) {
        let (_root, panel, view, cx) = native_fixture(cx);
        cx.simulate_keystrokes("w");
        let server = Uuid::new_v4();
        let worker = Uuid::new_v4();
        view.update_in(cx, |view, window, cx| {
            let settings = view
                .builder
                .as_ref()
                .and_then(|canvas| canvas.settings.as_ref())
                .expect("worker settings");
            settings.server.update(cx, |editor, cx| {
                editor.set_text(server.to_string(), window, cx)
            });
            settings.worker.update(cx, |editor, cx| {
                editor.set_text(worker.to_string(), window, cx)
            });
        });
        cx.simulate_keystrokes("ctrl-enter");
        panel.read_with(cx, |panel, _| {
            let graph = panel.builder.graph().expect("graph");
            assert_eq!(
                graph.coordinator,
                CoordinatorRef::Server {
                    profile: graph.profile,
                    server
                }
            );
            assert_eq!(panel.builder.selected().expect("node").worker, Some(worker));
        });
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(
            panel.read_with(cx, |panel, _| panel
                .builder
                .graph()
                .expect("graph")
                .coordinator
                .clone()),
            CoordinatorRef::Local
        );
    }

    #[cfg(unix)]
    #[test]
    fn coordinator_ownership_saved_owner_is_used() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        let owner = CoordinatorRef::Server {
            profile: state.graph()?.profile,
            server: Uuid::new_v4(),
        };
        state.document.as_mut().context("graph")?.coordinator = owner.clone();
        state.saved = state.document.clone();
        let launch = state.launch(std::path::Path::new("."))?;
        assert_eq!(launch.owner, owner);
        assert_eq!(launch.revision.coordinator, owner);
        Ok(())
    }

    #[test]
    fn viewport_roundtrip() -> Result<()> {
        let board = size(px(800.), px(600.));
        let mut viewport = Viewport::default();
        let anchor = point(px(310.), px(225.));
        let fixed = viewport.screen_to_world(anchor);
        viewport.zoom_at(anchor, 1.65);
        assert!((viewport.screen(fixed) - anchor).magnitude() < 1.);
        let world = point(px(-370.), px(1425.));
        let graph = Bounds::new(world, size(px(6500.), px(2600.)));
        for width in [190., 440.] {
            let map = Minimap::new(
                board,
                size(px(width), px(width / 1.75)),
                Some(graph),
                viewport,
            );
            let error = map.transform.screen_to_world(map.transform.screen(world)) - world;
            assert!(error.magnitude() < 1.);
            viewport.center_at(world, board);
            assert!(
                (map.visible_rect(&viewport).center() - map.transform.screen(world)).magnitude()
                    < 1.
            );
        }
        let empty = Minimap::new(board, board, None, viewport);
        assert!(empty.visible_rect(&viewport).size.width > px(0.));
        let root = tempfile::tempdir()?;
        let state = fixture(root.path())?;
        let mut edge = state.graph()?.edges.first().context("wire")?.clone();
        let mut activity = Activity::default();
        assert_eq!(activity.packets(&edge, false), 0);
        let source = Uuid::new_v4();
        activity.dispatch(source, edge.from.node.clone());
        activity.apply_event_batch(&[RunEvent::Succeeded {
            attempt: source,
            condition: None,
            outputs: vec![],
            error: false,
        }]);
        let target = Uuid::new_v4();
        activity.dispatch(target, edge.to.node.clone());
        assert_eq!(activity.packets(&edge, false), 1);
        edge.kind = EdgeKind::Bidi {
            initiator: edge.from.node.clone(),
            max_turns: 4,
            timeout_ms: 1000,
        };
        assert_eq!(activity.packets(&edge, false), 2);
        assert_eq!(activity.packets(&edge, true), 0);
        assert_eq!(activity.status(&edge.to.node), Some(Status::Active));
        activity.apply_event_batch(&[RunEvent::Failed(target), RunEvent::Cancel]);
        assert_eq!(activity.status(&edge.to.node), Some(Status::Failed));
        assert_eq!(activity.packets(&edge, false), 0);
        Ok(())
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
        let launch = state.launch(std::path::Path::new("."))?;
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
        assert!(state.launch(std::path::Path::new(".")).is_err());
        Ok(())
    }
    pub(super) async fn install_builder(window: &mut gpui::VisualTestContext) -> Result<()> {
        let files = ::fs::FakeFs::new(window.executor());
        let store = window.update(|_, cx| {
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            extension::init(cx);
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
        store
            .update(window, |store, cx| {
                store.install_workflow("/builder".into(), cx)
            })
            .await?;
        Ok(())
    }

    pub(super) fn native_fixture(
        cx: &mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<WorkflowPanel>,
        Entity<WorkflowView>,
        &mut gpui::VisualTestContext,
    ) {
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
        (root, panel, view, cx)
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn threads_repair(cx: &mut gpui::TestAppContext) {
        threads_journey(cx).await.expect("threads journey");
    }

    #[cfg(unix)]
    async fn threads_journey(cx: &mut gpui::TestAppContext) -> Result<()> {
        use gpui_tokio::Tokio;
        cx.executor().allow_parking();
        let (root, panel, view, window) = native_fixture(cx);
        window.update(|_, cx| gpui_tokio::init(cx));
        let mut launch = panel.update(window, |panel, _| {
            panel.builder.saved = panel.builder.document.clone();
            panel.builder.launch(std::path::Path::new("."))
        })?;
        let actor = launch.revision.nodes.first_mut().context("actor")?;
        actor.policy = ExecutionPolicy::Manual;
        let node = actor.id.clone();
        let path = root.path().join("runtime");
        let client = client::Coordinator::new(&path, launch.revision.profile)?;
        let launch_copy = launch.clone();
        let (server, run) = window
            .update(|_, cx| {
                let client = client.clone();
                Tokio::spawn_result(cx, async move {
                    let server =
                        tokio::spawn(
                            async move { workflow_runtime::coordinator::serve(&path).await },
                        );
                    let run = client.submit(launch_copy).await?;
                    Ok((server, run))
                })
            })
            .await?;
        let reconnect = |window: &mut gpui::VisualTestContext| {
            panel.update(window, |panel, cx| {
                panel.builder.selected = Some(node.clone());
                panel.observe_run(client.clone(), run, &launch, cx);
            })
        };
        reconnect(window);
        window
            .condition(&panel, |panel, _| {
                panel.builder.run.threads.waiting().len() == 1
            })
            .await;
        view.update_in(window, |view, window, cx| {
            cx.notify();
            view.builder
                .as_mut()
                .context("canvas")?
                .action(ActionKind::Threads, window, cx)
        })?;
        window.run_until_parked();
        assert!(window.debug_bounds("workflow-threads").is_some());
        panel.update(window, |panel, _| -> Result<()> {
            let actor = panel
                .builder
                .document
                .as_mut()
                .context("graph")?
                .nodes
                .first_mut()
                .context("actor")?;
            actor.configuration["prompt"] = "Keep the original instructions".into();
            Ok(())
        })?;
        view.update_in(window, |view, window, cx| -> Result<()> {
            let canvas = view.builder.as_mut().context("canvas")?;
            for (message, expected) in [
                ("first", "Keep the original instructions\n\nYou: first"),
                (
                    "second",
                    "Keep the original instructions\n\nYou: first\n\nYou: second",
                ),
            ] {
                canvas
                    .thread_input
                    .as_ref()
                    .context("input")?
                    .update(cx, |input, cx| input.set_text(message, window, cx));
                canvas.action(ActionKind::Thread(threads::Action::Ask), window, cx)?;
                assert_eq!(
                    panel.read(cx).builder.selected()?.configuration["prompt"],
                    expected
                );
            }
            Ok(())
        })?;
        let decide = |window: &mut gpui::VisualTestContext, decision| {
            panel.update(window, |panel, cx| panel.decide(decision, cx))
        };
        decide(window, Decision::Pause)?;
        window
            .condition(&panel, |panel, _| panel.builder.run.threads.paused())
            .await;
        reconnect(window);
        window
            .condition(&panel, |panel, _| panel.builder.run.threads.paused())
            .await;
        let attempt = panel
            .read_with(window, |panel, _| {
                panel
                    .builder
                    .run
                    .threads
                    .waiting()
                    .first()
                    .map(|gate| gate.intent.attempt)
            })
            .context("manual")?;
        decide(window, Decision::Start(attempt))?;
        window
            .condition(&panel, |panel, _| {
                panel.builder.run.threads.waiting().is_empty()
            })
            .await;
        decide(window, Decision::Resume)?;
        window
            .condition(&panel, |panel, _| !panel.builder.run.threads.paused())
            .await;
        reconnect(window);
        window
            .condition(&panel, |panel, _| {
                panel
                    .builder
                    .run
                    .threads
                    .state
                    .as_ref()
                    .is_some_and(|state| state.sequence == 4 && !state.uncertain)
            })
            .await;
        let database = root.path().join("runtime/runs.sqlite");
        let sequence = panel
            .read_with(window, |panel, _| {
                panel
                    .builder
                    .run
                    .threads
                    .state
                    .as_ref()
                    .map(|state| state.sequence)
            })
            .context("attached")?;
        window
            .update(|_, cx| {
                Tokio::spawn_result(cx, async move {
                    workflow_runtime::store::expire_test_write(&database, run, attempt).await
                })
            })
            .await?;
        window
            .executor()
            .advance_clock(std::time::Duration::from_millis(350));
        window
            .condition(&panel, |panel, _| {
                panel
                    .builder
                    .run
                    .threads
                    .state
                    .as_ref()
                    .is_some_and(|state| state.uncertain && state.sequence == sequence)
            })
            .await;
        window
            .update(|_, cx| {
                Tokio::spawn_result(cx, async move {
                    assert!(client.pending(run).await?.is_empty());
                    assert_eq!(client.submit(launch).await?, run);
                    client.cancel(run).await
                })
            })
            .await?;
        panel.update(window, |panel, _| {
            let original = panel.builder.document.clone();
            panel
                .builder
                .run
                .threads
                .conversation(&node)
                .reply("Try narrowing the patch");
            assert_eq!(panel.builder.document, original);
            assert_eq!(
                panel.builder.run.threads.conversation(&node).suggestion(),
                Some("Try narrowing the patch")
            );
            assert!(
                panel
                    .builder
                    .run
                    .threads
                    .conversation("other")
                    .suggestion()
                    .is_none()
            );
        });
        server.abort();
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn threads_repair_retains_checkpoint_and_only_runs_selected_branch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.saved = state.document.clone();
        let mut launch = state.launch(std::path::Path::new("."))?;
        let path = root.path().join("runtime");
        let client = client::Coordinator::new(&path, launch.revision.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let first = file_node("input")?;
        let mut second = file_node("second")?;
        std::fs::write(root.path().join("input"), "immutable")?;
        std::fs::write(root.path().join("second"), "before")?;
        let edge = launch.revision.edges.first_mut().context("wire")?;
        edge.from.node = first.id.clone();
        edge.to.node = second.id.clone();
        launch.revision.nodes = vec![first, second.clone()];
        let approved = ApprovedRun::new(launch.clone(), root.path().to_owned(), None)?;
        let parent = approved
            .execute(client.clone(), CancellationToken::new(), |_| {})
            .await?;
        assert_eq!(parent.status, workflow_core::RunStatus::Succeeded);
        let original = client.events(parent.run, 0).await?;
        std::fs::remove_file(root.path().join("input"))?;
        std::fs::write(root.path().join("new"), "after")?;
        launch.key = Uuid::new_v4();
        second.configuration["path"] = "new".into();
        *launch.revision.nodes.last_mut().context("node")? = second.clone();
        let mut retry = ApprovedRun::new(launch, root.path().to_owned(), None)?;
        retry.fork(
            Repair {
                parent: parent.run,
                node: Uuid::parse_str(&second.id)?,
            },
            approved.launch.revision.revision,
        )?;
        let report = retry
            .execute(client.clone(), CancellationToken::new(), |_| {})
            .await?;
        assert_eq!(report.status, workflow_core::RunStatus::Succeeded);
        assert_eq!(client.events(parent.run, 0).await?, original);
        let attempts = client.activity(report.run).await?;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts.first().context("attempt")?.1, second.id);
        let events = client.events(report.run, 0).await?;
        let Some(RunEvent::Succeeded { outputs, .. }) = events.last() else {
            anyhow::bail!("no output")
        };
        let artifact = client.artifacts(retry.scope)?;
        let output = artifact
            .lookup(outputs.first().context("output")?.id)
            .await?;
        assert_eq!(artifact.read(&output, 100).await?, b"after");
        server.abort();
        Ok(())
    }

    #[cfg(unix)]
    #[gpui::test]
    fn viewport_roundtrip_native(cx: &mut gpui::TestAppContext) {
        let (_root, panel, view, cx) = native_fixture(cx);
        cx.run_until_parked();
        let (source, target) = (Uuid::new_v4(), Uuid::new_v4());
        panel.update(cx, |panel, cx| {
            let document = panel.builder.graph().expect("graph").clone();
            let edge = document.edges.first().expect("wire").clone();
            let mut monitor = Monitor {
                key: Uuid::new_v4(),
                document,
                previous: Activity::default(),
                sequence: 0,
                checkpoint_events: 0,
                latest: Default::default(),
                finished: None,
            };
            monitor.previous.start(&monitor.document);
            monitor.advance(client::RunDelta {
                events: vec![RunEvent::Start],
                dispatch: Some((source, edge.from.node)),
            });
            monitor.advance(client::RunDelta {
                events: vec![RunEvent::Succeeded {
                    attempt: source,
                    condition: None,
                    outputs: vec![],
                    error: false,
                }],
                dispatch: Some((target, edge.to.node)),
            });
            panel.builder.run.monitor = Some(monitor);
            cx.notify();
        });
        cx.run_until_parked();
        let assert_markers = |cx: &mut gpui::VisualTestContext, motion: bool| {
            let map = cx.debug_bounds("mini-map").expect("minimap");
            let node = cx.debug_bounds("node-bun").expect("target");
            cx.update(|window, cx| {
                let active = Status::Active.color(cx);
                let quads: Vec<_> = window
                    .painted_quads()
                    .into_iter()
                    .filter(|quad| quad.border_color == active)
                    .map(|quad| quad.bounds.map(|value| px(value.0 / window.scale_factor())))
                    .collect();
                assert!(
                    quads.iter().any(|bounds| bounds.contains(&node.center())),
                    "{quads:?}"
                );
                assert!(
                    quads.iter().any(|bounds| map.contains(&bounds.center())),
                    "{quads:?}"
                );
                assert_eq!(
                    quads
                        .iter()
                        .filter(|bounds| bounds.size == size(px(7.), px(7.)))
                        .count(),
                    usize::from(motion)
                );
            });
        };
        assert_markers(cx, true);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        cx.simulate_keystrokes("shift-right");
        assert_markers(cx, false);
        view.update(cx, |view, cx| view.apply_events(&[RunEvent::Cancel], cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                !window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.border_color == Status::Active.color(cx))
            )
        });
        let map = cx.debug_bounds("mini-map").expect("minimap");
        cx.simulate_keystrokes("shift-m");
        assert!(cx.debug_bounds("mini-map").expect("large").size.width > map.size.width);
        cx.simulate_keystrokes("shift-m");
        assert_eq!(cx.debug_bounds("mini-map").expect("small").size, map.size);
        let click = map.center() + point(px(20.), px(0.));
        let offset = |cx: &gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.builder.as_ref().expect("canvas").viewport.offset
            })
        };
        let first = offset(cx);
        cx.simulate_mouse_down(click, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(click, MouseButton::Left, Default::default());
        assert!(
            offset(cx).x < first.x,
            "first={first:?}, now={:?}, map={map:?}",
            offset(cx)
        );
        let after = offset(cx);
        cx.simulate_keystrokes("right");
        assert!(offset(cx).x < after.x);
        assert!(panel.read_with(cx, |panel, _| panel.builder.undo.is_empty()));
        cx.simulate_keystrokes("home");
        assert!(cx.debug_bounds("node-agent").is_some());
        let start = cx.debug_bounds("mini-map").expect("map").center();
        let end = start + point(px(-40.), px(0.));
        let before = offset(cx);
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        let shifted = offset(cx);
        assert!(shifted.x > before.x);
        cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
        assert_eq!(shifted, offset(cx));
        cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
        cx.simulate_keystrokes("right right right right right right right right right right");
        assert!(cx.debug_bounds("node-agent").is_none());
        cx.simulate_keystrokes("m");
        assert!(cx.debug_bounds("mini-map").is_none());
        cx.simulate_keystrokes("m home");
        assert!(cx.debug_bounds("node-agent").is_some());
    }
    #[gpui::test]
    fn viewport_roundtrip_v9_samples(cx: &mut gpui::TestAppContext) {
        let (_root, panel, view, cx) = native_fixture(cx);
        for (name, groups, expected) in [
            ("fullstack", 1, 5),
            ("fullstack-v9", 1, 10),
            ("youtube", 1, 7),
            ("youtube-v9", 1, 10),
            ("demo", 6, 60),
        ] {
            panel.update(cx, |panel, cx| {
                let state = &mut panel.builder;
                let templates = &state
                    .package
                    .as_ref()
                    .expect("package")
                    .configuration
                    .templates;
                let presets = (0..groups)
                    .flat_map(|index| {
                        let id = if name != "demo" {
                            name
                        } else if index % 2 == 0 {
                            "fullstack-v9"
                        } else {
                            "youtube-v9"
                        };
                        if id == "fullstack-v9" {
                            return [
                                "start",
                                "planner",
                                "architect",
                                "frontend",
                                "backend",
                                "floci-docker",
                                "dev-tests",
                                "reviewer",
                                "approval",
                                "aws-deploy",
                            ]
                            .map(str::to_owned)
                            .to_vec();
                        }
                        if id == "youtube-v9" {
                            return [
                                "start",
                                "planner",
                                "script",
                                "comfyui",
                                "video",
                                "voiceover",
                                "music",
                                "render",
                                "approval",
                                "publish",
                            ]
                            .map(str::to_owned)
                            .to_vec();
                        }
                        templates
                            .iter()
                            .find(|template| template.id == id)
                            .expect("template")
                            .nodes
                            .clone()
                    })
                    .collect::<Vec<_>>();
                state.saved = state.document.clone();
                state.start(name, &presets).expect("template");
                let graph = state.document.as_mut().expect("graph");
                let positions = [
                    (315., 205.),
                    (0., 205.),
                    (315., 0.),
                    (635., 0.),
                    (635., 205.),
                    (635., 410.),
                    (955., 205.),
                    (1280., 205.),
                    (1610., 82.),
                    (1610., 357.),
                ];
                for (index, (node, (x, y))) in graph
                    .nodes
                    .iter_mut()
                    .zip(positions.into_iter().cycle())
                    .enumerate()
                {
                    node.x = x + ((index / 10) % 3) as f32 * 2090.;
                    node.y = y + (index / 30) as f32 * 800.;
                }
                cx.notify();
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("home");
            let map = cx.debug_bounds("mini-map").expect("map");
            let (board, viewport) = view.read_with(cx, |view, _| {
                let canvas = view.builder.as_ref().expect("canvas");
                (canvas.board_bounds.size, canvas.viewport)
            });
            panel.read_with(cx, |panel, _| {
                let graph = panel.builder.graph().expect("sample");
                let extent = graph_bounds(graph).expect("bounds");
                let visible = viewport.visible(board);
                assert!(
                    visible.contains(&extent.origin) && visible.contains(&extent.bottom_right())
                );
            });
            let count = cx.update(|window, cx| {
                let colors = [cx.theme().colors().text_accent, cx.theme().status().warning];
                window
                    .painted_quads()
                    .iter()
                    .filter(|quad| {
                        let marker = quad.bounds.map(|value| px(value.0 / window.scale_factor()));
                        map.contains(&marker.center())
                            && colors
                                .iter()
                                .any(|color| quad.background == gpui::Background::from(*color))
                    })
                    .count()
            });
            assert_eq!(count, expected, "{name}");
        }
    }

    #[gpui::test]
    fn native_builder_shortcuts(cx: &mut gpui::TestAppContext) {
        let (_root, panel, view, cx) = native_fixture(cx);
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
        use std::{fs, os::unix::fs::PermissionsExt};
        use tokio::process::Command;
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
            let mut command = Command::new("git");
            command
                .current_dir(&project)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(args);
            let status = cx
                .update(|cx| Tokio::spawn(cx, async move { command.status().await }))
                .await??;
            ensure!(status.success(), "Prepare fixture");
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
            let launch = panel.builder.launch(std::path::Path::new("."))?;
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
        let (view, window) =
            cx.add_window_view(|window, cx| WorkflowView::new_builder(&panel, window, cx));
        let active = std::rc::Rc::new(std::cell::RefCell::new(HashSet::new()));
        let _observation = window.update(|_, cx| {
            let active = active.clone();
            let panel = panel.clone();
            cx.observe(&view, move |view, cx| {
                let Some(canvas) = &view.read(cx).builder else {
                    return;
                };
                if let Some(graph) = &panel.read(cx).builder.document {
                    for node in &graph.nodes {
                        if canvas.activity.status(&node.id) == Some(Status::Active) {
                            active.borrow_mut().insert(node.id.clone());
                        }
                    }
                }
            })
        });
        let (launch, scope, task) = window.update(|window, cx| {
            panel.update(cx, |panel, cx| -> Result<_> {
                let connection = client.clone();
                panel.launch_builder_with(
                    move |approved| async move {
                        let run = approved.submit(&connection).await?;
                        Ok((connection, run))
                    },
                    window,
                    cx,
                )?;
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
        window.run_until_parked();
        view.read_with(window, |view, _| {
            let canvas = view.builder.as_ref().expect("canvas");
            for node in &launch.revision.nodes {
                assert!(active.borrow().contains(&node.id));
                assert_eq!(canvas.activity.status(&node.id), Some(Status::Completed));
            }
        });
        let run = window
            .update(|_, cx| {
                let client = client.clone();
                let launch = launch.clone();
                Tokio::spawn_result(cx, async move { client.submit(launch).await })
            })
            .await?;
        panel.update(window, |panel, cx| {
            panel.observe_run(client.clone(), run, &launch, cx)
        });
        window
            .condition(&panel, |panel, _| panel.builder.run.threads.terminal)
            .await;
        let actor = launch.revision.nodes.first().context("agent")?.id.clone();
        let preview = panel.update(window, |panel, cx| -> Result<_> {
            let id = panel
                .builder
                .run
                .threads
                .outputs(&actor)
                .find(|output| output.port == "output")
                .context("response")?
                .id;
            panel.preview_output(id, cx)?;
            panel
                .builder
                .run
                .threads
                .preview_task
                .take()
                .context("preview task")
        })?;
        preview.await;
        panel.update(window, |panel, _| {
            assert_eq!(
                panel.builder.run.threads.conversation(&actor).suggestion(),
                Some("finished")
            );
            assert_eq!(panel.builder.document.as_ref(), Some(&saved));
        });
        // Model the last reply being lost after the daemon committed it.
        let recovery = panel.update(window, |panel, cx| -> Result<_> {
            let controls = &mut panel.builder.run;
            let monitor = controls.monitor.as_mut().context("monitor")?;
            assert!(matches!(
                monitor.latest.events.last(),
                Some(RunEvent::Succeeded { .. })
            ));
            monitor.latest.events.clear();
            monitor.finished = Some(Status::Waiting);
            controls.active = Some((
                ApprovedRun::new(launch.clone(), project.clone(), Some(provider))?,
                CancellationToken::new(),
            ));
            let client = client.clone();
            panel.stop_builder_with(move |_| async move { Ok(client) }, cx)?;
            panel.builder.run.task.take().context("recovery")
        })?;
        recovery.await;
        window.run_until_parked();
        view.read_with(window, |view, _| {
            let canvas = view.builder.as_ref().expect("canvas");
            for node in &launch.revision.nodes {
                assert_eq!(
                    canvas.activity.status(&node.id),
                    Some(Status::Completed),
                    "recovered {}",
                    node.label
                );
            }
        });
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
        view.update_in(window, |view, window, cx| -> Result<()> {
            let canvas = view.builder.as_mut().context("canvas")?;
            canvas.action(ActionKind::Threads, window, cx)?;
            canvas.action(ActionKind::Thread(threads::Action::Repair), window, cx)
        })?;
        window.run_until_parked();
        let (_, summary) = window.pending_prompt().context("Repair confirmation")?;
        assert!(summary.contains(&format!("Fork checkpoint {run}")));
        for node in &saved.nodes {
            assert!(summary.contains(&node.id));
        }
        window.simulate_prompt_answer("Cancel");
        window
            .condition(&panel, |panel, _| panel.builder.run.active.is_none())
            .await;
        assert_eq!(
            panel.read_with(window, |panel, _| panel.builder.document.clone()),
            Some(saved.clone())
        );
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
            assert!(panel.builder.launch(std::path::Path::new(".")).is_err());
            assert!(panel.builder.edit(panel.builder.nudge(16., 0.)?).is_err());
            Ok(())
        })
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn viewport_roundtrip_loop_limit() -> Result<()> {
        use workflow_core::{ConditionOperator, NodeKind, WorkflowEdge, WorkflowNode};
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("input.txt"), "hello")?;
        let mut state = fixture(root.path())?;
        state.saved = state.document.clone();
        let mut launch = state.launch(std::path::Path::new("."))?;
        let mut graph = WorkflowGraph {
            id: Uuid::new_v4(),
            name: "Loop".into(),
            description: String::new(),
            cwd: None,
            nodes: ["body", "gate", "exit"]
                .into_iter()
                .map(|id| WorkflowNode {
                    id: id.into(),
                    label: id.into(),
                    x: 0.,
                    y: 0.,
                    kind: if id == "gate" {
                        NodeKind::ConditionLoop {
                            operator: ConditionOperator::Always,
                            pattern: String::new(),
                            max_iterations: 1,
                        }
                    } else {
                        NodeKind::ContextFile {
                            path: "input.txt".into(),
                        }
                    },
                })
                .collect(),
            edges: [
                ("body", "gate", EdgeBranch::Always),
                ("gate", "body", EdgeBranch::OnTrue),
                ("gate", "exit", EdgeBranch::OnFalse),
            ]
            .into_iter()
            .map(|(from, to, branch)| WorkflowEdge {
                id: to.into(),
                from: from.into(),
                to: to.into(),
                branch,
            })
            .collect(),
        }
        .to_v2(launch.revision.profile)?;
        graph.workspace = launch.revision.workspace;
        let exit = graph.edges.last().context("exit")?.clone();
        let repeat = graph
            .edges
            .iter()
            .find(|edge| edge.branch == EdgeBranch::OnTrue)
            .context("repeat")?
            .clone();
        launch.revision = graph;
        let path = root.path().join("runtime");
        let client = client::Coordinator::new(&path, launch.revision.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let approved = ApprovedRun::new(launch, root.path().to_owned(), None)?;
        let mut activity = Activity::default();
        let mut packets = Vec::new();
        let report = approved
            .execute(client.clone(), CancellationToken::new(), |delta| {
                activity.apply_event_batch(&delta.events);
                if let Some((id, node)) = delta.dispatch {
                    activity.dispatch(id, node.clone());
                    packets.push((
                        node,
                        activity.packets(&repeat, false),
                        activity.packets(&exit, false),
                    ));
                }
            })
            .await?;
        let events = client.events(report.run, 0).await?;
        server.abort();
        assert_eq!(report.status, workflow_core::RunStatus::Succeeded);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    RunEvent::Succeeded {
                        condition: Some(true),
                        ..
                    }
                ))
                .count(),
            2
        );
        assert_eq!(
            packets,
            vec![
                ("body".into(), 0, 0),
                ("gate".into(), 0, 0),
                ("body".into(), 1, 0),
                ("gate".into(), 0, 0),
                ("exit".into(), 0, 1)
            ]
        );
        Ok(())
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
        let launch = state.launch(std::path::Path::new("."))?;
        std::fs::write(root.path().join("AGENTS.md"), "  hello   \n  world  ")?;
        let path = root.path().join("runtime");
        let client = crate::client::Coordinator::new(&path, launch.revision.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let approved = crate::client::ApprovedRun::new(launch, root.path().to_owned(), None)?;
        let report = approved
            .execute(
                client.clone(),
                agent_harness::CancellationToken::new(),
                |_| {},
            )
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

    #[cfg(unix)]
    #[gpui::test]
    fn adapter_contract_node_credentials(cx: &mut gpui::TestAppContext) {
        let (root, panel, view, cx) = native_fixture(cx);
        let provider = ProviderRef {
            profile: Uuid::new_v4(),
            harness: agent_harness::HarnessId::ClaudeCode,
            endpoint: Uuid::new_v4(),
            credential: Uuid::new_v4(),
        };
        panel.update(cx, |panel, cx| {
            let state = &mut panel.builder;
            state.document = None;
            state.start("Adapters", &["n8n".into()]).expect("palette");
            state.provider = Some(provider);
            cx.notify();
        });
        cx.simulate_keystrokes("w");
        let endpoint = Uuid::new_v4();
        let credential = Uuid::new_v4();
        view.update_in(cx, |view, window, cx| {
            let fields = view
                .builder
                .as_ref()
                .and_then(|canvas| canvas.settings.as_ref())
                .expect("settings");
            assert!(fields.endpoint.read(cx).text(cx).is_empty());
            assert!(fields.credential.read(cx).text(cx).is_empty());
            fields.endpoint.update(cx, |editor, cx| {
                editor.set_text(endpoint.to_string(), window, cx)
            });
            fields.credential.update(cx, |editor, cx| {
                editor.set_text(credential.to_string(), window, cx)
            });
        });
        cx.simulate_keystrokes("ctrl-enter");
        panel.update(cx, |panel, _| {
            let state = &mut panel.builder;
            assert!(state.provider == Some(provider));
            state.saved = state.document.clone();
            let approved = ApprovedRun::new(
                state.launch(std::path::Path::new(".")).expect("launch"),
                root.path().into(),
                state.provider,
            )
            .expect("approved");
            let grant = approved
                .grant(
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                    &state.selected().expect("node").id,
                )
                .expect("grant");
            assert_eq!(grant.endpoint, Some(endpoint));
            assert_eq!(grant.credential, Some(credential));
        });
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adapter_contract_document_bucket_to_native_worker() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.document = None;
        state.start("Inputs", &["document".into(), "context-bucket".into()])?;
        let graph = state.document.as_mut().context("draft")?;
        let source = graph.nodes.first_mut().context("document")?;
        source.configuration["path"] = "notes.md".into();
        let source_id = source.id.clone();
        let bucket = graph.nodes.last_mut().context("bucket")?;
        assert!(
            crate::templates::bind_context(bucket, "summarize".into(), "Bearer fake-only".into())
                .is_err()
        );
        crate::templates::bind_context(bucket, "summarize".into(), "earlier question".into())?;
        bucket.bindings.insert(
            "prior".into(),
            Binding::Output {
                source: Endpoint {
                    node: source_id.clone(),
                    port: "output".into(),
                },
                revision: graph.revision,
            },
        );
        crate::graph::save_builder(root.path(), None, graph)?;
        state.saved = Some(graph.clone());
        let launch = state.launch(std::path::Path::new("."))?;
        std::fs::write(root.path().join("notes.md"), "notes")?;
        let path = root.path().join("runtime");
        let client = client::Coordinator::new(&path, launch.revision.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let approved = ApprovedRun::new(launch, root.path().to_owned(), None)?;
        let report = approved
            .execute(client.clone(), CancellationToken::new(), |_| {})
            .await?;
        assert_eq!(report.status, workflow_core::RunStatus::Succeeded);
        let events = client.events(report.run, 0).await?;
        let Some(RunEvent::Succeeded { outputs, .. }) = events.last() else {
            anyhow::bail!("output")
        };
        let artifacts = client.artifacts(approved.scope)?;
        let output = artifacts
            .lookup(outputs.first().context("bucket output")?.id)
            .await?;
        let context: serde_json::Value =
            serde_json::from_slice(&artifacts.read(&output, 4096).await?)?;
        assert_eq!(context["inputs"][0]["source"], source_id);
        assert_eq!(context["inputs"][0]["binding"], "prior");
        assert_eq!(context["inputs"][1]["source"], source_id);
        assert_eq!(context["inputs"][0]["text"], "notes");
        assert_eq!(context["task"], "summarize");
        assert_eq!(context["thread"], "earlier question");
        assert_eq!(context["iteration"], serde_json::json!({}));
        server.abort();
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn floci_boundary_native_parallel_join_and_review() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.document = None;
        let nodes = state
            .package
            .as_ref()
            .context("installed")?
            .configuration
            .templates
            .iter()
            .find(|template| template.id == "fullstack")
            .context("recipe")?
            .nodes
            .clone();
        state.start("Fullstack", &nodes)?;
        let graph = state.document.as_mut().context("draft")?;
        let scope = workflow_runtime::artifacts::Scope {
            profile: graph.profile,
            workspace: graph.workspace.context("workspace")?,
        };
        for node in &mut graph.nodes {
            if external(node) {
                node.configuration = serde_json::json!({"type":node.node_type,"scope":scope,"endpoint":Uuid::new_v4(),"credential":null});
            }
        }
        let join = graph
            .nodes
            .iter()
            .find(|node| node.node_type == "dev-tests")
            .context("join")?;
        assert_eq!(
            graph
                .edges
                .iter()
                .filter(|edge| edge.to.node == join.id)
                .count(),
            3
        );
        assert!(
            graph
                .nodes
                .iter()
                .any(|node| node.node_type == "aws-deploy"
                    && node.policy == ExecutionPolicy::Approval)
        );
        state.saved = Some(graph.clone());
        let approved = ApprovedRun::new(
            state.launch(std::path::Path::new("."))?,
            root.path().to_owned(),
            None,
        )?;
        let path = root.path().join("runtime");
        let client = client::Coordinator::new(&path, scope.profile)?;
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let run = approved.submit(&client).await?;
        assert_eq!(client.pending(run).await?.len(), 3);
        client.cancel(run).await?;
        server.abort();
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn comfy_recovery_native_recipe() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut state = fixture(root.path())?;
        state.document = None;
        let nodes = state
            .package
            .as_ref()
            .context("installed")?
            .configuration
            .templates
            .iter()
            .find(|template| template.id == "youtube")
            .context("recipe")?
            .nodes
            .clone();
        state.start("YouTube", &nodes)?;
        let graph = state.document.as_mut().context("draft")?;
        let scope = workflow_runtime::artifacts::Scope {
            profile: graph.profile,
            workspace: graph.workspace.context("workspace")?,
        };
        for node in &mut graph.nodes {
            if external(node) {
                node.configuration = serde_json::json!({"type":node.node_type,"scope":scope,"endpoint":Uuid::new_v4(),"credential":null});
            } else if matches!(node.node_type.as_str(), "document" | "music" | "voiceover") {
                node.configuration["path"] = node.node_type.clone().into();
            }
        }
        let render = graph
            .nodes
            .iter()
            .find(|node| node.node_type == "render")
            .context("render")?;
        assert_eq!(
            graph
                .edges
                .iter()
                .filter(|edge| edge.to.node == render.id)
                .count(),
            3
        );
        assert!(graph.nodes.iter().any(|node| {
            node.node_type == "publish" && node.policy == ExecutionPolicy::Approval
        }));
        state.saved = Some(graph.clone());
        let launch = state.launch(std::path::Path::new("."))?;
        launch
            .revision
            .nodes
            .iter()
            .find(|node| {
                node.node_type == "harness_step" && node.policy == ExecutionPolicy::Approval
            })
            .context("approve the brief before scripting")?;
        let client = client::Coordinator::new(&root.path().join("runtime"), scope.profile)?;
        let path = root.path().join("runtime");
        let server = tokio::spawn(async move { workflow_runtime::coordinator::serve(&path).await });
        let provider = ProviderRef {
            profile: scope.profile,
            harness: agent_harness::HarnessId::ClaudeCode,
            endpoint: Uuid::new_v4(),
            credential: Uuid::new_v4(),
        };
        let approved = ApprovedRun::new(launch, root.path().to_owned(), Some(provider))?;
        let run = approved.submit(&client).await?;
        let pending = client.pending(run).await?;
        assert_eq!(pending.len(), 1);
        std::fs::write(root.path().join("document"), "fixture brief")?;
        let attempt = pending.first().context("brief")?;
        let grant = approved.grant(run, client.local_worker_id(), &attempt.node)?;
        client
            .dispatch_trusted(
                &grant,
                attempt.id,
                std::time::Duration::from_secs(10),
                CancellationToken::new(),
                None,
            )
            .await?;
        let review = client.supervision(run).await?;
        assert_eq!(review.waiting.len(), 1);
        assert!(client.pending(run).await?.is_empty());
        client.cancel(run).await?;
        server.abort();
        Ok(())
    }
}
