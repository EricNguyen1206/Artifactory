#[path = "adapters.rs"]
pub mod adapters;
#[path = "aws.rs"]
pub mod aws;
#[path = "bun.rs"]
mod bun;
#[path = "media.rs"]
pub mod media;
use crate::{
    Effect, Store, StoreError,
    artifacts::{ArtifactRef, Artifacts, Scope, scoped_file},
    harness,
};
use agent_harness::{AgentEvent, CancellationToken, DoneStatus, Harness, PermissionMode, SkillRef};
use anyhow::{Context, Result, ensure};
pub(crate) use bun::is_normalizer;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    process::Command as Process,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;
use workflow_core::{Attempt, Command, GraphV2, Node, NodeKind, OutputRef, RunEvent};

pub fn runtime_catalog() -> Result<workflow_core::Catalog> {
    let mut catalog = bun::runtime_catalog()?;
    for kind in adapters::EXTERNAL.into_iter().chain([
        "document",
        "context-bucket",
        "voiceover",
        "music",
        "frontend",
        "backend",
    ]) {
        catalog.register(kind, 1, adapters::ports(kind))?;
    }
    Ok(catalog)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum WorkerError {
    #[error("Step is outside the approved workspace, tool or endpoint")]
    Denied,
    #[error("Adapter authentication failed. Check the registered credential")]
    Authentication,
    #[error(
        "ComfyUI lacks a required model or source. Check the registered workflow against the server's installed choices"
    )]
    MissingModel,
    #[error(
        "ComfyUI node type, link or mapped input is unavailable. Check the imported API workflow"
    )]
    InvalidWorkflow,
    #[error(
        "Floci is unavailable or isolated operation probe failed. Check the pinned Docker images and registered stack"
    )]
    EmulatorDown,
    #[error("Unsupported Floci operation. No tests were run")]
    UnsupportedOperation,
    #[error("The feature or commit changed. Repeat development tests and review")]
    Retest,
    #[error("The deployment identity does not match the approved account")]
    WrongAccount,
    #[error("The registered adapter is unavailable")]
    Unavailable,
    #[error("Bun requires a local Docker sandbox and the pinned workflow image")]
    IsolationUnavailable,
    #[error("Waiting for the authorized database host")]
    WaitingForHost,
    #[error("Step interrupted. Check effects before retrying")]
    Canceled,
    #[error("Step deadline exceeded")]
    Timeout,
    #[error("Step input is unavailable or damaged. Check the snapshot and upstream artifacts")]
    InputUnavailable,
    #[error("Step exceeded the byte limit")]
    Quota,
    #[error("Step failed. Check workspace files and tool availability")]
    Failed,
    #[error("Host disconnected or write outcome unknown. Reconcile before retrying")]
    Uncertain,
    #[error("Attempt is no longer pending")]
    Stale,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Trust {
    Trusted,
    RequiresIsolation,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Grant {
    pub trust: Trust,
    pub id: Uuid,
    pub run: Uuid,
    pub worker: Uuid,
    pub scope: Scope,
    pub root: PathBuf,
    pub node: Node,
    pub endpoint: Option<Uuid>,
    pub credential: Option<Uuid>,
    pub quota: u64,
}

impl Grant {
    pub(crate) fn valid_trust(&self) -> bool {
        if self.node.node_type == "bun" {
            self.trust == Trust::RequiresIsolation
                && is_normalizer(&self.node)
                && self.credential.is_none()
                && self.endpoint.is_none()
        } else {
            self.trust == Trust::Trusted
        }
    }
}

enum Adapter {
    Native(NodeKind),
    Bun,
    External,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    grant: Uuid,
    scope: Scope,
    run: Uuid,
    attempt: Attempt,
    inputs: Vec<(String, String, ArtifactRef)>,
    deadline: SystemTime,
}

enum Phase {
    Preparing,
    Claimed,
    WriteStarted,
}

struct Execution<'a> {
    store: Option<&'a Store>,
    job: &'a Job,
    phase: Phase,
    reservation: Option<(Uuid, u16, u16)>,
}

impl Execution<'_> {
    async fn claim(&mut self, effect: Effect) -> Result<()> {
        if let Some(store) = self.store {
            store
                .claim_reserved(
                    self.job.run,
                    self.job.attempt.id,
                    effect,
                    i64::try_from(self.job.deadline.duration_since(UNIX_EPOCH)?.as_millis())?,
                    self.reservation,
                )
                .await?;
        }
        self.phase = Phase::Claimed;
        Ok(())
    }
}

pub struct DatabaseRequest {
    pub grant: Uuid,
    pub cancel: CancellationToken,
    pub reply: oneshot::Sender<std::result::Result<ArtifactRef, WorkerError>>,
}

pub enum Service {
    External(adapters::Registration),
    None,
    Harness {
        profile: Uuid,
        credential: Uuid,
        endpoint: Uuid,
        adapter: Arc<dyn Harness>,
    },
    Database {
        endpoint: Uuid,
        requests: mpsc::Sender<DatabaseRequest>,
    },
}

