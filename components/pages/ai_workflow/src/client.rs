use anyhow::{Context, Result};
use uuid::Uuid;
pub use workflow_runtime::{Coordinator, CoordinatorError, Launch};

/// Call from Wu's Tokio executor. Keep the returned client scoped to the active profile.
pub async fn connect_local(profile: Uuid) -> Result<Coordinator> {
    let helper = std::env::current_exe()
        .context("Cannot locate Wu executable")?
        .with_file_name("wu-workflow");
    let state = paths::state_dir();
    tokio::fs::create_dir_all(state)
        .await
        .context("Cannot create workflow state directory")?;
    Coordinator::launch(&state.join("workflows"), profile, &helper).await
}

/// Retain this task until launch finishes. Use the returned client to replay the run.
pub fn launch_local(
    profile: Uuid,
    request: Launch,
    window: &gpui::Window,
    cx: &gpui::App,
) -> gpui::Task<Option<(Coordinator, Uuid)>> {
    if profile.is_nil() || request.revision.profile != profile {
        return present_launch(
            gpui::Task::ready(Err(CoordinatorError::Denied.into())),
            window,
            cx,
        );
    }
    let task = gpui_tokio::Tokio::spawn_result(cx, async move {
        let client = connect_local(profile).await?;
        let run = client.submit(request).await?;
        Ok((client, run))
    });
    present_launch(task, window, cx)
}

fn present_launch(
    task: gpui::Task<Result<(Coordinator, Uuid)>>,
    window: &gpui::Window,
    cx: &gpui::App,
) -> gpui::Task<Option<(Coordinator, Uuid)>> {
    use workspace::notifications::DetachAndPromptErr;
    task.prompt_err("Could not launch workflow", window, cx, |_, _, _| None)
}

use agent_harness::{CancellationToken, HarnessId};
use anyhow::{bail, ensure};
use std::{path::PathBuf, time::Duration};
use workflow_core::{NodeKind, RunEvent, RunStatus};
use workflow_runtime::{
    artifacts::Scope,
    providers::ProviderRef,
    worker::{Grant, Trust, adapters},
};

pub(crate) const QUOTA: u64 = 1024 * 1024;
#[derive(Clone)]
pub(crate) struct ApprovedRun {
    pub launch: Launch,
    pub repair: Option<workflow_runtime::store::Repair>,
    pub scope: Scope,
    root: PathBuf,
    provider: Option<ProviderRef>,
    pub preview: Option<std::sync::Arc<workflow_runtime::remote::TransferPreview>>,
}
#[derive(Debug)]
pub(crate) struct ConnectionFailed;

impl std::fmt::Display for ConnectionFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Could not connect to the workflow coordinator")
    }
}

pub(crate) struct RunReport {
    pub run: Uuid,
    pub status: RunStatus,
    pub diffs: Vec<Uuid>,
    pub failure: Option<String>,
}
#[derive(Default)]
pub(crate) struct RunDelta {
    pub events: Vec<RunEvent>,
    pub dispatch: Option<(Uuid, String)>,
}

