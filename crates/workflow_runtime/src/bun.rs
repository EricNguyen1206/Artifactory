use super::{
    Adapter, ArtifactRef, CancellationToken, Execution, Job, Node, Service, Worker, WorkerError,
    apply_always_output_data, failure_output,
};
use crate::{
    Effect,
    broker::{Broker, BrokerRequest, Scope},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Stdio,
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command as Process,
};
use uuid::Uuid;
use workflow_core::{
    Catalog, Items, OnError,
    items::{Item, NodeOutput, item},
    n8n::n8n_ports,
    validation::NodeSchema,
};

pub(super) const IMAGE: &str =
    "oven/bun@sha256:6111acec4c5a703f2069d6e681967c047920ff2883e7e5a5e64f4ac95ddeb27f";
// Bun v1 pins its implementation in the helper. Never resolve code from a mutable installation.
const MODULE: &[u8] = include_bytes!("../../../extensions/workflow-builder/normalize.ts");
// The shim is embedded for the same reason as MODULE and is never read from a mutable location.
const SHIM: &[u8] = include_bytes!("../../../extensions/workflow-builder/n8n-shim/index.ts");
const MAX_TEXT: u64 = 1024 * 1024;
pub(crate) const CODE_NODE: &str = "n8n-nodes-base.code";
const COMMUNITY_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_MESSAGES: usize = 1000;
const MAX_REQUESTS: usize = 50;
const MAX_STDOUT: u64 = 32 * 1024 * 1024;
const MAX_MESSAGE: usize = 1000;
const MAX_OUTPUT_PORTS: usize = 16;

pub fn runtime_catalog() -> Result<Catalog> {
    let mut catalog = Catalog::default();
    catalog.register("bun", 1, workflow_core::migrated_ports("bun"))?;
    catalog.register_node(NodeSchema {
        node_type: CODE_NODE.into(),
        versions: 1..=2,
        ports: n8n_ports(CODE_NODE, 1),
        credentials: Vec::new(),
        error_output: true,
        variable_ports: false,
    })?;
    Ok(catalog)
}

/// Community packages and the Code node run only in the Docker sandbox; community node types
/// are `<package>.<node>`, which never collides with Wu kinds or `n8n-nodes-base.*`.
pub fn is_sandboxed(node: &Node) -> bool {
    node.node_type == CODE_NODE
        || (node.node_type.contains('.') && !node.node_type.starts_with("n8n-nodes-base."))
}

/// A node or bridge failure, as opposed to a worker-level one (cancel, timeout, isolation).
/// It follows the node's `on_error` setting.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct NodeFailure(String);

fn failure(message: impl Into<String>) -> anyhow::Error {
    let mut message: String = message.into();
    message.truncate(message.floor_char_boundary(MAX_MESSAGE));
    NodeFailure(message).into()
}

pub(crate) fn is_normalizer(node: &Node) -> bool {
    node.version == 1
        && node.node_type == "bun"
        && node.ports == workflow_core::migrated_ports("bun")
        && (node.configuration == serde_json::json!({"type":"bun","shape":"action"})
            || node.configuration == serde_json::json!({"type":"bun"}))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    text: String,
}

impl Worker {
    pub async fn run_bun(&self, job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>> {
        ensure!(is_normalizer(&self.grant.node), WorkerError::Denied);
        self.execute(job, cancel).await
    }

    pub(super) async fn normalize(
        &self,
        job: &Job,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        let limit = self.grant.quota.min(MAX_TEXT);
        let mut text = String::new();
        let declared = job.attempt.inputs.iter().chain(&job.attempt.flow_inputs);
        ensure!(
            job.inputs.len() == job.attempt.inputs.len() + job.attempt.flow_inputs.len(),
            WorkerError::Denied
        );
        for ((name, output), (id, _, artifact)) in declared.zip(&job.inputs) {
            ensure!(
                name == id && output.id == artifact.id && artifact.scope == job.scope,
                WorkerError::Denied
            );
            if !text.is_empty() {
                text.push('\n');
            }
            let available = limit
                .checked_sub(text.len() as u64)
                .ok_or(WorkerError::Quota)?;
            let bytes = self.artifacts.read(artifact, available).await?;
            text.push_str(std::str::from_utf8(&bytes)?);
        }
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let input = root.path().join("input");
        tokio::fs::create_dir(&input).await?;
        for (name, bytes) in [
            ("normalize.ts", MODULE),
            (
                "request.json",
                serde_json::to_vec(&Message { text })?.as_slice(),
            ),
        ] {
            let path = input.join(name);
            tokio::fs::write(&path, bytes).await?;
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).await?;
        }
        tokio::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o755)).await?;
        let binary = docker_path()?;
        let response = sandbox(binary, &input, limit, Duration::from_secs(30), cancel).await?;
        Ok(vec![
            self.artifacts
                .write(response.as_bytes(), "text/plain", limit)
                .await?,
        ])
    }
}

#[derive(Clone, Copy)]
pub(super) struct BridgeLimits {
    pub line_bytes: u64,
    pub total_bytes: u64,
    pub messages: usize,
    pub requests: usize,
}

