use super::*;
use agent_chat::NodeConversation;
use gpui_tokio::Tokio;
use std::{collections::HashMap, sync::Arc, time::Duration};
use workflow_runtime::{
    Coordinator, Launch,
    artifacts::Scope,
    store::{Gate, Supervision},
};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Pause,
    Start(Uuid),
    Approve(Uuid),
    Reject(Uuid),
    Preview(Uuid),
    Ask,
    Suggestion,
    Repair,
}

enum Preview {
    Video { id: Uuid, _file: tempfile::TempPath },
    Image(Arc<gpui::Image>),
    Text(String),
}

#[derive(Default)]
pub(super) struct Threads {
    connection: Option<(Coordinator, Uuid, Scope)>,
    watch: Option<gpui::Task<()>>,
    decision: Option<gpui::Task<()>>,
    pub(super) preview_task: Option<gpui::Task<()>>,
    preview: Option<(String, Preview)>,
    pub(super) state: Option<Supervision>,
    history: Vec<String>,
    events: Vec<RunEvent>,
    attempts: HashMap<Uuid, String>,
    conversations: HashMap<String, NodeConversation>,
    read_replies: HashSet<Uuid>,
    document: Option<Uuid>,
    pub(super) revision: u64,
    pub(super) terminal: bool,
    error: Option<String>,
}

async fn open_video(id: Uuid, bytes: &[u8], opener: &std::path::Path) -> Result<Preview> {
    let file = tempfile::Builder::new()
        .suffix(".mp4")
        .tempfile()?
        .into_temp_path();
    tokio::fs::write(&file, bytes).await?;
    let status = tokio::process::Command::new(opener)
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("Cannot launch the system video player")?;
    ensure!(
        status.success(),
        "The system could not open the video. Check the default MP4 player."
    );
    Ok(Preview::Video { id, _file: file })
}

impl Threads {
    fn previewed(&self, id: Uuid) -> bool {
        matches!(&self.preview,Some((_,Preview::Video{id:video,..})) if *video==id)
    }