impl ApprovedRun {
    pub fn new(mut launch: Launch, root: PathBuf, provider: Option<ProviderRef>) -> Result<Self> {
        let scope = Scope {
            profile: launch.revision.profile,
            workspace: launch.revision.workspace.context("Assign this workspace")?,
        };
        if let workflow_core::CoordinatorRef::Server { profile, server } = launch.owner {
            ensure!(
                profile == scope.profile
                    && !server.is_nil()
                    && launch.revision.coordinator == launch.owner,
                CoordinatorError::Denied
            );
            launch.revision.cwd = Some(
                root.to_str()
                    .context("Use a UTF-8 project path")?
                    .to_owned(),
            );
            return Ok(Self {
                launch,
                scope,
                root,
                provider: None,
                preview: None,
                repair: None,
            });
        }
        for node in &launch.revision.nodes {
            match node.node_type.as_str() {
                "context_file" | "condition_loop" | "bun" => {}
                _ if workflow_runtime::worker::is_core_node(node)
                    || workflow_runtime::worker::is_sandboxed(node) => {}
                kind if adapters::supports(kind) => {
                    adapters::validate(node, scope).with_context(|| {
                        format!(
                            "Check {} bindings and registered IDs in Worker settings",
                            node.label
                        )
                    })?;
                }
                "harness_step" | "skill" => {
                    let kind: NodeKind = serde_json::from_value(node.configuration.clone())?;
                    let (NodeKind::HarnessStep { harness, .. } | NodeKind::Skill { harness, .. }) =
                        kind
                    else {
                        bail!("Invalid actor")
                    };
                    ensure!(
                        harness == HarnessId::ClaudeCode,
                        "Choose Claude Code in worker settings for {}",
                        node.label
                    );
                    let reference = provider
                        .context("Enter a registered provider reference in Worker settings")?;
                    ensure!(
                        scope.profile == reference.profile
                            && reference.harness == harness
                            && !reference.endpoint.is_nil()
                            && !reference.credential.is_nil(),
                        "Choose a provider registered for this profile"
                    );
                }
                _ => bail!("{} needs a different adapter or host approval", node.label),
            }
        }
        Ok(Self {
            launch,
            scope,
            root,
            provider,
            preview: None,
            repair: None,
        })
    }

    pub fn fork(
        &mut self,
        repair: workflow_runtime::store::Repair,
        parent_revision: u64,
    ) -> Result<()> {
        ensure!(!self.remote(), "Choose a local checkpoint");
        self.launch.revision.revision = self.launch.revision.revision.max(
            parent_revision
                .checked_add(1)
                .context("Revision limit reached")?,
        );
        self.repair = Some(repair);
        Ok(())
    }

    pub fn remote(&self) -> bool {
        matches!(
            self.launch.owner,
            workflow_core::CoordinatorRef::Server { .. }
        )
    }

    pub fn transfer_summary(
        &self,
        preview: &workflow_runtime::remote::TransferPreview,
    ) -> Result<String> {
        let workflow_core::CoordinatorRef::Server { profile, server } = self.launch.owner else {
            return Err(CoordinatorError::Denied.into());
        };
        let mut summary = format!(
            "Profile {profile} · Workspace {}\nServer {server}\nRevision {} · {}\nThe graph and these files will be sent to the server. Steps assigned to offline workers will wait.\n",
            self.scope.workspace,
            self.launch.revision.revision,
            self.root.display()
        );
        for (path, size) in preview.files() {
            summary.push_str(&format!("\n{path:?} · {size} bytes"));
        }
        for node in &self.launch.revision.nodes {
            let worker = node.worker.context("Assign each worker")?;
            summary.push_str(&format!(
                "\n{:?} · {} · worker {worker}",
                node.label, node.node_type
            ));
        }
        Ok(summary)
    }

    pub fn server_client(&self) -> Result<Coordinator> {
        Coordinator::remote(&paths::state_dir().join("workflows"), &self.launch)
            .context("Check this workspace’s server enrollment")
    }

    pub(crate) fn grant(&self, run: Uuid, worker: Uuid, id: &str) -> Result<Grant> {
        let node = self
            .launch
            .revision
            .nodes
            .iter()
            .find(|node| node.id == id)
            .context("Attempt is outside the approved revision")?
            .clone();
        ensure!(
            node.worker.is_none_or(|assigned| assigned == worker),
            "Choose the local worker for {}",
            node.label
        );
        let provider = self
            .provider
            .filter(|_| matches!(node.node_type.as_str(), "harness_step" | "skill"));
        let adapter = if adapters::supports(&node.node_type) {
            adapters::validate(&node, self.scope)?
        } else {
            None
        };
        let quota = if workflow_runtime::worker::media::supports(&node.node_type) {
            workflow_runtime::worker::media::MEDIA_LIMIT
        } else {
            QUOTA
        };
        Ok(Grant {
            trust: Grant::trust_for(&node),
            id: Uuid::new_v4(),
            worker,
            root: self.root.clone(),
            run,
            scope: self.scope,
            node,
            endpoint: adapter
                .as_ref()
                .map(|reference| reference.endpoint)
                .or_else(|| provider.map(|reference| reference.endpoint)),
            credential: adapter
                .and_then(|reference| reference.credential)
                .or_else(|| provider.map(|reference| reference.credential)),
            quota,
        })
    }