impl BridgeLimits {
    pub(super) fn for_quota(quota: u64) -> Self {
        Self {
            line_bytes: quota.clamp(64 * 1024, 8 * 1024 * 1024),
            total_bytes: MAX_STDOUT,
            messages: MAX_MESSAGES,
            requests: MAX_REQUESTS,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum BridgeMessage {
    Request(HttpRequest),
    Log(serde::de::IgnoredAny),
    Result(Outcome),
    Error(Failure),
}

fn default_verb() -> String {
    "GET".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HttpRequest {
    method: String,
    #[serde(default = "default_verb")]
    verb: String,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    outputs: Vec<Vec<Produced>>,
}

#[derive(Deserialize)]
struct Produced {
    json: serde_json::Value,
    #[serde(default, rename = "pairedItem")]
    paired_item: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Failure {
    message: String,
}

struct Host<'a> {
    broker: &'a Broker,
    scope: Scope,
    /// Credential names the package declares, mapped to the one credential bound to the node.
    credentials: BTreeMap<String, Uuid>,
}

impl Host<'_> {
    async fn reply(&self, request: HttpRequest) -> serde_json::Value {
        match self.forward(request).await {
            Ok(response) => serde_json::json!({"response": response}),
            Err(error) => {
                let mut message = error.to_string();
                message.truncate(message.floor_char_boundary(MAX_MESSAGE));
                serde_json::json!({"response": {"error": message}})
            }
        }
    }

    async fn forward(&self, request: HttpRequest) -> Result<serde_json::Value> {
        ensure!(request.method == "http", "unsupported bridge method");
        let credential = match request.credential.as_deref() {
            None => None,
            Some(token) => Some(
                token
                    .strip_prefix("cred:")
                    .and_then(|name| self.credentials.get(name))
                    .copied()
                    .ok_or_else(|| anyhow::anyhow!("credential is not available to this node"))?,
            ),
        };
        let response = self
            .broker
            .request(
                BrokerRequest {
                    method: request.verb,
                    url: request.url,
                    headers: request.headers.into_iter().collect(),
                    body: request.body.map(String::into_bytes),
                    credential,
                },
                self.scope,
            )
            .await?;
        let body = String::from_utf8(response.body)
            .map_err(|_| anyhow::anyhow!("response body is not text"))?;
        Ok(serde_json::json!({
            "status": response.status,
            "headers": response.headers.into_iter().collect::<BTreeMap<_, _>>(),
            "body": body,
        }))
    }
}

struct Bridged {
    outputs: Vec<NodeOutput>,
}

fn produced_outputs(outcome: Outcome) -> Result<Vec<NodeOutput>> {
    ensure!(
        outcome.outputs.len() <= MAX_OUTPUT_PORTS,
        failure("node returned too many outputs")
    );
    outcome
        .outputs
        .into_iter()
        .enumerate()
        .map(|(index, produced)| {
            let items: Items = produced
                .into_iter()
                .map(|entry| {
                    ensure!(
                        entry.json.is_object(),
                        failure("node returned an item whose json is not an object")
                    );
                    let paired = entry
                        .paired_item
                        .as_ref()
                        .and_then(|value| value.as_u64().or_else(|| value["item"].as_u64()))
                        .and_then(|value| u32::try_from(value).ok());
                    Ok(Item {
                        paired_item: paired,
                        ..item(entry.json)
                    })
                })
                .collect::<Result<_>>()?;
            Ok(NodeOutput {
                port: if index == 0 {
                    "out".into()
                } else {
                    format!("out{index}")
                },
                items,
            })
        })
        .collect()
}

async fn bridge<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    output: R,
    input: &mut W,
    host: &Host<'_>,
    limits: BridgeLimits,
) -> Result<Bridged> {
    let mut reader = BufReader::new(output);
    let mut line = Vec::new();
    let (mut total, mut messages, mut requests) = (0u64, 0usize, 0usize);
    loop {
        line.clear();
        let count = (&mut reader)
            .take(limits.line_bytes + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| failure("sandbox output could not be read"))?;
        ensure!(count > 0, failure("sandbox exited without a result"));
        total += count as u64;
        ensure!(
            total <= limits.total_bytes,
            failure("sandbox output exceeds the size limit")
        );
        if line.last() != Some(&b'\n') {
            return Err(failure(if count as u64 > limits.line_bytes {
                "sandbox message exceeds the line limit"
            } else {
                "sandbox exited in the middle of a message"
            }));
        }
        line.pop();
        ensure!(
            line.len() as u64 <= limits.line_bytes,
            failure("sandbox message exceeds the line limit")
        );
        messages += 1;
        ensure!(
            messages <= limits.messages,
            failure("sandbox sent too many messages")
        );
        let message: BridgeMessage = serde_json::from_slice(&line)
            .map_err(|_| failure("sandbox sent a malformed bridge message"))?;
        match message {
            // Logs may echo broker responses, so they count toward the bridge limits and are
            // dropped: never stored, never forwarded as artifact metadata.
            BridgeMessage::Log(_) => {}
            BridgeMessage::Request(request) => {
                requests += 1;
                ensure!(
                    requests <= limits.requests,
                    failure("sandbox made too many requests")
                );
                let mut reply = serde_json::to_vec(&host.reply(request).await)?;
                reply.push(b'\n');
                input
                    .write_all(&reply)
                    .await
                    .map_err(|_| failure("sandbox closed the bridge"))?;
                input
                    .flush()
                    .await
                    .map_err(|_| failure("sandbox closed the bridge"))?;
            }
            BridgeMessage::Result(outcome) => {
                return Ok(Bridged {
                    outputs: produced_outputs(outcome)?,
                });
            }
            BridgeMessage::Error(error) => return Err(failure(error.message)),
        }
    }
}

fn uses_python(parameters: &serde_json::Value) -> bool {
    parameters["language"]
        .as_str()
        .is_some_and(|language| language.to_ascii_lowercase().starts_with("python"))
        || parameters["pythonCode"]
            .as_str()
            .is_some_and(|code| !code.trim().is_empty())
}

impl Worker {
    pub(super) async fn run_community_job(
        &self,
        execution: &mut Execution<'_>,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        execution.claim(Effect::Write).await?;
        let job = execution.job.clone();
        let (mut outputs, error) = match self.run_community(job, cancel.clone()).await {
            Ok(outputs) => (outputs, false),
            Err(error)
                if error.is::<NodeFailure>() && self.grant.node.on_error != OnError::Stop =>
            {
                (
                    vec![failure_output(&self.grant.node, &error)],
                    self.grant.node.on_error == OnError::ErrorOutput,
                )
            }
            Err(error) => return Err(error),
        };
        // A result that arrives after cancellation must not authorize any write.
        ensure!(!cancel.is_cancelled(), WorkerError::Canceled);
        if !error {
            apply_always_output_data(&self.grant.node, &mut outputs);
        }
        self.write_item_outputs(execution, outputs, error).await
    }

    pub(super) async fn run_community(
        &self,
        job: Job,
        cancel: CancellationToken,
    ) -> Result<Vec<NodeOutput>> {
        self.run_community_with(job, cancel, BridgeLimits::for_quota(self.grant.quota))
            .await
    }

    pub(super) async fn run_community_with(
        &self,
        job: Job,
        cancel: CancellationToken,
        limits: BridgeLimits,
    ) -> Result<Vec<NodeOutput>> {
        ensure!(
            matches!(self.authorize()?, Adapter::Community),
            WorkerError::Denied
        );
        let Service::Community {
            broker,
            docker: binary,
            installed,
        } = &self.service
        else {
            return Err(WorkerError::Denied.into());
        };
        let node = &self.grant.node;
        if node.node_type == CODE_NODE && uses_python(&node.parameters) {
            return Err(failure("Python code nodes are not supported"));
        }
        ensure!(!cancel.is_cancelled(), WorkerError::Canceled);
        let remaining = job
            .deadline
            .duration_since(SystemTime::now())
            .map_err(|_| WorkerError::Timeout)?
            .min(COMMUNITY_TIMEOUT);
        let mut inputs = self.item_inputs(&job).await?;
        let items = inputs.remove("in").unwrap_or_default();
        ensure!(
            items.iter().all(|entry| entry.binary.is_none()),
            failure("capability binary data is not supported by the Wu n8n shim")
        );
        // Re-hash immediately before the mount. The copy is read-only and mounted directly.
        if let Some(installed) = installed {
            let snapshot = installed.clone();
            tokio::task::spawn_blocking(move || crate::community::verify(&snapshot))
                .await?
                .map_err(|_| WorkerError::Denied)?;
        }
        let credentials: BTreeMap<String, Uuid> = match (installed, node.credential) {
            (Some(installed), Some(id)) => installed
                .credentials
                .iter()
                .map(|declared| (declared.name.clone(), id))
                .collect(),
            _ => BTreeMap::new(),
        };
        let request = serde_json::json!({
            "mode": if installed.is_some() { "community" } else { "code" },
            "entry": installed.as_ref().map(|installed| installed.entry.clone()),
            "node": {
                "id": node.id,
                "name": node.label,
                "type": node.node_type,
                "typeVersion": node.type_version,
            },
            "parameters": node.parameters,
            "items": items
                .iter()
                .map(|entry| match entry.paired_item {
                    Some(paired) => serde_json::json!({"json": entry.json, "pairedItem": paired}),
                    None => serde_json::json!({"json": entry.json}),
                })
                .collect::<Vec<_>>(),
            "credentials": credentials.keys().collect::<Vec<_>>(),
        });
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let input = root.path().join("input");
        tokio::fs::create_dir(&input).await?;
        for (name, bytes) in [
            ("shim.ts", SHIM),
            ("request.json", serde_json::to_vec(&request)?.as_slice()),
        ] {
            let path = input.join(name);
            tokio::fs::write(&path, bytes).await?;
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).await?;
        }
        if installed.is_some() {
            tokio::fs::create_dir(input.join("package")).await?;
        }
        tokio::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o755)).await?;
        if installed.is_some() {
            tokio::fs::set_permissions(
                input.join("package"),
                std::fs::Permissions::from_mode(0o555),
            )
            .await?;
        }