    fn set_preview(&mut self, node: String, result: Result<Preview>) {
        self.preview = None;
        match result {
            Ok(preview) => {
                self.preview = Some((node, preview));
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Preview failed · {error}")),
        }
    }

    pub(super) fn conversation(&mut self, node: &str) -> &mut NodeConversation {
        self.conversations.entry(node.to_owned()).or_default()
    }

    pub(super) fn waiting(&self) -> &[Gate] {
        self.state
            .as_ref()
            .map(|state| state.waiting.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn paused(&self) -> bool {
        self.state.as_ref().is_some_and(|state| state.paused)
    }

    pub(super) fn outputs(&self, node: &str) -> impl Iterator<Item = &workflow_core::OutputRef> {
        self.events
            .iter()
            .filter_map(move |event| match event {
                RunEvent::Succeeded {
                    attempt, outputs, ..
                } if self
                    .attempts
                    .get(attempt)
                    .is_some_and(|source| source == node) =>
                {
                    Some(outputs)
                }
                _ => None,
            })
            .flatten()
    }
}

impl WorkflowPanel {
    pub(super) fn observe_run(
        &mut self,
        client: Coordinator,
        run: Uuid,
        launch: &Launch,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = launch.revision.workspace else {
            return;
        };
        let scope = Scope {
            profile: launch.revision.profile,
            workspace,
        };
        let key = launch.key;
        let threads = &mut self.builder.run.threads;
        if threads.document != Some(launch.revision.id)
            || threads
                .connection
                .as_ref()
                .is_some_and(|(_, _, old)| *old != scope)
        {
            *threads = Threads::default();
        }
        if threads
            .connection
            .as_ref()
            .is_none_or(|(_, old, _)| *old != run)
        {
            threads
                .history
                .push(format!("v{} · {run}", launch.revision.revision));
        }
        threads.document = Some(launch.revision.id);
        threads.revision = launch.revision.revision;
        threads.connection = Some((client.clone(), run, scope));
        threads.state = None;
        threads.error = None;
        threads.terminal = false;
        threads.preview = None;
        threads.preview_task = None;
        threads.decision = None;
        threads.events.clear();
        threads.attempts.clear();
        threads.watch = Some(cx.spawn(async move |this, cx| {
            let mut cursor = 0;
            loop {
                let client = client.clone();
                let result = Tokio::spawn_result(cx, async move {
                    let status = client.status(run).await?;
                    let state = client.supervision(run).await?;
                    // Lease expiry changes supervision without appending a journal event.
                    let (events, activity) = if state.sequence > cursor {
                        let mut events = client.events(run, cursor).await?;
                        events.truncate(usize::try_from(state.sequence - cursor)?);
                        (events, client.activity(run).await?)
                    } else {
                        (Vec::new(), Vec::new())
                    };
                    Ok((status, state, events, activity))
                })
                .await;
                let keep = this.update(cx, |panel, cx| {
                    let controls = &mut panel.builder.run;
                    let threads = &mut controls.threads;
                    if threads
                        .connection
                        .as_ref()
                        .is_none_or(|(_, id, _)| *id != run)
                    {
                        return false;
                    }
                    match result {
                        Ok((status, state, events, activity)) => {
                            if status.is_none()
                                && events.is_empty()
                                && threads.state.as_ref() == Some(&state)
                            {
                                return true;
                            }
                            cx.notify();
                            cursor += events.len() as u64;
                            threads.error = None;
                            for gate in &state.waiting {
                                threads
                                    .attempts
                                    .insert(gate.intent.attempt, gate.node.clone());
                                if let Some(monitor) = &mut controls.monitor
                                    && monitor.key == key
                                    && monitor.finished.is_none()
                                {
                                    monitor
                                        .previous
                                        .waiting(gate.intent.attempt, gate.node.clone());
                                    monitor.sequence += 1;
                                }
                            }
                            threads
                                .attempts
                                .extend(activity.into_iter().map(|(id, node, _)| (id, node)));
                            if threads
                                .state
                                .as_ref()
                                .is_none_or(|old| old.sequence <= state.sequence)
                            {
                                threads.state = Some(state);
                            }
                            threads.events.extend(events);
                            if let Some(status) = status {
                                threads.terminal = true;
                                if let Some(line) = threads.history.last_mut() {
                                    line.push_str(&format!(" · {status:?}"));
                                }
                            }
                            !threads.terminal
                        }
                        Err(error) => {
                            threads.error = Some(format!("Cannot refresh Threads · {error}"));
                            cx.notify();
                            true
                        }
                    }
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
            }
        }));
        cx.notify();
    }

    pub(super) fn decide(&mut self, decision: Decision, cx: &mut Context<Self>) -> Result<()> {
        let threads = &mut self.builder.run.threads;
        ensure!(threads.decision.is_none(), "Decision in progress");
        let (client, run, _) = threads.connection.clone().context("Reconnect this run")?;
        let sequence = threads
            .state
            .as_ref()
            .context("Waiting for checkpoint")?
            .sequence;
        let task = Tokio::spawn_result(cx, async move {
            client.decide(run, sequence, decision).await?;
            client.supervision(run).await
        });
        threads.decision = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                let threads = &mut panel.builder.run.threads;
                threads.decision = None;
                match result {
                    Ok(state) => {
                        if threads
                            .state
                            .as_ref()
                            .is_none_or(|old| old.sequence <= state.sequence)
                        {
                            threads.state = Some(state);
                        }
                        threads.error = None;
                    }
                    Err(error) => threads.error = Some(format!("Decision failed · {error}")),
                }
                cx.notify();
            }) {
                log::debug!("Closed workflow: {error}");
            }
        }));
        Ok(())
    }