impl Service {
    pub fn database(endpoint: Uuid) -> (Self, mpsc::Receiver<DatabaseRequest>) {
        let (requests, receiver) = mpsc::channel(1);
        (Self::Database { endpoint, requests }, receiver)
    }
}

pub struct Worker {
    grant: Grant,
    service: Service,
    artifacts: Artifacts,
    revoked: CancellationToken,
    reservation: Option<(Uuid, u16, u16)>,
}

impl Worker {
    /// Construct only for a trusted workspace and adapter explicitly approved by the host.
    /// A disposable checkout is not a sandbox for third-party code.
    pub fn trusted(mut grant: Grant, cache: PathBuf, service: Service) -> Result<Self> {
        ensure!(
            grant.valid_trust()
                && !grant.id.is_nil()
                && !grant.worker.is_nil()
                && !grant.run.is_nil()
                && grant.quota > 0
                && grant.root.is_absolute()
                && grant.root.is_dir()
                && !grant.endpoint.is_some_and(|id| id.is_nil()),
            WorkerError::Denied
        );
        grant.root = grant.root.canonicalize()?;
        let artifacts = Artifacts::open(&cache, grant.scope)?;
        Ok(Self {
            grant,
            service,
            artifacts,
            revoked: CancellationToken::new(),
            reservation: None,
        })
    }

    pub(crate) fn reserve_on_server(&mut self, concurrency: u16) {
        self.reservation = Some((self.grant.worker, concurrency, concurrency));
    }

    pub fn revoke(&self) {
        self.revoked.cancel();
    }

    pub(crate) fn check_authorization(&self) -> Result<()> {
        self.authorize().map(|_| ())
    }

    fn authorize(&self) -> Result<Adapter> {
        let grant = &self.grant;
        let configuration = &grant.node.configuration;
        ensure!(!self.revoked.is_cancelled(), WorkerError::Canceled);
        ensure!(
            grant.node.worker.is_none_or(|id| id == grant.worker),
            WorkerError::Denied
        );
        if grant.node.node_type == "bun" {
            ensure!(matches!(self.service, Service::None), WorkerError::Denied);
            return Ok(Adapter::Bun);
        }
        if adapters::supports(&grant.node.node_type) {
            self.authorize_adapter()?;
            return Ok(Adapter::External);
        }
        let kind: NodeKind =
            serde_json::from_value(configuration.clone()).map_err(|_| WorkerError::Denied)?;
        let expected = grant
            .credential
            .map(|id| serde_json::json!({"profile":grant.scope.profile,"id":id}));
        ensure!(
            configuration
                .get("secret_ref")
                .is_none_or(|reference| Some(reference) == expected.as_ref()),
            WorkerError::Denied
        );
        match (&kind, &self.service) {
            (NodeKind::ContextFile { .. } | NodeKind::ConditionLoop { .. }, Service::None) => {
                ensure!(
                    grant.endpoint.is_none() && grant.credential.is_none(),
                    WorkerError::Denied
                )
            }
            (NodeKind::DbQuery { .. }, Service::None) => {
                return Err(WorkerError::WaitingForHost.into());
            }
            (NodeKind::DbQuery { max_rows, .. }, Service::Database { endpoint, requests }) => {
                ensure!(
                    Some(*endpoint) == grant.endpoint && *max_rows > 0,
                    WorkerError::Denied
                );
                ensure!(!requests.is_closed(), WorkerError::WaitingForHost);
            }
            (
                NodeKind::Skill { harness, .. } | NodeKind::HarnessStep { harness, .. },
                Service::Harness {
                    profile,
                    credential,
                    endpoint,
                    adapter,
                },
            ) => {
                ensure!(
                    Some(*endpoint) == grant.endpoint
                        && *harness == adapter.id()
                        && *profile == grant.scope.profile
                        && !credential.is_nil()
                        && grant.credential == Some(*credential),
                    WorkerError::Denied
                );
                ensure!(
                    !matches!(
                        kind,
                        NodeKind::HarnessStep {
                            permission: PermissionMode::FullAccess,
                            ..
                        }
                    ),
                    WorkerError::Denied
                );
            }
            _ => return Err(WorkerError::Denied.into()),
        }
        Ok(Adapter::Native(kind))
    }

    async fn inputs(
        &self,
        graph: &GraphV2,
        attempt: &Attempt,
    ) -> Result<Vec<(String, String, ArtifactRef)>> {
        let mut inputs = Vec::new();
        for (port, output) in &attempt.inputs {
            let source = if self.grant.node.node_type == "context-bucket" {
                match self.grant.node.bindings.get(port) {
                    Some(workflow_core::Binding::Output { source, .. }) => &source.node,
                    _ => {
                        &graph
                            .edges
                            .iter()
                            .find(|edge| edge.to.node == attempt.node && edge.to.port == *port)
                            .ok_or(WorkerError::InputUnavailable)?
                            .from
                            .node
                    }
                }
            } else {
                port
            };
            inputs.push((
                port.clone(),
                source.clone(),
                self.artifacts.lookup(output.id).await?,
            ));
        }
        for (id, output) in &attempt.flow_inputs {
            ensure!(output.revision == graph.revision, WorkerError::Denied);
            let node = graph
                .nodes
                .iter()
                .find(|node| &node.id == id)
                .ok_or(WorkerError::Denied)?;
            inputs.push((
                id.clone(),
                if matches!(
                    self.grant.node.node_type.as_str(),
                    "render" | "dev-tests" | "aws-deploy"
                ) {
                    node.node_type.clone()
                } else {
                    node.label.clone()
                },
                self.artifacts.lookup(output.id).await?,
            ));
        }
        Ok(inputs)
    }