        let mut container = Container {
            binary,
            name: format!("wu-{}", Uuid::new_v4()),
            active: false,
        };
        let seconds = remaining.as_secs().max(1).to_string();
        let mut child = docker(binary)
            .args(run_args(
                &container.name,
                &input,
                installed.as_ref().map(|installed| installed.root.as_path()),
                &seconds,
                "/input/shim.ts",
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| WorkerError::IsolationUnavailable)?;
        container.active = true;
        let output = child.stdout.take().ok_or(WorkerError::Failed)?;
        let mut stdin = child.stdin.take().ok_or(WorkerError::Failed)?;
        let host = Host {
            broker,
            scope: Scope {
                profile: self.grant.scope.profile,
                workspace: self.grant.scope.workspace,
            },
            credentials,
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(WorkerError::Canceled.into()),
            _ = tokio::time::sleep(remaining) => Err(WorkerError::Timeout.into()),
            result = bridge(output, &mut stdin, &host, limits) => result,
        };
        drop(stdin);
        let finished = match &outcome {
            Ok(_) => matches!(
                tokio::time::timeout(Duration::from_secs(3), child.wait()).await,
                Ok(Ok(status)) if status.success()
            ),
            Err(_) => false,
        };
        if finished {
            container.active = false;
        } else {
            if let Err(error) = child.kill().await {
                eprintln!("Workflow sandbox process could not be killed: {error}");
            }
            // The first removal can race a container that is still being created.
            for attempt in 0..2 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                container.active = !matches!(
                    tokio::time::timeout(Duration::from_secs(3), container.cleanup().status()).await,
                    Ok(Ok(status)) if status.success()
                );
            }
        }
        Ok(outcome?.outputs)
    }
}

pub(super) fn docker_path() -> Result<&'static Path> {
    if cfg!(target_os = "macos") {
        Ok(Path::new(
            "/Applications/Docker.app/Contents/Resources/bin/docker",
        ))
    } else if cfg!(target_os = "linux") {
        Ok(Path::new("/usr/bin/docker"))
    } else {
        Err(WorkerError::IsolationUnavailable.into())
    }
}

pub(super) fn docker(binary: &Path) -> Process {
    let mut process = Process::new(binary);
    process
        .env_clear()
        .env("DOCKER_HOST", "unix:///var/run/docker.sock")
        .env("DOCKER_CONFIG", "/var/empty")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    process
}