    pub(super) fn preview_output(&mut self, id: Uuid, cx: &mut Context<Self>) -> Result<()> {
        let node = self.builder.selected()?.clone();
        let threads = &mut self.builder.run.threads;
        ensure!(
            threads.outputs(&node.id).any(|output| output.id == id),
            "Choose a current output"
        );
        let (client, run, scope) = threads.connection.clone().context("Reconnect this run")?;
        let task = Tokio::spawn_result(cx, async move {
            let (media_type, bytes) = client.preview(scope, run, id).await?;
            if media_type == "video/mp4" {
                let opener = if cfg!(target_os = "macos") {
                    "/usr/bin/open"
                } else {
                    "/usr/bin/xdg-open"
                };
                return open_video(id, &bytes, std::path::Path::new(opener)).await;
            }
            let image = match media_type.as_str() {
                "image/png" => Some(gpui::ImageFormat::Png),
                "image/jpeg" => Some(gpui::ImageFormat::Jpeg),
                "image/webp" => Some(gpui::ImageFormat::Webp),
                "image/gif" => Some(gpui::ImageFormat::Gif),
                _ => None,
            };
            if let Some(format) = image {
                Ok(Preview::Image(Arc::new(gpui::Image::from_bytes(
                    format, bytes,
                ))))
            } else {
                Ok(Preview::Text(
                    String::from_utf8(bytes).context("No preview for this media type")?,
                ))
            }
        });
        threads.preview = None;
        threads.preview_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                let threads = &mut panel.builder.run.threads;
                if let Ok(Preview::Text(text)) = &result
                    && node.configuration["type"] == "harness_step"
                    && threads
                        .outputs(&node.id)
                        .any(|output| output.id == id && output.port == "output")
                    && threads.read_replies.insert(id)
                {
                    threads.conversation(&node.id).reply(text);
                }
                threads.set_preview(node.id, result);
                cx.notify();
            }) {
                log::debug!("Closed workflow: {error}");
            }
        }));
        Ok(())
    }
}