    pub async fn dispatch(
        &self,
        store: &Store,
        command: &Command,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<Vec<Command>> {
        let Command::Dispatch(attempt) = command else {
            return Err(WorkerError::Denied.into());
        };
        let grant = &self.grant;
        let run = grant.run;
        let graph = store.graph(run).await?;
        ensure!(
            graph.profile == grant.scope.profile
                && graph.workspace == Some(grant.scope.workspace)
                && attempt.node == grant.node.id
                && graph.nodes.contains(&grant.node),
            WorkerError::Denied
        );
        ensure!(
            store.pending(run).await?.contains(attempt),
            WorkerError::Stale
        );
        if let Some(cwd) = graph.cwd.as_deref() {
            ensure!(
                Path::new(cwd).is_absolute()
                    && tokio::fs::canonicalize(cwd)
                        .await
                        .is_ok_and(|path| path == grant.root),
                WorkerError::Denied
            );
        }
        self.authorize()?;
        let inputs = self.inputs(&graph, attempt).await?;
        let deadline = SystemTime::now()
            .checked_add(timeout)
            .ok_or(WorkerError::Timeout)?;
        let job = Job {
            grant: grant.id,
            scope: grant.scope,
            run,
            attempt: attempt.clone(),
            inputs,
            deadline,
        };
        ensure!(
            !cancel.is_cancelled() && !self.revoked.is_cancelled(),
            WorkerError::Canceled
        );
        let mut execution = Execution {
            store: Some(store),
            job: &job,
            phase: Phase::Preparing,
            reservation: self.reservation,
        };
        let result = self.execute_tracking(&mut execution, cancel.clone()).await;
        let event = match result {
            Ok(ref artifacts) => {
                let mut outputs = Vec::new();
                let mut condition = None;
                for artifact in artifacts {
                    if artifact.media_type == "application/x-wu-condition" {
                        condition = Some(serde_json::from_slice(
                            &self.artifacts.read(artifact, 5).await?,
                        )?);
                    }
                    let port = if artifact.media_type == "text/x-diff" {
                        "diff"
                    } else {
                        "output"
                    };
                    outputs.push(OutputRef {
                        id: artifact.id,
                        port: port.into(),
                        revision: graph.revision,
                    });
                }
                RunEvent::Succeeded {
                    attempt: attempt.id,
                    outputs,
                    condition,
                    error: false,
                }
            }
            Err(error) if !matches!(execution.phase, Phase::Claimed) => return Err(error),
            Err(_) => RunEvent::Failed(attempt.id),
        };
        loop {
            let sequence = store.sequence(run).await?;
            ensure!(
                !self.revoked.is_cancelled() && !cancel.is_cancelled(),
                WorkerError::Canceled
            );
            let failure = result.as_ref().err().map(|error| {
                error
                    .downcast_ref::<WorkerError>()
                    .copied()
                    .unwrap_or(WorkerError::Failed)
            });
            match store
                .apply_with_failure(run, sequence, event.clone(), failure)
                .await
            {
                Err(error) if error.downcast_ref() == Some(&StoreError::Conflict) => continue,
                outcome => {
                    let commands = outcome?;
                    result?;
                    return Ok(commands);
                }
            }
        }
    }

    pub(crate) async fn execute_snapshot(
        &self,
        attempt: Attempt,
        inputs: Vec<(String, String, ArtifactRef)>,
    ) -> Result<Vec<ArtifactRef>> {
        let job = Job {
            grant: self.grant.id,
            scope: self.grant.scope,
            run: self.grant.run,
            attempt,
            inputs,
            deadline: SystemTime::now() + Duration::from_secs(20),
        };
        self.execute(job, CancellationToken::new()).await
    }

    pub async fn execute(&self, job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>> {
        let mut execution = Execution {
            store: None,
            job: &job,
            phase: Phase::Preparing,
            reservation: self.reservation,
        };
        self.execute_tracking(&mut execution, cancel).await
    }

    async fn execute_tracking(
        &self,
        execution: &mut Execution<'_>,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        let job = execution.job;
        ensure!(
            job.grant == self.grant.id
                && job.scope == self.grant.scope
                && job.run == self.grant.run
                && job.attempt.node == self.grant.node.id,
            WorkerError::Denied
        );
        let adapter = self.authorize()?;
        let remaining = job
            .deadline
            .duration_since(SystemTime::now())
            .map_err(|_| WorkerError::Timeout)?;
        let interrupt = cancel.child_token();
        let _guard = interrupt.clone().drop_guard();
        tokio::select! {
            biased;
            _ = self.revoked.cancelled() => Err(WorkerError::Canceled.into()),
            _ = cancel.cancelled() => Err(WorkerError::Canceled.into()),
            _ = tokio::time::sleep(remaining) => Err(WorkerError::Timeout.into()),
            result = self.run(adapter, execution, interrupt) => {
                result.map_err(|error| {
                    if error.is::<StoreError>() || error.is::<WorkerError>() {
                        error
                    } else {
                        WorkerError::Failed.into()
                    }
                })
            }
        }
    }

    async fn run(
        &self,
        adapter: Adapter,
        execution: &mut Execution<'_>,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        if matches!(adapter, Adapter::External) {
            return self.run_adapter(execution).await;
        }
        let Adapter::Native(kind) = adapter else {
            execution.claim(Effect::Idempotent).await?;
            return self.normalize(execution.job, cancel).await;
        };
        if matches!(
            kind,
            NodeKind::ContextFile { .. } | NodeKind::ConditionLoop { .. }
        ) {
            execution.claim(Effect::Idempotent).await?;
        }
        let job = execution.job;
        let limit = self.grant.quota;
        let mut inputs = Vec::new();
        let mut remaining = limit;
        for (id, label, artifact) in &job.inputs {
            let bytes = self.artifacts.read(artifact, remaining).await?;
            remaining -= artifact.size;
            inputs.push((
                id.as_str(),
                label.as_str(),
                String::from_utf8(bytes).map_err(|_| WorkerError::InputUnavailable)?,
            ));
        }
        let context = inputs
            .iter()
            .map(|(id, label, text)| harness::context_section(id, label, text))
            .collect::<Vec<_>>()
            .join("\n\n");
        let interpolate = |prompt: &str| -> Result<String> {
            let mut remaining = limit;
            let mut exceeded = false;
            let expanded = harness::interpolate(prompt, |id| {
                let (_, _, text) = inputs.iter().find(|(name, _, _)| id == *name)?;
                if text.len() as u64 > remaining {
                    exceeded = true;
                    return None;
                }
                remaining -= text.len() as u64;
                Some(text.as_str())
            });
            ensure!(!exceeded, WorkerError::Quota);
            Ok(expanded)
        };
        match kind {
            NodeKind::ContextFile { path } => {
                let path = Path::new(&path);
                let file = scoped_file(
                    &self.grant.root,
                    path.strip_prefix(&self.grant.root).unwrap_or(path),
                )?;
                Ok(vec![self.artifacts.write(file, "text/plain", limit).await?])
            }
            NodeKind::ConditionLoop {
                operator, pattern, ..
            } => {
                let condition = harness::evaluate_condition(operator, &pattern, &context)?;
                Ok(vec![
                    self.artifacts
                        .write(
                            serde_json::to_vec(&condition)?.as_slice(),
                            "application/x-wu-condition",
                            limit,
                        )
                        .await?,
                ])
            }
            NodeKind::DbQuery { .. } => {
                let Service::Database { requests, .. } = &self.service else {
                    return Err(WorkerError::WaitingForHost.into());
                };
                let (reply, response) = oneshot::channel();
                let permit = requests
                    .reserve()
                    .await
                    .map_err(|_| WorkerError::WaitingForHost)?;
                execution.claim(Effect::Write).await?;
                permit.send(DatabaseRequest {
                    grant: self.grant.id,
                    cancel,
                    reply,
                });
                execution.phase = Phase::WriteStarted;
                let artifact = response.await.map_err(|_| WorkerError::Uncertain)??;
                ensure!(
                    artifact.media_type == "application/json"
                        && artifact.scope == job.scope
                        && artifact == self.artifacts.lookup(artifact.id).await?,
                    WorkerError::Denied
                );
                self.artifacts.read(&artifact, limit).await?;
                Ok(vec![artifact])
            }
            NodeKind::HarnessStep {
                model,
                reasoning,
                permission,
                prompt,
                ..
            } => {
                let request = harness::request(
                    model.as_deref(),
                    reasoning,
                    permission,
                    vec![],
                    &context,
                    &interpolate(&prompt)?,
                    Path::new(""),
                );
                self.agent(request, None, cancel, execution).await
            }
            NodeKind::Skill {
                model,
                reasoning,
                skill_name,
                skill_path,
                prompt,
                ..
            } => {
                let request = harness::request(
                    model.as_deref(),
                    reasoning,
                    PermissionMode::Auto,
                    vec![],
                    &context,
                    &interpolate(&prompt)?,
                    Path::new(""),
                );
                self.agent(request, Some((skill_name, skill_path)), cancel, execution)
                    .await
            }
        }
    }

    async fn agent(
        &self,
        mut request: agent_harness::RunRequest,
        skill: Option<(String, String)>,
        cancel: CancellationToken,
        execution: &mut Execution<'_>,
    ) -> Result<Vec<ArtifactRef>> {
        let Service::Harness { adapter, .. } = &self.service else {
            return Err(WorkerError::Denied.into());
        };
        ensure!(
            request.prompt.len() as u64 <= self.grant.quota,
            WorkerError::Quota
        );
        let temp = tempfile::tempdir()?;
        let cwd = temp.path().join("checkout");
        ensure!(self.grant.root.join(".git").exists(), WorkerError::Denied);
        ensure!(
            git(temp.path())
                .args(["clone", "--local", "--no-hardlinks", "--quiet", "--"])
                .arg(&self.grant.root)
                .arg(&cwd)
                .status()
                .await?
                .success(),
            WorkerError::Failed
        );
        let original = git(&cwd)
            .args(["rev-parse", "HEAD"])
            .stdout(Stdio::piped())
            .output()
            .await?;
        ensure!(original.status.success(), WorkerError::Failed);
        let base = std::str::from_utf8(&original.stdout)?.trim();
        ensure!(
            git(&cwd)
                .args(["remote", "remove", "origin"])
                .status()
                .await?
                .success(),
            WorkerError::Failed
        );
        request.cwd = cwd.to_str().ok_or(WorkerError::Denied)?.into();
        if let Some((name, path)) = skill {
            let path = if path.trim().is_empty() {
                let skills = adapter.skills(&cwd).await?;
                harness::skill_path(skills.into_iter().filter(|skill| skill.enabled), &name)
            } else {
                Some(path)
            };
            if let Some(path) = path {
                let path = Path::new(&path);
                let relative = path
                    .strip_prefix(&self.grant.root)
                    .or_else(|_| path.strip_prefix(&cwd))
                    .unwrap_or(path);
                scoped_file(&cwd, relative)?;
                request.skills.push(SkillRef {
                    name,
                    path: cwd
                        .join(relative)
                        .to_str()
                        .ok_or(WorkerError::Denied)?
                        .into(),
                });
            } else if !name.trim().is_empty() {
                request.prompt = format!("[Use skill: {name}]\n\n{}", request.prompt);
            }
        }
        if let Some(limit) = self.grant.node.configuration.get("max_tokens") {
            request
                .model_options
                .insert("max_tokens".into(), limit.clone());
        }
        ensure!(
            request.prompt.len() as u64 <= self.grant.quota,
            WorkerError::Quota
        );
        let (controls, _senders) = harness::controls(request.permission, cancel);
        execution.claim(Effect::Write).await?;
        // An interrupted run may have launched the provider before returning its stream.
        execution.phase = Phase::WriteStarted;
        let mut stream = match adapter.run(request, controls).await {
            Ok(stream) => stream,
            Err(
                agent_harness::HarnessError::Spawn(_)
                | agent_harness::HarnessError::NotInstalled(_)
                | agent_harness::HarnessError::AgentMissing(_),
            ) => {
                execution.phase = Phase::Claimed;
                return Err(WorkerError::Failed.into());
            }
            Err(error) => return Err(error.into()),
        };
        let mut output = String::new();
        let mut complete = false;
        while let Some(event) = stream.next().await {
            match event? {
                AgentEvent::TextDelta { text } => output.push_str(&text),
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result,
                    ..
                } => {
                    if output.is_empty() {
                        output = result.unwrap_or_default();
                    }
                    complete = true;
                }
                AgentEvent::Error { .. } | AgentEvent::Done { .. } => {
                    return Err(WorkerError::Failed.into());
                }
                _ => {}
            }
            ensure!(output.len() as u64 <= self.grant.quota, WorkerError::Quota);
            if complete {
                break;
            }
        }
        ensure!(complete, WorkerError::Failed);
        let output = self
            .artifacts
            .write(output.as_bytes(), "text/plain", self.grant.quota)
            .await?;
        ensure!(
            git(&cwd).args(["add", "-A"]).status().await?.success(),
            WorkerError::Failed
        );
        let mut child = git(&cwd)
            .args(["diff", "--cached", "--binary", "--no-ext-diff", base])
            .stdout(Stdio::piped())
            .spawn()?;
        let diff = self
            .artifacts
            .write(
                child.stdout.take().context("No git output")?,
                "text/x-diff",
                self.grant.quota - output.size,
            )
            .await?;
        ensure!(child.wait().await?.success(), WorkerError::Failed);
        Ok(vec![output, diff])
    }
}