    pub async fn connect_and_submit(self) -> Result<(Coordinator, Uuid)> {
        let client = if self.remote() {
            self.server_client()
        } else {
            connect_local(self.scope.profile).await
        }
        .context(ConnectionFailed)?;
        let run = self.submit(&client).await?;
        Ok((client, run))
    }

    pub async fn submit(&self, client: &Coordinator) -> Result<Uuid> {
        if self.remote() {
            let preview = self
                .preview
                .as_ref()
                .context("Review the snapshot before transfer")?;
            client.submit_approved(&self.launch, preview).await
        } else if let Some(repair) = self.repair {
            client.submit_repair(self.launch.clone(), repair).await
        } else {
            client.submit(self.launch.clone()).await
        }
    }

    pub async fn execute(
        &self,
        client: Coordinator,
        cancel: CancellationToken,
        progress: impl FnMut(RunDelta),
    ) -> Result<RunReport> {
        let run = self.submit(&client).await?;
        self.monitor(client, run, cancel, progress).await
    }

    pub async fn monitor(
        &self,
        client: Coordinator,
        run: Uuid,
        cancel: CancellationToken,
        mut progress: impl FnMut(RunDelta),
    ) -> Result<RunReport> {
        if self.remote() {
            let mut cursor = 0;
            let mut announced = std::collections::HashSet::new();
            loop {
                if cancel.is_cancelled() {
                    client.cancel(run).await?;
                }
                let status = client.status(run).await?;
                let events = client.events(run, cursor).await?;
                let activity = client.activity(run).await?;
                cursor += events.len() as u64;
                for event in events {
                    if let RunEvent::Succeeded { attempt, .. }
                    | RunEvent::Failed(attempt)
                    | RunEvent::Retry(attempt) = &event
                        && !announced.remove(attempt)
                        && let Some((_, node, _)) = activity.iter().find(|(id, _, _)| id == attempt)
                    {
                        progress(RunDelta {
                            events: Vec::new(),
                            dispatch: Some((*attempt, node.clone())),
                        });
                    }
                    progress(RunDelta {
                        events: vec![event],
                        dispatch: None,
                    });
                }
                for (attempt, node, leased) in activity {
                    if leased && announced.insert(attempt) {
                        progress(RunDelta {
                            events: Vec::new(),
                            dispatch: Some((attempt, node)),
                        });
                    }
                }
                if let Some(status) = status {
                    return Ok(RunReport {
                        run,
                        status,
                        diffs: Vec::new(),
                        failure: if status == RunStatus::Failed {
                            client
                                .failure(run)
                                .await?
                                .map(|(node, reason)| format!("{node} · {reason}"))
                        } else {
                            None
                        },
                    });
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        let mut failure = None;
        let mut cursor = 0;
        let mut forced_exit = None;
        let mut diffs = Vec::new();
        while client.status(run).await?.is_none() {
            if cancel.is_cancelled() {
                client.cancel(run).await?;
                break;
            }
            let pending = client.pending(run).await?;
            let attempt = pending.first().cloned();
            let Some(attempt) = attempt else {
                if client.status(run).await?.is_some() {
                    break;
                }
                let state = client.supervision(run).await?;
                if state.uncertain {
                    bail!("Verify the uncertain attempt before retrying");
                }
                let events = monitor_events(client.events(run, cursor).await?, forced_exit.take());
                if !events.is_empty() {
                    cursor += events.len() as u64;
                    collect_diffs(&events, &mut diffs);
                    progress(RunDelta {
                        events,
                        dispatch: None,
                    });
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            };
            let events = monitor_events(client.events(run, cursor).await?, forced_exit.take());
            cursor += events.len() as u64;
            collect_diffs(&events, &mut diffs);
            progress(RunDelta {
                events,
                dispatch: Some((attempt.id, attempt.node.clone())),
            });
            let result = async {
                let grant = self.grant(run, client.local_worker_id(), &attempt.node)?;
                if let Some(branches) = adapters::PARALLEL_BRANCHES
                    .iter()
                    .find(|group| group.contains(&grant.node.node_type.as_str()))
                {
                    let mut requests = Vec::new();
                    let client = &client;
                    for ready in pending {
                        let grant = self.grant(run, client.local_worker_id(), &ready.node)?;
                        if !branches.contains(&grant.node.node_type.as_str()) {
                            continue;
                        }
                        if ready.id != attempt.id {
                            progress(RunDelta {
                                events: Vec::new(),
                                dispatch: Some((ready.id, ready.node)),
                            });
                        }
                        let cancel = cancel.clone();
                        requests.push(async move {
                            client
                                .dispatch_trusted(
                                    &grant,
                                    ready.id,
                                    Duration::from_secs(1800),
                                    cancel,
                                    None,
                                )
                                .await
                        });
                    }
                    futures::future::try_join_all(requests).await?;
                    return Ok(());
                }
                if grant.node.node_type == "condition_loop" {
                    let limit =
                        serde_json::from_value(grant.node.configuration["max_iterations"].clone())?;
                    if attempt.iteration_limit_reached(limit) {
                        forced_exit = Some(attempt.id);
                    }
                }
                client
                    .dispatch_trusted(
                        &grant,
                        attempt.id,
                        Duration::from_secs(300),
                        cancel.clone(),
                        None,
                    )
                    .await
            }
            .await;
            if let Err(error) = result {
                if !cancel.is_cancelled() && client.supervision(run).await?.paused {
                    continue;
                }
                if !cancel.is_cancelled() {
                    failure = Some(error.to_string());
                }
                client.cancel(run).await?;
                break;
            }
        }
        let status = client.status(run).await?.context("Run has not stopped")?;
        let events = monitor_events(client.events(run, cursor).await?, forced_exit.take());
        collect_diffs(&events, &mut diffs);
        progress(RunDelta {
            events,
            dispatch: None,
        });
        Ok(RunReport {
            run,
            status,
            diffs,
            failure,
        })
    }
}

// The journal retains the worker response. Only the monitor needs the scheduler's effective branch.
fn monitor_events(mut events: Vec<RunEvent>, forced_exit: Option<Uuid>) -> Vec<RunEvent> {
    if let Some(gate) = forced_exit {
        for event in &mut events {
            if let RunEvent::Succeeded {
                attempt, condition, ..
            } = event
                && *attempt == gate
            {
                *condition = Some(false);
            }
        }
    }
    events
}

fn collect_diffs(events: &[RunEvent], diffs: &mut Vec<Uuid>) {
    for event in events {
        if let RunEvent::Succeeded { outputs, .. } = event {
            diffs.extend(
                outputs
                    .iter()
                    .filter(|output| output.port == "diff")
                    .map(|output| output.id),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_grants_for_sandboxed_and_core_n8n_nodes_pass_dispatch_validation() -> Result<()> {
        let file = workflow_core::n8n::read(
            serde_json::json!({
                "name": "Grants",
                "nodes": [
                    {"id":"s","name":"Set","type":"n8n-nodes-base.set","typeVersion":1,"position":[0,0],"parameters":{}},
                    {"id":"c","name":"Code","type":"n8n-nodes-base.code","typeVersion":2,"position":[0,0],"parameters":{"jsCode":"return items"}},
                    {"id":"p","name":"Community","type":"n8n-nodes-demo.thing","typeVersion":1,"position":[0,0],"parameters":{}}
                ],
                "connections": {}
            })
            .to_string()
            .as_bytes(),
        )?;
        let mut revision = workflow_core::n8n::to_graph(&file, Uuid::new_v4())?;
        revision.workspace = Some(Uuid::new_v4());
        let root = tempfile::tempdir()?;
        let approved = ApprovedRun::new(
            Launch {
                key: Uuid::new_v4(),
                owner: workflow_core::CoordinatorRef::Local,
                package_digest: "a".repeat(64),
                revision,
            },
            root.path().to_owned(),
            None,
        )?;
        for (id, trust) in [
            ("s", Trust::Trusted),
            ("c", Trust::RequiresIsolation),
            ("p", Trust::RequiresIsolation),
        ] {
            let grant = approved.grant(Uuid::new_v4(), Uuid::new_v4(), id)?;
            assert!(grant.trust == trust, "{id}");
            assert!(grant.valid_trust(), "{id}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn coordinator_ownership_remote_failure_is_visible() -> Result<()> {
        use workflow_runtime::{
            remote::{coordinator_ownership::Fixture, preflight},
            worker::WorkerError,
        };
        let fixture = Fixture::start().await?;
        for reason in [
            WorkerError::IsolationUnavailable,
            WorkerError::Quota,
            WorkerError::InputUnavailable,
        ] {
            let mut launch = fixture.launch.clone();
            launch.key = Uuid::new_v4();
            let root = PathBuf::from(launch.revision.cwd.as_deref().context("root")?);
            if reason == WorkerError::InputUnavailable {
                std::fs::write(root.join("AGENTS.md"), [255, 254])?;
            }
            let mut approved = ApprovedRun::new(launch, root, None)?;
            let preview = preflight(&approved.launch).await?;
            fixture
                .client
                .submit_approved(&approved.launch, &preview)
                .await?;
            approved.preview = Some(std::sync::Arc::new(preview));
            let node = if reason == WorkerError::InputUnavailable {
                fixture.poll(false).await?;
                fixture.poll(true).await?;
                "implement"
            } else {
                fixture.report_worker_failure(reason).await?;
                "agents_md"
            };
            let report = approved
                .execute(fixture.client.clone(), CancellationToken::new(), |_| {})
                .await?;
            assert_eq!(report.status, RunStatus::Failed);
            assert_eq!(report.failure, Some(format!("{node} · {reason}")));
        }
        Ok(())
    }

    #[gpui::test]
    async fn local_reconnect_profile_switch_blocks_launch_before_starting_helper(
        cx: &mut gpui::TestAppContext,
    ) {
        let request = Launch {
            key: Uuid::new_v4(),
            revision: workflow_core::WorkflowGraph::template_agents_skill_loop()
                .to_v2(Uuid::new_v4())
                .expect("graph"),
            owner: workflow_core::CoordinatorRef::Local,
            package_digest: "a".repeat(64),
        };
        let window = cx.add_empty_window();
        let task = window.update(|window, cx| launch_local(Uuid::new_v4(), request, window, cx));
        window.run_until_parked();
        let (_, detail) = window.pending_prompt().expect("visible profile mismatch");
        assert!(detail.contains("profile"));
        window.simulate_prompt_answer("OK");
        assert!(task.await.is_none());
    }

    #[gpui::test]
    async fn local_reconnect_helper_errors_are_visible(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_tokio::init);
        let root = tempfile::tempdir().expect("test directory");
        for helper in ["/nonexistent/wu-workflow", "/bin/echo"] {
            let path = root.path().join("workflows");
            let failure = cx
                .update(|cx| {
                    gpui_tokio::Tokio::spawn_result(cx, async move {
                        let client = Coordinator::launch(
                            &path,
                            Uuid::new_v4(),
                            std::path::Path::new(helper),
                        )
                        .await?;
                        Ok((client, Uuid::new_v4()))
                    })
                })
                .await;
            assert!(failure.is_err());
            let window = cx.add_empty_window();
            let task =
                window.update(|window, cx| present_launch(gpui::Task::ready(failure), window, cx));
            window.run_until_parked();
            let (title, detail) = window.pending_prompt().expect("visible workflow failure");
            assert!(title.contains("workflow"));
            assert!(detail.contains("wu-workflow"));
            window.simulate_prompt_answer("OK");
            assert!(task.await.is_none());
        }
    }
}