impl BuilderCanvas {
    pub(super) fn thread_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<WorkflowView>,
    ) -> Result<()> {
        let input = self.thread_input.as_ref().context("Open Threads")?.clone();
        let message = input.read(cx).text(cx);
        self.change(cx, |panel, cx| {
            let state = &mut panel.builder;
            state.editable()?;
            let threads = &state.run.threads;
            ensure!(
                threads.document == Some(state.graph()?.id),
                "Choose the run's workflow"
            );
            let decision = match action {
                Action::Pause => {
                    if threads.paused() {
                        Decision::Resume
                    } else {
                        Decision::Pause
                    }
                }
                Action::Start(id) => Decision::Start(id),
                Action::Approve(id) => {
                    let gate = threads
                        .waiting()
                        .iter()
                        .find(|gate| gate.intent.attempt == id)
                        .context("Review the latest gate")?;
                    if let Some(required) = gate.preview {
                        ensure!(
                            threads.previewed(required),
                            "Preview the Render output before approving this simulated upload"
                        );
                    }
                    Decision::Approve(gate.intent.clone())
                }
                Action::Reject(id) => Decision::Reject(id),
                Action::Preview(id) => return panel.preview_output(id, cx),
                Action::Ask | Action::Suggestion => {
                    let node = state.selected()?.clone();
                    ensure!(
                        node.configuration["type"] == "harness_step",
                        "Select an agent"
                    );
                    let mut chat = state.run.threads.conversation(&node.id).clone();
                    let prompt = if matches!(action, Action::Ask) {
                        ensure!(!message.trim().is_empty(), "Enter a message");
                        let draft = node.configuration["prompt"]
                            .as_str()
                            .context("Missing agent prompt")?;
                        chat.follow_up(draft, &message)
                    } else {
                        chat.suggestion()
                            .context("Preview an agent response")?
                            .to_owned()
                    };
                    let mut revised = node.clone();
                    revised.configuration["prompt"] = prompt.into();
                    crate::templates::Template::from_node(&revised)?.validate()?;
                    *state.run.threads.conversation(&node.id) = chat;
                    state.checkpoint();
                    *state
                        .document
                        .as_mut()
                        .context("No workflow")?
                        .nodes
                        .iter_mut()
                        .find(|candidate| candidate.id == node.id)
                        .context("Missing agent")? = revised;
                    return Ok(());
                }
                Action::Repair => {
                    ensure!(
                        threads.terminal && state.run.active.is_none(),
                        "Finish or cancel the current run"
                    );
                    ensure!(
                        state.graph()?.coordinator == CoordinatorRef::Local,
                        "Focused repair requires a local checkpoint"
                    );
                    let parent = threads.connection.as_ref().context("Reconnect this run")?.1;
                    let node = Uuid::parse_str(&state.selected()?.id)?;
                    return panel.launch_scoped(
                        ApprovedRun::connect_and_submit,
                        Some(Repair { parent, node }),
                        window,
                        cx,
                    );
                }
            };
            panel.decide(decision, cx)
        })?;
        if matches!(action, Action::Ask) {
            input.update(cx, |input, cx| input.set_text("", window, cx));
        }
        Ok(())
    }

    pub(super) fn thread_drawer(
        &self,
        state: &BuilderState,
        input: &Entity<Editor>,
        cx: &Context<WorkflowView>,
    ) -> AnyElement {
        let threads = &state.run.threads;
        let button =
            |id: String, title: String, action| control(id, title, ActionKind::Thread(action), cx);
        let mut drawer = v_flex()
            .id("workflow-threads")
            .debug_selector(|| "workflow-threads".into())
            .h_full()
            .overflow_y_scroll()
            .w(px(330.))
            .p_3()
            .gap_2()
            .bg(cx.theme().colors().panel_background)
            .child("Threads");
        if threads.document != state.document.as_ref().map(|graph| graph.id) {
            return drawer
                .child("Run this workflow to start a thread")
                .into_any_element();
        }
        drawer = drawer.children(
            threads
                .history
                .iter()
                .rev()
                .map(|line| div().child(line.clone())),
        );
        if let Some(error) = &threads.error {
            drawer = drawer.child(Typography::new(error.clone()).color(Color::Error));
        }
        if let Some(state) = &threads.state {
            for prompt in &state.prompts {
                let status = if threads.terminal {
                    "Cancellation unconfirmed. Check the server queue".to_string()
                } else if let Some((value, max)) = prompt.progress {
                    format!("{value} / {max}")
                } else {
                    "Waiting for history".to_string()
                };
                let identity = if prompt.awaiting_id {
                    "pending client"
                } else {
                    "prompt"
                };
                drawer = drawer.child(format!(
                    "ComfyUI {} · {identity} {} · {status}",
                    prompt.endpoint, prompt.id
                ));
            }
        }
        if threads.state.as_ref().is_some_and(|state| state.uncertain) {
            drawer = drawer.child(
                Typography::new("Outcome unknown · verify the last write").color(Color::Error),
            );
        }
        if !threads.terminal {
            drawer = drawer.child(button(
                "pause".into(),
                if threads.paused() { "Resume" } else { "Pause" }.into(),
                Action::Pause,
            ));
            for gate in threads.waiting() {
                let intent = &gate.intent;
                let id = intent.attempt;
                let label = state
                    .document
                    .as_ref()
                    .and_then(|graph| graph.nodes.iter().find(|node| node.id == gate.node))
                    .map(|node| node.label.clone())
                    .unwrap_or_else(|| gate.node.clone());
                drawer = drawer.child(format!("{label} · Waiting"));
                if gate.policy == ExecutionPolicy::Manual {
                    drawer = drawer.child(button(
                        format!("start-{id}"),
                        "Start".into(),
                        Action::Start(id),
                    ));
                } else {
                    let digest = intent
                        .digest
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>();
                    drawer = drawer
                        .child(format!(
                            "Profile {} · v{}\n{}\nAttempt {id}\nSHA-256 {digest}",
                            intent.profile, intent.revision, intent.target
                        ))
                        .child(
                            h_flex()
                                .when_else(
                                    gate.preview.is_none_or(|video| threads.previewed(video)),
                                    |row| {
                                        row.child(button(
                                            format!("approve-{id}"),
                                            "Approve".into(),
                                            Action::Approve(id),
                                        ))
                                    },
                                    |row| row.child("Preview Render to approve"),
                                )
                                .child(button(
                                    format!("reject-{id}"),
                                    "Reject".into(),
                                    Action::Reject(id),
                                )),
                        );
                }
            }
        }
        let Ok(node) = state.selected() else {
            return drawer
                .child("Select a node to inspect its thread")
                .into_any_element();
        };
        drawer = drawer.child(node.label.clone());
        for event in threads.events.iter().rev().take(60) {
            let (id, label) = match event {
                RunEvent::Succeeded { attempt, .. } => (*attempt, "Completed"),
                RunEvent::Failed(id) => (*id, "Failed"),
                RunEvent::Retry(id) => (*id, "Retry"),
                RunEvent::Reject(id) => (*id, "Rejected"),
                RunEvent::StartNode(id) => (*id, "Manual start"),
                RunEvent::Approve(id) => (*id, "Approved"),
                _ => continue,
            };
            if threads.attempts.get(&id) == Some(&node.id) {
                drawer = drawer.child(format!("{label} · {id}"));
            }
        }
        for output in threads.outputs(&node.id) {
            drawer = drawer.child(button(
                format!("preview-{}", output.id),
                format!("Preview {} · v{}", output.port, output.revision),
                Action::Preview(output.id),
            ));
        }
        if let Some((source, preview)) = &threads.preview
            && *source == node.id
        {
            drawer = match preview {
                Preview::Video { id, .. } => {
                    drawer.child(format!("Opened video {id} in the system player"))
                }
                Preview::Text(text) => drawer.child(text.clone()),
                Preview::Image(image) => {
                    drawer.child(gpui::img(image.clone()).w_full().h(px(190.)))
                }
            };
        }
        if node.configuration["type"] == "harness_step" {
            if let Some(chat) = threads.conversations.get(&node.id) {
                drawer = drawer.child(chat.transcript());
                if chat.suggestion().is_some() {
                    drawer = drawer.child(button(
                        "suggestion".into(),
                        "Use reply as draft prompt".into(),
                        Action::Suggestion,
                    ));
                }
            }
            drawer = drawer
                .child("Message · save and run to send")
                .child(div().h(px(32.)).child(input.clone()))
                .child(button(
                    "ask".into(),
                    "Add to draft prompt".into(),
                    Action::Ask,
                ));
        }
        if threads.terminal {
            drawer = drawer.child(button(
                "repair".into(),
                "Preview repair".into(),
                Action::Repair,
            ));
        }
        drawer.into_any_element()
    }
}