// A private clone keeps Git metadata and all proposed changes out of the original checkout.
fn git(cwd: &Path) -> Process {
    let mut git = Process::new("git");
    git.current_dir(cwd)
        .kill_on_drop(true)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(["-c", "core.hooksPath=/dev/null"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    git
}
#[cfg(test)]
mod worker_scope {
    use super::*;
    use agent_harness::HarnessId;
    use agent_harness::{
        HarnessError, Model, ReasoningLevel, RunControls, RunRequest, Skill, SteeringMode,
    };
    use futures::stream::{self, BoxStream};
    use std::{fs, sync::Mutex};
    use workflow_core::{Catalog, CoordinatorRef, WorkflowGraph, validate};

    struct Fixture {
        directory: tempfile::TempDir,
        store: Store,
        grant: Grant,
        command: Command,
    }

    impl Fixture {
        async fn new(kind: Option<NodeKind>) -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let root = directory.path().join("project");
            fs::create_dir(&root)?;
            fs::write(root.join("AGENTS.md"), "private text")?;
            let mut graph = WorkflowGraph::template_agents_skill_loop().to_v2(Uuid::new_v4())?;
            let scope = Scope {
                profile: graph.profile,
                workspace: Uuid::new_v4(),
            };
            graph.workspace = Some(scope.workspace);
            graph.cwd = Some(root.to_string_lossy().into_owned());
            graph.nodes.truncate(2);
            graph.edges.truncate(1);
            let node = graph.nodes.first_mut().context("node")?;
            if let Some(kind) = kind {
                node.configuration = serde_json::to_value(kind)?;
                node.node_type = node.configuration["type"]
                    .as_str()
                    .context("type")?
                    .to_owned();
            }
            let node = node.clone();
            let skill = graph.nodes.last_mut().context("skill")?;
            skill.configuration["model"] = "chosen".into();
            skill.configuration["prompt"] = "{{agents_md.output}}".repeat(8).into();
            let store = Store::open(&directory.path().join("db")).await?;
            let run = store
                .submit(
                    Uuid::new_v4(),
                    validate(&graph, &Catalog::default())?,
                    CoordinatorRef::Local,
                    "pkg",
                    1,
                )
                .await?;
            let command = store
                .commands(run, 1)
                .await?
                .into_iter()
                .next()
                .context("dispatch")?;
            let grant = Grant {
                trust: Trust::Trusted,
                id: Uuid::new_v4(),
                run,
                scope,
                worker: Uuid::new_v4(),
                root,
                node,
                endpoint: None,
                credential: None,
                quota: 4096,
            };
            Ok(Self {
                directory,
                store,
                grant,
                command,
            })
        }
        fn worker(&self, service: Service) -> Result<Worker> {
            Worker::trusted(
                self.grant.clone(),
                self.directory.path().join("cache"),
                service,
            )
        }
        async fn dispatch(&self, worker: &Worker) -> Result<Vec<Command>> {
            worker
                .dispatch(
                    &self.store,
                    &self.command,
                    Duration::from_secs(10),
                    CancellationToken::new(),
                )
                .await
        }
    }

    #[tokio::test]
    async fn wrong_root_and_endpoint_keep_attempt_pending() -> Result<()> {
        let mut fixture = Fixture::new(None).await?;
        fixture.grant.root = fixture.directory.path().to_owned();
        fs::write(fixture.grant.root.join("AGENTS.md"), "forbidden")?;
        let error = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await
            .expect_err("wrong root");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);

        let mut fixture = Fixture::new(Some(query())).await?;
        fixture.grant.endpoint = Some(Uuid::new_v4());
        let (service, mut host) = Service::database(Uuid::new_v4());
        let error = fixture
            .dispatch(&fixture.worker(service)?)
            .await
            .expect_err("wrong host");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert!(host.try_recv().is_err());
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn expired_job_does_not_read_input() -> Result<()> {
        let fixture = Fixture::new(None).await?;
        let Command::Dispatch(attempt) = &fixture.command else {
            anyhow::bail!("not ready")
        };
        let job = Job {
            grant: fixture.grant.id,
            scope: fixture.grant.scope,
            run: fixture.grant.run,
            attempt: attempt.clone(),
            inputs: vec![],
            deadline: UNIX_EPOCH,
        };
        let error = fixture
            .worker(Service::None)?
            .execute(job, CancellationToken::new())
            .await
            .expect_err("expired");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Timeout));
        Ok(())
    }

    #[tokio::test]
    async fn sibling_profile_read_denied() -> Result<()> {
        let mut fixture = Fixture::new(None).await?;
        fixture.grant.scope.profile = Uuid::new_v4();
        let error = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await
            .expect_err("sibling");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn secret_absent_from_events_and_checksum_mismatch_rejected() -> Result<()> {
        let fixture = Fixture::new(None).await?;
        let worker = fixture.worker(Service::None)?;
        fixture.dispatch(&worker).await?;
        let events = fixture.store.events(fixture.grant.run, 0).await?;
        assert!(!serde_json::to_string(&events)?.contains("private text"));
        let Some((_, RunEvent::Succeeded { outputs, .. })) = events.last() else {
            anyhow::bail!("missing success")
        };
        let artifact = worker
            .artifacts
            .lookup(outputs.first().context("output")?.id)
            .await?;
        assert!(!serde_json::to_string(&artifact)?.contains("private text"));
        assert_eq!(worker.artifacts.read(&artifact, 64).await?, b"private text");
        let mut corrupt = artifact.clone();
        corrupt.hash = [0; 32];
        assert!(worker.artifacts.read(&corrupt, 64).await.is_err());
        corrupt = artifact;
        corrupt.scope.profile = Uuid::new_v4();
        assert!(worker.artifacts.read(&corrupt, 64).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn symlink_escape_and_quota() -> Result<()> {
        for symlink in [true, false] {
            let mut fixture = Fixture::new(None).await?;
            if symlink {
                let path = fixture.grant.root.join("AGENTS.md");
                fs::remove_file(&path)?;
                std::os::unix::fs::symlink(fixture.directory.path().join("db"), path)?;
            } else {
                fixture.grant.quota = 3;
            }
            assert!(
                fixture
                    .dispatch(&fixture.worker(Service::None)?)
                    .await
                    .is_err()
            );
            assert!(matches!(
                fixture.store.events(fixture.grant.run, 1).await?.last(),
                Some((_, RunEvent::Failed(_)))
            ));
        }
        Ok(())
    }

    fn query() -> NodeKind {
        NodeKind::DbQuery {
            connection_name: "saved".into(),
            query: "SELECT 1".into(),
            max_rows: 1,
        }
    }

    #[tokio::test]
    async fn waiting_and_disconnect() -> Result<()> {
        let mut fixture = Fixture::new(Some(query())).await?;
        let endpoint = Uuid::new_v4();
        fixture.grant.endpoint = Some(endpoint);
        let error = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await
            .expect_err("absent");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::WaitingForHost));
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        let (service, mut host) = Service::database(endpoint);
        let worker = fixture.worker(service)?;
        let (result, ()) = tokio::join!(fixture.dispatch(&worker), async move {
            assert!(host.recv().await.is_some());
            drop(host)
        });
        assert_eq!(
            result.expect_err("disconnected").downcast_ref(),
            Some(&WorkerError::Uncertain)
        );
        assert_eq!(fixture.store.recover().await?.len(), 0);
        assert_eq!(fixture.store.uncertain(fixture.grant.run).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn revoked_grant_cancels() -> Result<()> {
        let mut fixture = Fixture::new(Some(query())).await?;
        let endpoint = Uuid::new_v4();
        fixture.grant.endpoint = Some(endpoint);
        let (service, mut host) = Service::database(endpoint);
        let worker = fixture.worker(service)?;
        let (result, ()) = tokio::join!(fixture.dispatch(&worker), async {
            let request = host.recv().await.expect("query");
            worker.revoke();
            request.cancel.cancelled().await;
        });
        assert_eq!(
            result.expect_err("revoked").downcast_ref(),
            Some(&WorkerError::Canceled)
        );
        assert!(fixture.store.events(fixture.grant.run, 1).await?.is_empty());
        Ok(())
    }

    #[derive(Default)]
    struct Fake(Mutex<Option<RunRequest>>, Option<Arc<tokio::sync::Notify>>);

    #[async_trait::async_trait]
    impl Harness for Fake {
        fn id(&self) -> HarnessId {
            HarnessId::ClaudeCode
        }
        fn display_name(&self) -> &str {
            "fake"
        }
        fn supports_steering(&self) -> bool {
            false
        }
        fn steering_mode(&self) -> SteeringMode {
            SteeringMode::StepBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> std::result::Result<Vec<Model>, HarnessError> {
            Ok(vec![])
        }
        async fn skills(&self, cwd: &Path) -> std::result::Result<Vec<Skill>, HarnessError> {
            if let Some(started) = &self.1 {
                started.notify_one();
                return std::future::pending().await;
            }
            Ok(vec![Skill {
                name: "ponytail".into(),
                enabled: true,
                description: String::new(),
                path: Some(cwd.join("SKILL.md").to_string_lossy().into_owned()),
            }])
        }
        async fn run(
            &self,
            request: RunRequest,
            _controls: RunControls,
        ) -> std::result::Result<
            BoxStream<'static, std::result::Result<AgentEvent, HarnessError>>,
            HarnessError,
        > {
            fs::write(Path::new(&request.cwd).join("change"), "proposed")?;
            for args in [
                vec!["add", "change"],
                vec![
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@local",
                    "commit",
                    "-qm",
                    "edit",
                ],
            ] {
                assert!(
                    git(Path::new(&request.cwd))
                        .args(args)
                        .status()
                        .await?
                        .success()
                );
            }
            self.0.lock().expect("capture").replace(request);
            Ok(Box::pin(stream::iter([Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: Some("finished".into()),
                error: None,
                session_id: None,
            })])))
        }
    }

    #[tokio::test]
    async fn provider_and_credential_must_belong_to_grant_before_claim() -> Result<()> {
        let mut fixture = Fixture::new(None).await?;
        fixture.command = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await?
            .into_iter()
            .next()
            .context("next")?;
        fixture.grant.node = fixture
            .store
            .graph(fixture.grant.run)
            .await?
            .nodes
            .pop()
            .context("skill")?;
        let endpoint = Uuid::new_v4();
        fixture.grant.endpoint = Some(endpoint);
        let credential = Uuid::new_v4();
        fixture.grant.credential = Some(credential);
        for (profile, credential) in [
            (Uuid::new_v4(), credential),
            (fixture.grant.scope.profile, Uuid::new_v4()),
        ] {
            let worker = fixture.worker(Service::Harness {
                profile,
                credential,
                endpoint,
                adapter: Arc::new(Fake::default()),
            })?;
            let error = fixture.dispatch(&worker).await.expect_err("wrong provider");
            assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
            assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        }
        Ok(())
    }

    #[tokio::test]
    async fn amplified_context_exceeds_quota_before_agent_launch() -> Result<()> {
        let mut fixture = Fixture::new(None).await?;
        fixture.command = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await?
            .into_iter()
            .next()
            .context("next")?;
        fixture.grant.node = fixture
            .store
            .graph(fixture.grant.run)
            .await?
            .nodes
            .pop()
            .context("skill")?;
        fixture.grant.quota = 64;
        let endpoint = Uuid::new_v4();
        fixture.grant.endpoint = Some(endpoint);
        let fake = Arc::new(Fake::default());
        let credential = Uuid::new_v4();
        fixture.grant.credential = Some(credential);
        let worker = fixture.worker(Service::Harness {
            profile: fixture.grant.scope.profile,
            credential,
            endpoint,
            adapter: fake.clone(),
        })?;
        let error = fixture.dispatch(&worker).await.expect_err("amplified");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Quota));
        assert!(fake.0.lock().expect("capture").is_none());
        assert!(fixture.store.events(fixture.grant.run, 2).await?.is_empty());
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        fixture.store.recover().await?;
        assert!(fixture.store.uncertain(fixture.grant.run).await?.is_empty());
        Ok(())
    }

    async fn agent_fixture(adapter: Arc<dyn Harness>) -> Result<(Fixture, Worker)> {
        let mut fixture = Fixture::new(None).await?;
        fs::write(fixture.grant.root.join("SKILL.md"), "skill")?;
        for args in [
            vec!["init", "-q"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
            ],
        ] {
            assert!(
                git(&fixture.grant.root)
                    .args(args)
                    .status()
                    .await?
                    .success()
            );
        }
        fixture.command = fixture
            .dispatch(&fixture.worker(Service::None)?)
            .await?
            .into_iter()
            .next()
            .context("next")?;
        fixture.grant.node = fixture
            .store
            .graph(fixture.grant.run)
            .await?
            .nodes
            .pop()
            .context("skill")?;
        let endpoint = Uuid::new_v4();
        fixture.grant.endpoint = Some(endpoint);
        let credential = Uuid::new_v4();
        fixture.grant.credential = Some(credential);
        let worker = fixture.worker(Service::Harness {
            profile: fixture.grant.scope.profile,
            credential,
            endpoint,
            adapter,
        })?;
        Ok((fixture, worker))
    }

    #[tokio::test]
    async fn interrupted_skill_preparation_leaves_attempt_pending() -> Result<()> {
        let started = Arc::new(tokio::sync::Notify::new());
        let (fixture, worker) =
            agent_fixture(Arc::new(Fake(Mutex::new(None), Some(started.clone())))).await?;
        tokio::select! {
            _=started.notified()=>{},
            result=fixture.dispatch(&worker)=>anyhow::bail!("unexpected dispatch result {result:?}"),
        }
        assert_eq!(fixture.store.pending(fixture.grant.run).await?.len(), 1);
        fixture.store.recover().await?;
        assert!(fixture.store.uncertain(fixture.grant.run).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn definite_cli_spawn_error_is_recorded_as_failed() -> Result<()> {
        let home = tempfile::tempdir()?;
        let executable = home.path().join("non-executable");
        fs::write(&executable, "")?;
        let adapter = agent_harness::ClaudeHarness::new()
            .with_executable(executable)
            .with_scoped_provider(
                home.path().to_owned(),
                "https://example.invalid".into(),
                "test-only".into(),
            );
        let (fixture, worker) = agent_fixture(Arc::new(adapter)).await?;
        let error = fixture.dispatch(&worker).await.expect_err("spawn refused");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Failed));
        assert!(matches!(
            fixture.store.events(fixture.grant.run, 2).await?.last(),
            Some((_, RunEvent::Failed(_)))
        ));
        assert!(fixture.store.recover().await?.is_empty());
        assert!(fixture.store.uncertain(fixture.grant.run).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn context_and_skill_reach_fake_harness() -> Result<()> {
        let fake = Arc::new(Fake::default());
        let (fixture, worker) = agent_fixture(fake.clone()).await?;
        fixture.dispatch(&worker).await?;
        let request = fake
            .0
            .lock()
            .expect("capture")
            .take()
            .context("no request")?;
        assert_eq!(request.prompt.matches("private text").count(), 9);
        assert_eq!(request.model.as_deref(), Some("chosen"));
        assert_eq!(request.reasoning, Some(ReasoningLevel::Medium));
        assert!(
            request
                .skills
                .first()
                .is_some_and(|skill| skill.path.ends_with("/SKILL.md"))
        );
        assert!(!fixture.grant.root.join("change").exists());
        assert!(!Path::new(&request.cwd).exists());
        let events = fixture.store.events(fixture.grant.run, 2).await?;
        let Some((_, RunEvent::Succeeded { outputs, .. })) = events.last() else {
            anyhow::bail!("missing success")
        };
        let diff = worker
            .artifacts
            .lookup(
                outputs
                    .iter()
                    .find(|output| output.port == "diff")
                    .context("missing diff")?
                    .id,
            )
            .await?;
        assert!(
            String::from_utf8(worker.artifacts.read(&diff, 4096).await?)?.contains("+proposed")
        );
        Ok(())
    }
}