/// The one place the isolation flags live. The community sandbox adds only `-i` and a
/// read-only package mount; nothing is weakened.
fn run_args(
    name: &str,
    input: &Path,
    package: Option<&Path>,
    seconds: &str,
    script: &str,
) -> Vec<String> {
    let mut args: Vec<String> = ["run", "--name", name]
        .into_iter()
        .map(String::from)
        .collect();
    if package.is_some() {
        args.push("-i".into());
    }
    args.extend(
        [
            "--rm",
            "--pull=never",
            "--network=none",
            "--log-driver=none",
            "--read-only",
            "--user=65534:65534",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=256m",
            "--memory-swap=256m",
            "--cpus=1",
            "--pids-limit=64",
            "--tmpfs=/output:size=8m,noexec,nosuid,nodev",
            "--mount",
        ]
        .map(String::from),
    );
    args.push(format!(
        "type=bind,source={},target=/input,readonly",
        input.display()
    ));
    if let Some(package) = package {
        args.push("--mount".into());
        args.push(format!(
            "type=bind,source={},target=/input/package,readonly",
            package.display()
        ));
    }
    args.extend(
        [
            "--entrypoint=/usr/bin/timeout",
            IMAGE,
            "--signal=KILL",
            seconds,
            "/usr/local/bin/bun",
            script,
        ]
        .map(String::from),
    );
    args
}

struct Container<'a> {
    binary: &'a Path,
    name: String,
    active: bool,
}

impl Container<'_> {
    fn cleanup(&self) -> Process {
        let mut command = docker(self.binary);
        command.args(["rm", "--force", &self.name]);
        command
    }
}

impl Drop for Container<'_> {
    fn drop(&mut self) {
        // Disconnecting the IPC session drops the dispatch future without polling it again.
        if self.active {
            let mut command = self.cleanup();
            tokio::spawn(async move {
                if !matches!(tokio::time::timeout(Duration::from_secs(3), command.status()).await, Ok(Ok(status)) if status.success())
                {
                    eprintln!("Workflow sandbox cleanup could not be confirmed");
                }
            });
        }
    }
}

async fn sandbox(
    binary: &Path,
    input: &Path,
    limit: u64,
    remaining: Duration,
    cancel: CancellationToken,
) -> Result<String> {
    let mut container = Container {
        binary,
        name: format!("wu-{}", Uuid::new_v4()),
        active: false,
    };
    let mut child = docker(binary)
        .args(run_args(
            &container.name,
            input,
            None,
            "30",
            "/input/normalize.ts",
        ))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| WorkerError::IsolationUnavailable)?;
    container.active = true;
    let mut response = Vec::new();
    // A JSON string can expand each input byte to a six-byte escape.
    let maximum = 6 * limit + 16;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(WorkerError::Failed)?
        .take(maximum + 1);
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(WorkerError::Canceled),
        _ = tokio::time::sleep(remaining) => Err(WorkerError::Timeout),
        result = async {
            stdout.read_to_end(&mut response).await.map_err(|_|WorkerError::Failed)?;
            if response.len() as u64 > maximum {return Err(WorkerError::Quota)}
            child.wait().await.map_err(|_| WorkerError::Failed)
        } => result,
    };
    if result.is_err() {
        child.kill().await?;
        container.active = !matches!(tokio::time::timeout(Duration::from_secs(3), container.cleanup().status()).await, Ok(Ok(status)) if status.success());
    }
    let status = result?;
    ensure!(status.success(), WorkerError::IsolationUnavailable);
    container.active = false;
    let reply: Message = serde_json::from_slice(&response).map_err(|_| WorkerError::Failed)?;
    ensure!(reply.text.len() as u64 <= limit, WorkerError::Quota);
    Ok(reply.text)
}

#[cfg(test)]
mod bun_isolation {
    use super::*;
    use crate::{
        artifacts::Scope,
        worker::{Grant, Trust},
    };
    use std::path::PathBuf;