#[tokio::test]
async fn comfy_recovery_video_launch_failure_blocks_approval() -> Result<()> {
    let id = Uuid::new_v4();
    let mut threads = Threads::default();
    for (program, expected) in [
        ("/usr/bin/true", true),
        ("/usr/bin/false", false),
        ("/missing/player", false),
    ] {
        let result = open_video(id, b"movie", std::path::Path::new(program)).await;
        threads.set_preview("render".into(), result);
        assert_eq!(threads.previewed(id), expected);
        assert_eq!(threads.error.is_some(), !expected);
        assert!(!threads.previewed(Uuid::new_v4()));
    }
    Ok(())
}

#[cfg(test)]
mod workflow_journeys {
    use super::*;
    use workflow_runtime::{
        journeys::{Providers, server_files},
        remote::coordinator_ownership::Fixture,
    };

    #[gpui::test]
    async fn youtube(cx: &mut gpui::TestAppContext) {
        exercise("youtube", cx).await.expect("YouTube");
    }

    #[gpui::test]
    #[ignore = "requires Docker with pinned Floci and Bun images"]
    async fn fullstack(cx: &mut gpui::TestAppContext) {
        exercise("fullstack", cx).await.expect("Fullstack");
    }

    async fn wait_for_gate(
        client: Coordinator,
        run: Uuid,
        expected: String,
        server: Option<Arc<Fixture>>,
    ) -> Result<Gate> {
        tokio::time::timeout(Duration::from_secs(45), async {
            loop {
                let state = client.supervision(run).await?;
                if let Some(gate) = state.waiting.into_iter().find(|gate| gate.node == expected) {
                    return Ok(gate);
                }
                ensure!(
                    client.status(run).await?.is_none(),
                    "run ended before {expected}: {:?}",
                    client.failure(run).await?
                );
                if let Some(worker) = &server {
                    worker.poll(false).await?;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await?
    }

    async fn exercise(domain: &'static str, cx: &mut gpui::TestAppContext) -> Result<()> {
        cx.executor().allow_parking();
        let (root, panel, view, window) = builder_canvas::native_fixture(cx);
        builder_canvas::install_builder(window).await?;
        let path = root.path().to_owned();
        let (providers, server) = window
            .update(|_, cx| {
                Tokio::spawn_result(cx, async move {
                    let server = Fixture::start().await?;
                    let graph = &server.launch.revision;
                    let scope = Scope {
                        profile: graph.profile,
                        workspace: graph.workspace.context("workspace")?,
                    };
                    Ok((Providers::start(&path, domain, scope).await?, server))
                })
            })
            .await?;
        let mut library = TemplateStore::bind(
            root.path(),
            &providers.project(),
            if domain == "youtube" {
                Profile::Personal
            } else {
                Profile::Company
            },
        )?;
        library.profile = providers.scope.profile;
        library.workspace = providers.scope.workspace;
        let original = panel.update(window, |panel, cx| -> Result<_> {
            panel.project_root = Some(providers.project());
            let package = ExtensionStore::global(cx)
                .read(cx)
                .workflow_contribution()
                .context("installed package")?;
            let recipe = package
                .configuration
                .templates
                .iter()
                .find(|template| template.id == domain)
                .context("template")?
                .nodes
                .clone();
            let state = &mut panel.builder;
            state.package = Some(package);
            state.library = Some(library);
            state.provider = (domain == "youtube").then_some(providers.provider);
            state.document = None;
            state.start(domain, &recipe)?;
            providers.configure(state.document.as_mut().context("draft")?)?;
            state.saved = state.document.clone();
            cx.notify();
            state.launch()
        })?;
        let launch =
            |window: &mut gpui::VisualTestContext, client: Coordinator, repair: Option<Repair>| {
                window.update(|window, cx| {
                    panel.update(cx, |panel, cx| -> Result<_> {
                        panel.launch_scoped(
                            move |approved| async move {
                                let run = approved.submit(&client).await?;
                                Ok((client, run))
                            },
                            repair,
                            window,
                            cx,
                        )?;
                        panel.builder.run.task.take().context("launch")
                    })
                })
            };
        let server = Arc::new(server);
        window.run_until_parked();
        view.update_in(window, |view, window, cx| {
            view.builder
                .as_mut()
                .context("canvas")?
                .action(ActionKind::Threads, window, cx)
        })?;
        let decide = |window: &mut gpui::VisualTestContext, action| {
            view.update_in(window, |view, window, cx| {
                view.builder.as_mut().context("canvas")?.action(
                    ActionKind::Thread(action),
                    window,
                    cx,
                )
            })
        };
        let mut previous: Option<Uuid> = None;
        let branch = if domain == "youtube" {
            "comfyui"
        } else {
            "backend"
        };
        let node = |kind: &str| {
            original
                .revision
                .nodes
                .iter()
                .find(|node| node.node_type == kind)
                .context("stage")
        };
        enum Scenario {
            Local,
            Repair,
            ServerFiles,
        }
        for placement in [Scenario::Local, Scenario::Repair, Scenario::ServerFiles] {
            let remote = matches!(placement, Scenario::ServerFiles);
            let repairing = matches!(placement, Scenario::Repair);
            let client = if remote {
                server.client.clone()
            } else {
                providers.client.clone()
            };
            let task = if remote {
                panel.update(window, |panel, _| -> Result<()> {
                    let state = &mut panel.builder;
                    let graph = state.document.as_mut().context("document")?;
                    graph.coordinator = server.launch.owner.clone();
                    for node in &mut graph.nodes {
                        node.worker = server
                            .launch
                            .revision
                            .nodes
                            .first()
                            .context("worker")?
                            .worker;
                    }
                    state.saved = Some(graph.clone());
                    Ok(())
                })?;
                launch(window, client.clone(), None)?.await;
                panel.read_with(window, |panel, _| -> Result<()> {
                    let controls = &panel.builder.run;
                    ensure!(
                        controls.active.is_none()
                            && controls.message.contains("Server supports file"),
                        "{}",
                        controls.message
                    );
                    Ok(())
                })?;
                let files = server_files(&server, original.clone())?;
                panel.update(window, |panel, _| -> Result<()> {
                    panel.project_root = Some(
                        files
                            .revision
                            .cwd
                            .as_deref()
                            .context("remote files")?
                            .into(),
                    );
                    panel.builder.document = Some(files.revision.clone());
                    panel.builder.saved = panel.builder.document.clone();
                    Ok(())
                })?;
                let task = launch(window, client.clone(), None)?;
                window
                    .condition(&panel, |panel, _| {
                        panel.builder.run.message == "Review file transfer"
                            || panel.builder.run.active.is_none()
                    })
                    .await;
                window.simulate_prompt_answer("Transfer and run");
                task
            } else {
                let repair = if repairing {
                    Some(Repair {
                        parent: previous.context("parent")?,
                        node: Uuid::parse_str(&node(branch)?.id)?,
                    })
                } else {
                    None
                };
                let task = launch(window, providers.client.clone(), repair)?;
                if repairing {
                    let (_, summary) = window.pending_prompt().context("repair confirmation")?;
                    let selected = node(branch)?;
                    ensure!(
                        summary.contains(&format!("• {} · {}", selected.label, selected.id)),
                        "missing selected branch"
                    );
                }
                window.simulate_prompt_answer("Grant and run");
                task
            };
            window
                .condition(&panel, |panel, _| {
                    panel
                        .builder
                        .run
                        .threads
                        .connection
                        .as_ref()
                        .is_some_and(|(_, run, scope)| {
                            *scope == providers.scope && Some(*run) != previous
                        })
                        && panel.builder.run.threads.document == Some(original.revision.id)
                        && !panel.builder.run.threads.terminal
                        || panel.builder.run.active.is_none()
                })
                .await;
            let (run, approved) = panel.read_with(window, |panel, _| -> Result<_> {
                let controls = &panel.builder.run;
                let approved = controls
                    .active
                    .as_ref()
                    .with_context(|| controls.message.clone())?
                    .0
                    .clone();
                Ok((
                    controls.threads.connection.as_ref().context("run")?.1,
                    approved,
                ))
            })?;
            previous = Some(run);
            for stage in if domain == "youtube" && !repairing {
                &["harness_step", "publish"][..]
            } else if domain == "youtube" {
                &["publish"][..]
            } else {
                &["aws-deploy"][..]
            } {
                let expected = node(stage)?.id.clone();
                let gate = window
                    .update(|_, cx| {
                        Tokio::spawn_result(
                            cx,
                            wait_for_gate(
                                client.clone(),
                                run,
                                expected,
                                remote.then(|| server.clone()),
                            ),
                        )
                    })
                    .await?;
                panel.update(window, |panel, cx| {
                    panel.builder.selected = Some(gate.node.clone());
                    panel.observe_run(client.clone(), run, &approved.launch, cx)
                });
                window
                    .condition(&panel, |panel, _| {
                        panel.builder.run.threads.waiting() == std::slice::from_ref(&gate)
                    })
                    .await;
                window.run_until_parked();
                assert!(
                    window.debug_bounds("workflow-threads").is_some(),
                    "{domain} {stage} remote={remote}"
                );
                if *stage == "harness_step" {
                    decide(window, Action::Approve(gate.intent.attempt))?;
                } else {
                    assert_eq!(gate.preview.is_some(), !remote && domain == "youtube");
                    decide(window, Action::Reject(gate.intent.attempt))?;
                }
            }
            task.await;
            let result = panel.read_with(window, |panel, _| panel.builder.run.message.clone());
            ensure!(result.starts_with("Rejected"), "{result}");
            if repairing {
                let activity = window
                    .update(|_, cx| {
                        Tokio::spawn_result(cx, async move { client.activity(run).await })
                    })
                    .await?;
                let steps = activity
                    .iter()
                    .map(|(_, node, _)| node.as_str())
                    .collect::<Vec<_>>();
                let join = if domain == "youtube" {
                    "render"
                } else {
                    "dev-tests"
                };
                assert_eq!(steps, [node(branch)?.id.as_str(), node(join)?.id.as_str()]);
            }
        }
        if domain == "youtube" {
            assert!(providers.media_calls()?.1.is_empty());
        }
        Ok(())
    }
}