    fn launcher(root: &Path, script: &str) -> Result<PathBuf> {
        let binary = root.join("docker");
        std::fs::write(&binary, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700))?;
        Ok(binary)
    }

    #[tokio::test]
    #[ignore = "requires local Docker and the pinned Bun image"]
    async fn real_sandbox_has_no_ambient_access() -> Result<()> {
        let root = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let input = root.path().join("input");
        std::fs::create_dir(&input)?;
        std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o755))?;
        std::fs::write(
            input.join("normalize.ts"),
            r#"
            import { accessSync, constants, existsSync, readFileSync } from "node:fs";
            if (process.getuid() === 0 || existsSync("/var/run/docker.sock") ||
                process.env.DOCKER_HOST || process.env.AWS_ACCESS_KEY_ID ||
                readFileSync("/proc/net/route","utf8").trim().split("\n").length !== 1 ||
                readFileSync("/sys/fs/cgroup/cpu.max","utf8").trim() !== "100000 100000" ||
                readFileSync("/sys/fs/cgroup/memory.max","utf8").trim() !== "268435456") process.exit(1);
            for (const path of ["/input/writable", "/tmp"]) {
                try { accessSync(path, constants.W_OK); } catch { continue; }
                process.exit(2);
            }
            await Bun.write("/output/result", "private");
            console.log(JSON.stringify({text:await Bun.file("/output/result").text()}));
        "#,
        )?;
        std::fs::set_permissions(
            input.join("normalize.ts"),
            std::fs::Permissions::from_mode(0o444),
        )?;
        std::fs::write(input.join("writable"), "must remain read only")?;
        std::fs::set_permissions(
            input.join("writable"),
            std::fs::Permissions::from_mode(0o666),
        )?;
        let response = sandbox(
            docker_path()?,
            &input,
            4096,
            Duration::from_secs(10),
            CancellationToken::new(),
        )
        .await?;
        assert_eq!(response, "private");
        assert!(!root.path().join("result").exists());
        Ok(())
    }

    #[tokio::test]
    async fn normalized_output_matches_schema() -> Result<()> {
        let root = tempfile::tempdir()?;
        for (reply, valid) in [
            (r#"{"text":"hello"}"#, true),
            (r#"{"text":42}"#, false),
            (r#"{"text":"ok","other":1}"#, false),
            (r#"{"text":"ok"}{}"#, false),
            (r#"{"text":"too long"}"#, false),
        ] {
            let binary = launcher(root.path(), &format!("echo '{reply}'"))?;
            let result = sandbox(
                &binary,
                root.path(),
                5,
                Duration::from_secs(3),
                CancellationToken::new(),
            )
            .await;
            if valid {
                assert_eq!(result?, "hello");
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn timeout_kills_child() -> Result<()> {
        let root = tempfile::tempdir()?;
        let binary = launcher(
            root.path(),
            r#"
            if [ "$1" = rm ]; then echo "$3" > "$0.cleanup"; exit 0; fi
            echo $$ > "$0.pid"
            exec /bin/sleep 20
        "#,
        )?;
        let error = sandbox(
            &binary,
            root.path(),
            5,
            // The shell must start and write its PID before the timeout kills it on busy hosts.
            Duration::from_secs(3),
            CancellationToken::new(),
        )
        .await
        .expect_err("timeout");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Timeout));
        let pid = std::fs::read_to_string(binary.with_extension("pid"))?;
        assert!(
            !Process::new("/bin/kill")
                .arg("-0")
                .arg(pid.trim())
                .stderr(Stdio::null())
                .status()
                .await?
                .success()
        );
        assert!(std::fs::read_to_string(binary.with_extension("cleanup"))?.starts_with("wu-"));
        Ok(())
    }

    #[tokio::test]
    async fn missing_isolation_blocks_start() -> Result<()> {
        let root = tempfile::tempdir()?;
        let error = sandbox(
            &root.path().join("absent"),
            root.path(),
            5,
            Duration::from_secs(3),
            CancellationToken::new(),
        )
        .await
        .expect_err("missing Docker");
        assert_eq!(
            error.downcast_ref(),
            Some(&WorkerError::IsolationUnavailable)
        );
        Ok(())
    }

    #[test]
    fn unscoped_access_denied() {
        let mut grant = Grant {
            trust: Trust::RequiresIsolation,
            id: Uuid::new_v4(),
            run: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            scope: Scope {
                profile: Uuid::new_v4(),
                workspace: Uuid::new_v4(),
            },
            root: PathBuf::from("/"),
            node: workflow_core::WorkflowGraph::template_agents_skill_loop()
                .to_v2(Uuid::new_v4())
                .expect("graph")
                .nodes
                .into_iter()
                .next()
                .expect("node"),
            endpoint: None,
            credential: None,
            quota: 4096,
        };
        grant.node.node_type = "bun".into();
        grant.node.configuration = serde_json::json!({"type":"bun"});
        assert!(grant.valid_trust());
        grant.endpoint = Some(Uuid::new_v4());
        assert!(!grant.valid_trust());
        grant.endpoint = None;
        grant.credential = Some(Uuid::new_v4());
        assert!(!grant.valid_trust());
    }
}

#[cfg(test)]
mod community_sandbox {
    use super::*;
    use crate::{
        artifacts::Scope as ArtifactScope,
        broker::AllowedEndpoint,
        community,
        credentials::{Credential, SecretStore},
        worker::{Attempt, Grant, Phase, Trust},
    };
    use anyhow::Context;
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use tokio::net::TcpListener;
    use workflow_core::{ExecutionPolicy, n8n};

    const SECRET: &str = "s3cret-value";

    struct Fixture {
        directory: tempfile::TempDir,
        worker: Worker,
        job: Job,
        docker: PathBuf,
        profile: Uuid,
    }

    fn node(node_type: &str, parameters: Value, on_error: OnError) -> Node {
        Node {
            id: "node".into(),
            label: "Node".into(),
            node_type: node_type.into(),
            version: 1,
            type_version: 1.0,
            parameters,
            on_error,
            retry_on_fail: false,
            always_output_data: false,
            credential: None,
            configuration: Value::Null,
            x: 0.0,
            y: 0.0,
            ports: n8n::n8n_ports(node_type, 1),
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
            source: None,
        }
    }

    fn launcher(root: &Path, script: &str) -> Result<PathBuf> {
        let binary = root.join("docker");
        std::fs::write(&binary, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700))?;
        Ok(binary)
    }

    const CLEANUP: &str = r#"if [ "$1" = rm ]; then echo "$3" >> "$0.cleanup"; exit 0; fi"#;

    /// `build` receives the broker so a test can allow endpoints and store credentials.
    async fn fixture(
        node: Node,
        script: &str,
        installed: Option<community::InstalledNode>,
        configure: impl FnOnce(&mut Broker),
    ) -> Result<Fixture> {
        let directory = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let docker = launcher(directory.path(), &format!("{CLEANUP}\n{script}"))?;
        let mut broker = Broker::with_secrets(directory.path(), profile, SecretStore::memory())?;
        configure(&mut broker);
        let root = directory.path().join("project");
        std::fs::create_dir(&root)?;
        let attempt = Attempt {
            id: Uuid::new_v4(),
            node: node.id.clone(),
            iteration: Default::default(),
            number: 1,
            inputs: Default::default(),
            flow_inputs: Default::default(),
            exchanges: vec![],
            async_parents: vec![],
            output_ports: vec![],
        };
        let grant = Grant {
            trust: Trust::RequiresIsolation,
            id: Uuid::new_v4(),
            run: Uuid::new_v4(),
            scope: ArtifactScope {
                profile,
                workspace: Uuid::new_v4(),
            },
            worker: Uuid::new_v4(),
            root,
            credential: node.credential,
            node,
            endpoint: None,
            quota: 1 << 20,
        };
        let job = Job {
            grant: grant.id,
            scope: grant.scope,
            run: grant.run,
            attempt,
            inputs: Vec::new(),
            deadline: SystemTime::now() + Duration::from_secs(20),
            workflow: "workflow".into(),
        };
        let service = Service::Community {
            broker,
            docker: docker.clone(),
            installed,
        };
        let worker = Worker::trusted(grant, directory.path().join("cache"), service)?;
        Ok(Fixture {
            directory,
            worker,
            job,
            docker,
            profile,
        })
    }

    fn code(on_error: OnError) -> Node {
        node(
            CODE_NODE,
            json!({"jsCode":"return $input.all();"}),
            on_error,
        )
    }

    fn files_under(path: &Path) -> usize {
        std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| {
                        if entry.path().is_dir() {
                            files_under(&entry.path())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
            .unwrap_or_default()
    }

    fn failure_message(error: &anyhow::Error) -> String {
        error
            .downcast_ref::<NodeFailure>()
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("not a node failure: {error:?}"))
    }

    #[tokio::test]
    async fn community_cancel_kills_container_and_drops_late_output() -> Result<()> {
        let fixture = fixture(
            code(OnError::Stop),
            r#"echo $$ > "$0.pid"
            sleep 1
            echo '{"result":{"outputs":[[{"json":{"late":true}}]]}}'"#,
            None,
            |_| {},
        )
        .await?;
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            canceller.cancel();
        });
        let error = fixture
            .worker
            .run_community(fixture.job.clone(), cancel.clone())
            .await
            .expect_err("canceled");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Canceled));
        let cleanup = std::fs::read_to_string(fixture.docker.with_extension("cleanup"))?;
        assert!(cleanup.lines().all(|line| line.starts_with("wu-")));

        // The full job path: the late result must not reach the artifact store.
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            canceller.cancel();
        });
        let mut execution = Execution {
            store: None,
            job: &fixture.job,
            phase: Phase::Preparing,
            reservation: None,
            core: None,
        };
        let error = fixture
            .worker
            .execute_tracking(&mut execution, cancel)
            .await
            .expect_err("canceled");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Canceled));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(files_under(&fixture.directory.path().join("cache")), 0);
        assert!(execution.core.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn cancel_before_launch_never_starts_a_container() -> Result<()> {
        let fixture = fixture(
            code(OnError::Stop),
            "echo started > \"$0.started\"",
            None,
            |_| {},
        )
        .await?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = fixture
            .worker
            .run_community(fixture.job.clone(), cancel)
            .await
            .expect_err("canceled");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Canceled));
        assert!(!fixture.docker.with_extension("started").exists());
        Ok(())
    }

    #[tokio::test]
    async fn request_outside_the_allowlist_returns_an_error_to_the_shim() -> Result<()> {
        let fixture = fixture(
            code(OnError::Stop),
            r#"printf '%s\n' '{"request":{"method":"http","verb":"GET","url":"http://127.0.0.1:9/x"}}'
            read -r reply
            printf '{"result":{"outputs":[[{"json":{"reply":%s}}]]}}\n' "$reply""#,
            None,
            |_| {},
        )
        .await?;
        let outputs = fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await?;
        let message = outputs[0].items[0].json["reply"]["response"]["error"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("allowlist"), "{message}");
        assert!(!fixture.docker.with_extension("cleanup").exists());
        Ok(())
    }

    fn fixture_package(root: &Path) -> Result<PathBuf> {
        let package = root.join("pkg");
        std::fs::create_dir_all(package.join("dist"))?;
        std::fs::write(
            package.join("package.json"),
            br#"{"name":"n8n-nodes-fixture","version":"1.0.0","n8n":{"n8nNodesApiVersion":1,"nodes":["dist/Fixture.node.js"],"credentials":[{"name":"fixtureApi","inject":{"type":"bearer"}}]}}"#,
        )?;
        std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
        Ok(package)
    }

    async fn serve_once() -> Result<(u16, tokio::task::JoinHandle<String>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return String::new();
            };
            let mut received = Vec::new();
            let mut chunk = [0u8; 4096];
            while !received.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => received.extend_from_slice(&chunk[..count]),
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .ok();
            stream.shutdown().await.ok();
            String::from_utf8_lossy(&received).into_owned()
        });
        Ok((port, server))
    }

    #[tokio::test]
    async fn broker_injects_the_secret_on_the_host_only() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let profile_root = tempfile::tempdir()?;
        let _cleanup = community::Cleanup(profile_root.path().to_path_buf());
        let package = fixture_package(staging.path())?;
        let build_profile = Uuid::new_v4();
        community::install_into(profile_root.path(), &package, build_profile)?;
        let installed = community::resolve(
            profile_root.path(),
            build_profile,
            "n8n-nodes-fixture.fixture",
        )?;
        let (port, server) = serve_once().await?;
        let credential = Uuid::new_v4();
        let mut sandboxed = node("n8n-nodes-fixture.fixture", json!({}), OnError::Stop);
        sandboxed.credential = Some(credential);
        let script = format!(
            r#"for argument in "$@"; do
              case "$argument" in
                type=bind,source=*,target=/input,readonly)
                  source=${{argument#type=bind,source=}}; source=${{source%%,*}}
                  cp "$source/request.json" "$0.request"; cp "$source/shim.ts" "$0.shim";;
              esac
            done
            cat > "$0.stdin" &
            printf '%s\n' '{{"request":{{"method":"http","verb":"GET","url":"http://127.0.0.1:{port}/x","credential":"cred:fixtureApi"}}}}'
            read -r reply
            printf '{{"result":{{"outputs":[[{{"json":{{"reply":%s}}}}]]}}}}\n' "$reply""#
        );
        let installed_types = installed.credentials.clone();
        let fixture = fixture(sandboxed, &script, Some(installed), |broker| {
            broker.allow(AllowedEndpoint {
                scheme: "http".into(),
                host: "127.0.0.1".into(),
                port,
            });
            for credential_type in installed_types {
                broker
                    .register_type(credential_type)
                    .expect("fixture credential type");
            }
        })
        .await?;
        let Service::Community { broker, .. } = &fixture.worker.service else {
            anyhow::bail!("service")
        };
        broker
            .credentials()
            .put(&Credential {
                id: credential,
                profile: fixture.profile,
                kind: "fixtureApi".into(),
                values: BTreeMap::from([("token".into(), SECRET.into())]),
                allowed_domains: Vec::new(),
            })
            .await?;
        let outputs = fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await?;
        let seen = server.await?.to_ascii_lowercase();
        assert!(seen.contains(&format!("authorization: bearer {SECRET}")));
        let reply = &outputs[0].items[0].json["reply"]["response"];
        assert_eq!(reply["status"], json!(200));
        assert_eq!(reply["body"], json!("ok"));
        let transcript = std::fs::read_to_string(fixture.docker.with_extension("stdin"))?;
        assert!(!transcript.contains(SECRET));
        let request = std::fs::read_to_string(fixture.docker.with_extension("request"))?;
        assert!(!request.contains(SECRET));
        assert!(request.contains("\"credentials\":[\"fixtureApi\"]"));
        assert_eq!(std::fs::read(fixture.docker.with_extension("shim"))?, SHIM);
        assert!(!serde_json::to_string(&outputs)?.contains(SECRET));
        Ok(())
    }

    #[tokio::test]
    async fn a_credential_the_package_did_not_declare_is_refused() -> Result<()> {
        let fixture = fixture(
            code(OnError::Stop),
            r#"printf '%s\n' '{"request":{"method":"http","verb":"GET","url":"http://127.0.0.1:9/x","credential":"cred:anything"}}'
            read -r reply
            printf '{"result":{"outputs":[[{"json":{"reply":%s}}]]}}\n' "$reply""#,
            None,
            |_| {},
        )
        .await?;
        let outputs = fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await?;
        let message = outputs[0].items[0].json["reply"]["response"]["error"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("credential"), "{message}");
        Ok(())
    }

    #[tokio::test]
    async fn digest_is_verified_before_every_launch() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let profile_root = tempfile::tempdir()?;
        let _cleanup = community::Cleanup(profile_root.path().to_path_buf());
        let package = fixture_package(staging.path())?;
        let profile = Uuid::new_v4();
        community::install_into(profile_root.path(), &package, profile)?;
        let installed =
            community::resolve(profile_root.path(), profile, "n8n-nodes-fixture.fixture")?;
        let entry = installed.root.join("dist/Fixture.node.js");
        let fixture = fixture(
            node("n8n-nodes-fixture.fixture", json!({}), OnError::Stop),
            "echo launched > \"$0.launched\"\necho '{\"result\":{\"outputs\":[[]]}}'",
            Some(installed),
            |_| {},
        )
        .await?;
        fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await?;
        assert!(fixture.docker.with_extension("launched").exists());
        std::fs::remove_file(fixture.docker.with_extension("launched"))?;
        std::fs::set_permissions(
            entry.parent().context("parent")?,
            std::fs::Permissions::from_mode(0o755),
        )?;
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o644))?;
        std::fs::write(&entry, "module.exports = {tampered:true}")?;
        let error = fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await
            .expect_err("tampered");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert!(!fixture.docker.with_extension("launched").exists());
        Ok(())
    }

    #[tokio::test]
    async fn malformed_and_oversized_bridge_lines_kill_the_container() -> Result<()> {
        for (script, expected) in [
            ("echo 'not json'", "malformed"),
            ("echo '{\"unknown\":1}'", "malformed"),
            (
                "head -c 5000 /dev/zero | tr '\\0' 'a'; echo",
                "message exceeds",
            ),
        ] {
            let fixture = fixture(
                code(OnError::Stop),
                &format!("echo $$ > \"$0.pid\"\n{script}\nexec sleep 20"),
                None,
                |_| {},
            )
            .await?;
            let limits = BridgeLimits {
                line_bytes: 1024,
                ..BridgeLimits::for_quota(fixture.worker.grant.quota)
            };
            let error = fixture
                .worker
                .run_community_with(fixture.job.clone(), CancellationToken::new(), limits)
                .await
                .expect_err("bridge failure");
            assert!(failure_message(&error).contains(expected), "{error:?}");
            let pid = std::fs::read_to_string(fixture.docker.with_extension("pid"))?;
            assert!(
                !Process::new("/bin/kill")
                    .arg("-0")
                    .arg(pid.trim())
                    .stderr(Stdio::null())
                    .status()
                    .await?
                    .success()
            );
            assert!(fixture.docker.with_extension("cleanup").exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn bridge_message_and_request_counts_are_bounded() -> Result<()> {
        let fixture = fixture(
            code(OnError::Stop),
            "for i in 1 2 3 4 5 6; do echo '{\"log\":\"x\"}'; done\nexec sleep 20",
            None,
            |_| {},
        )
        .await?;
        let limits = BridgeLimits {
            messages: 3,
            ..BridgeLimits::for_quota(fixture.worker.grant.quota)
        };
        let error = fixture
            .worker
            .run_community_with(fixture.job.clone(), CancellationToken::new(), limits)
            .await
            .expect_err("too many messages");
        assert!(failure_message(&error).contains("too many messages"));

        let fixture = fixture_requests().await?;
        let limits = BridgeLimits {
            requests: 1,
            ..BridgeLimits::for_quota(fixture.worker.grant.quota)
        };
        let error = fixture
            .worker
            .run_community_with(fixture.job.clone(), CancellationToken::new(), limits)
            .await
            .expect_err("too many requests");
        assert!(failure_message(&error).contains("too many requests"));
        Ok(())
    }

    async fn fixture_requests() -> Result<Fixture> {
        fixture(
            code(OnError::Stop),
            r#"for i in 1 2; do
              printf '%s\n' '{"request":{"method":"http","verb":"GET","url":"http://127.0.0.1:9/x"}}'
              read -r reply
            done
            exec sleep 20"#,
            None,
            |_| {},
        )
        .await
    }

    #[test]
    fn sandbox_flags_are_at_least_as_strict_as_run_bun() {
        let input = Path::new("/tmp/input");
        let package = Path::new("/tmp/package");
        let bun = run_args("wu-1", input, None, "30", "/input/normalize.ts");
        let community = run_args("wu-1", input, Some(package), "60", "/input/shim.ts");
        for flag in &bun[..bun.len() - 3] {
            assert!(community.contains(flag), "community lacks {flag}");
        }
        assert!(community.contains(&"--network=none".to_owned()));
        assert!(community.contains(&"--read-only".to_owned()));
        assert!(community.contains(&"--cap-drop=ALL".to_owned()));
        assert!(community.contains(&"--user=65534:65534".to_owned()));
        assert!(community.contains(&"--pids-limit=64".to_owned()));
        assert!(
            community.iter().any(|argument| argument
                == "type=bind,source=/tmp/package,target=/input/package,readonly")
        );
        assert!(
            !community
                .iter()
                .any(|argument| argument.contains("source=/tmp/package")
                    && !argument.ends_with(",readonly"))
        );
        assert!(
            !community
                .iter()
                .any(|argument| argument.starts_with("--env") || argument == "-e")
        );
        assert_eq!(
            community
                .iter()
                .filter(|argument| *argument == "--mount")
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn python_code_is_rejected_by_name() -> Result<()> {
        let fixture = fixture(
            node(
                CODE_NODE,
                json!({"language":"python","pythonCode":"print(1)"}),
                OnError::Stop,
            ),
            "echo launched > \"$0.launched\"",
            None,
            |_| {},
        )
        .await?;
        let error = fixture
            .worker
            .run_community(fixture.job.clone(), CancellationToken::new())
            .await
            .expect_err("python");
        assert_eq!(
            failure_message(&error),
            "Python code nodes are not supported"
        );
        assert!(!fixture.docker.with_extension("launched").exists());
        Ok(())
    }

    #[tokio::test]
    async fn disabled_code_node_passes_items_through_without_launching_the_sandbox() -> Result<()> {
        let mut disabled = code(OnError::Stop);
        disabled.source = Some(json!({"disabled": true}));
        let mut fixture =
            fixture(disabled, "echo launched > \"$0.launched\"", None, |_| {}).await?;
        let input = serde_json::to_vec(&json!({"items": [{"json": {"a": 1}}]}))?;
        let artifact = fixture
            .worker
            .artifacts
            .write(input.as_slice(), "application/json", 1 << 20)
            .await?;
        fixture.job.inputs = vec![("in".into(), "in".into(), artifact)];
        let mut execution = Execution {
            store: None,
            job: &fixture.job,
            phase: Phase::Preparing,
            reservation: None,
            core: None,
        };
        let artifacts = fixture
            .worker
            .execute_tracking(&mut execution, CancellationToken::new())
            .await?;
        let report = execution.core.take().context("core report")?;
        assert_eq!(report.ports, ["out"]);
        let bytes = fixture
            .worker
            .artifacts
            .read(&artifacts[0], 1 << 20)
            .await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?["items"][0]["json"],
            json!({"a": 1})
        );
        assert!(!fixture.docker.with_extension("launched").exists());
        Ok(())
    }

    #[tokio::test]
    async fn missing_docker_blocks_sandboxed_nodes_with_a_reason() -> Result<()> {
        let fixture = fixture(code(OnError::Stop), "exit 0", None, |_| {}).await?;
        std::fs::remove_file(&fixture.docker)?;
        let error = fixture.worker.check_authorization().expect_err("blocked");
        assert_eq!(
            error.downcast_ref(),
            Some(&WorkerError::IsolationUnavailable)
        );
        assert!(
            WorkerError::IsolationUnavailable
                .to_string()
                .contains("Docker")
        );
        Ok(())
    }

    #[tokio::test]
    async fn code_node_needs_the_sandbox_trust_and_never_runs_as_core() -> Result<()> {
        let fixture = fixture(code(OnError::Stop), "exit 0", None, |_| {}).await?;
        assert!(fixture.worker.grant.valid_trust());
        let mut trusted = fixture.worker.grant.clone();
        trusted.trust = Trust::Trusted;
        assert!(!trusted.valid_trust());
        assert!(!crate::worker::is_core_node(&fixture.worker.grant.node));
        let catalog = crate::worker::runtime_catalog()?;
        assert!(catalog.resolves(&fixture.worker.grant.node));
        Ok(())
    }

    #[tokio::test]
    async fn job_writes_outputs_and_routes_node_errors() -> Result<()> {
        let fixture = fixture(
            code(OnError::ErrorOutput),
            r#"echo '{"log":"hello"}'
            echo '{"result":{"outputs":[[{"json":{"a":1}}],[{"json":{"b":2}}]]}}'"#,
            None,
            |_| {},
        )
        .await?;
        let mut execution = Execution {
            store: None,
            job: &fixture.job,
            phase: Phase::Preparing,
            reservation: None,
            core: None,
        };
        let artifacts = fixture
            .worker
            .execute_tracking(&mut execution, CancellationToken::new())
            .await?;
        let report = execution.core.take().context("report")?;
        assert_eq!(report.ports, ["out", "out1"]);
        assert!(!report.error);
        assert_eq!(artifacts.len(), 2);

        let failing = fixture_with_script(
            OnError::ErrorOutput,
            r#"echo '{"error":{"message":"boom"}}'"#,
        )
        .await?;
        let mut execution = Execution {
            store: None,
            job: &failing.job,
            phase: Phase::Preparing,
            reservation: None,
            core: None,
        };
        let artifacts = failing
            .worker
            .execute_tracking(&mut execution, CancellationToken::new())
            .await?;
        let report = execution.core.take().context("report")?;
        assert_eq!(report.ports, ["error"]);
        assert!(report.error);
        let bytes = failing.worker.artifacts.read(&artifacts[0], 4096).await?;
        assert!(String::from_utf8(bytes)?.contains("boom"));

        let stopping =
            fixture_with_script(OnError::Stop, r#"echo '{"error":{"message":"boom"}}'"#).await?;
        let mut execution = Execution {
            store: None,
            job: &stopping.job,
            phase: Phase::Preparing,
            reservation: None,
            core: None,
        };
        assert!(
            stopping
                .worker
                .execute_tracking(&mut execution, CancellationToken::new())
                .await
                .is_err()
        );
        Ok(())
    }

    async fn fixture_with_script(on_error: OnError, script: &str) -> Result<Fixture> {
        fixture(code(on_error), script, None, |_| {}).await
    }

    #[tokio::test]
    async fn production_launcher_is_the_real_docker_binary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let service = crate::worker::community_service(
            directory.path(),
            Uuid::new_v4(),
            &code(OnError::Stop),
        )?;
        let Service::Community {
            docker, installed, ..
        } = service
        else {
            anyhow::bail!("service")
        };
        assert_eq!(docker, docker_path()?);
        assert!(installed.is_none());
        Ok(())
    }
}
