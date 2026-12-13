use super::{
    ArtifactRef, CancellationToken, Effect, Execution, Job, Node, Phase, Process, Scope, Service,
    Stdio, Worker, WorkerError, scoped_file,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;
use workflow_core::{Binding, Port, PortDirection, PortType};

pub const EXTERNAL: [&str; 7] = ["http", "n8n", "mcp", "cli", "python", "url", "s3"];

pub fn supports(kind: &str) -> bool {
    matches!(kind, "document" | "context-bucket") || EXTERNAL.contains(&kind)
}

pub(super) fn ports(kind: &str) -> Vec<Port> {
    let mut ports = workflow_core::migrated_ports(kind);
    if kind == "context-bucket" {
        for (index, name) in ["task", "thread", "iteration", "prior"]
            .into_iter()
            .enumerate()
        {
            ports.insert(
                index + 1,
                Port {
                    name: name.into(),
                    direction: PortDirection::Input,
                    kind: PortType::Text,
                    required: false,
                },
            );
        }
    }
    ports
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    #[serde(rename = "type")]
    pub kind: String,
    pub scope: Scope,
    pub endpoint: Uuid,
    pub credential: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
pub enum Target {
    Http {
        url: String,
        bearer: Option<String>,
    },
    N8n {
        url: String,
        bearer: String,
    },
    Mcp {
        url: String,
        bearer: Option<String>,
        tool: String,
    },
    Cli {
        executable: PathBuf,
    },
    Python {
        executable: PathBuf,
        script: PathBuf,
    },
    Url {
        url: String,
    },
    S3 {
        presigned_url: String,
    },
}

impl Target {
    fn kind(&self) -> &'static str {
        match self {
            Self::Http { .. } => "http",
            Self::N8n { .. } => "n8n",
            Self::Mcp { .. } => "mcp",
            Self::Cli { .. } => "cli",
            Self::Python { .. } => "python",
            Self::Url { .. } => "url",
            Self::S3 { .. } => "s3",
        }
    }

    fn bearer(&self) -> Option<&str> {
        match self {
            Self::Http { bearer, .. } | Self::Mcp { bearer, .. } => bearer.as_deref(),
            Self::N8n { bearer, .. } => Some(bearer),
            _ => None,
        }
    }

    fn url(&self) -> Option<&str> {
        match self {
            Self::Http { url, .. }
            | Self::N8n { url, .. }
            | Self::Mcp { url, .. }
            | Self::Url { url } => Some(url),
            Self::S3 { presigned_url } => Some(presigned_url),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Registration {
    reference: Reference,
    target: Target,
}

impl Registration {
    #[cfg(any(target_os = "macos", test))]
    fn new(scope: Scope, target: Target) -> Result<Self> {
        let authenticated = target.bearer().is_some() || matches!(target, Target::S3 { .. });
        let reference = Reference {
            kind: target.kind().into(),
            scope,
            endpoint: Uuid::new_v4(),
            credential: authenticated.then(Uuid::new_v4),
        };
        let registration = Self { reference, target };
        registration.check()?;
        Ok(registration)
    }

    fn check(&self) -> Result<()> {
        let target = &self.target;
        ensure!(
            !self.reference.scope.profile.is_nil()
                && !self.reference.scope.workspace.is_nil()
                && target.kind() == self.reference.kind,
            WorkerError::Denied
        );
        ensure!(
            self.reference.credential.is_some()
                == (target.bearer().is_some() || matches!(target, Target::S3 { .. })),
            WorkerError::Denied
        );
        if let Some(address) = target.url() {
            let url = url::Url::parse(address).map_err(|_| WorkerError::Denied)?;
            if matches!(target, Target::S3 { .. }) {
                let mut signatures = url
                    .query_pairs()
                    .filter(|(name, _)| name == "X-Amz-Signature");
                ensure!(
                    url.path().len() > 1
                        && signatures
                            .next()
                            .is_some_and(|(_, value)| !value.is_empty())
                        && signatures.next().is_none(),
                    WorkerError::Denied
                );
            }
            let loopback = match url.host() {
                Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                _ => false,
            };
            ensure!(
                url.has_host()
                    && (url.scheme() == "https" || url.scheme() == "http" && loopback)
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && (url.query().is_none() || matches!(target, Target::S3 { .. })),
                WorkerError::Denied
            );
        }
        if let Some(token) = target.bearer() {
            ensure!(
                !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()),
                WorkerError::Denied
            );
        }
        match target {
            Target::Mcp { tool, .. } => ensure!(
                !tool.is_empty()
                    && tool.len() <= 128
                    && tool
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)),
                WorkerError::Denied
            ),
            Target::Cli { executable } | Target::Python { executable, .. } => {
                ensure!(
                    executable.is_absolute()
                        && executable.is_file()
                        && rustix::fs::access(executable, rustix::fs::Access::EXEC_OK).is_ok(),
                    WorkerError::Denied
                );
                if let Target::Python { script, .. } = target {
                    ensure!(
                        script.is_absolute() && script.is_file(),
                        WorkerError::Denied
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn service_name(scope: Scope) -> String {
    format!("Wu.Workflow.Adapters.{}.{}", scope.profile, scope.workspace)
}

/// Register only a trusted, fixed target approved for this workspace. CLI and Python run as the host user.
#[cfg(target_os = "macos")]
pub async fn register(scope: Scope, target: Target) -> Result<Reference> {
    tokio::task::spawn_blocking(move || {
        let registration = Registration::new(scope, target)?;
        security_framework::passwords::set_generic_password(
            &service_name(scope),
            &registration.reference.endpoint.to_string(),
            &serde_json::to_vec(&registration)?,
        )
        .map_err(|_| WorkerError::Denied)?;
        Ok(registration.reference)
    })
    .await?
}

#[cfg(target_os = "macos")]
pub(crate) async fn resolve(reference: Reference) -> Result<Service> {
    tokio::task::spawn_blocking(move || {
        let bytes = security_framework::passwords::get_generic_password(
            &service_name(reference.scope),
            &reference.endpoint.to_string(),
        )
        .map_err(|_| WorkerError::Denied)?;
        let registration: Registration =
            serde_json::from_slice(&bytes).map_err(|_| WorkerError::Denied)?;
        ensure!(registration.reference == reference, WorkerError::Denied);
        Ok(Service::External(registration))
    })
    .await?
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn resolve(_: Reference) -> Result<Service> {
    Err(WorkerError::Denied.into())
}

pub fn validate(node: &Node, scope: Scope) -> Result<Option<Reference>> {
    let kind = node.node_type.as_str();
    ensure!(
        node.version == 1 && node.ports == ports(kind) && node.configuration["type"] == kind,
        WorkerError::Denied
    );
    let config = &node.configuration;
    match kind {
        "document" => {
            let path = config["path"]
                .as_str()
                .ok_or(WorkerError::InputUnavailable)?;
            ensure!(
                !path.is_empty()
                    && Path::new(path)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                    && config == &json!({"type":kind,"path":path}),
                WorkerError::Denied
            );
        }
        "context-bucket" => {
            ensure!(
                config.as_object().is_some_and(|fields| fields.iter().all(
                    |(key, value)| matches!(key.as_str(), "type" | "task" | "thread")
                        && value.is_string()
                )),
                WorkerError::Denied
            );
            for (name, binding) in &node.bindings {
                match (name.as_str(), binding) {
                    ("task", Binding::Task) | ("thread", Binding::ThreadSummary) => ensure!(
                        config[name]
                            .as_str()
                            .is_some_and(|text| !text.trim().is_empty()),
                        WorkerError::InputUnavailable
                    ),
                    ("iteration", Binding::Iteration) | ("prior", Binding::Output { .. }) => {}
                    _ => return Err(WorkerError::Denied.into()),
                }
            }
        }
        _ => {
            let reference: Reference =
                serde_json::from_value(config.clone()).map_err(|_| WorkerError::Denied)?;
            ensure!(
                EXTERNAL.contains(&kind)
                    && reference.scope == scope
                    && !reference.endpoint.is_nil()
                    && !reference.credential.is_some_and(|id| id.is_nil())
                    && config == &serde_json::to_value(&reference)?,
                WorkerError::Denied
            );
            match kind {
                "n8n" | "s3" => ensure!(reference.credential.is_some(), WorkerError::Denied),
                "cli" | "python" | "url" => {
                    ensure!(reference.credential.is_none(), WorkerError::Denied)
                }
                _ => {}
            }
            return Ok(Some(reference));
        }
    }
    Ok(None)
}

#[derive(Serialize)]
struct Payload<'a> {
    attempt: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    iteration: Option<&'a BTreeMap<String, u32>>,
    inputs: Vec<Input<'a>>,
}

#[derive(Serialize)]
struct Input<'a> {
    source: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    binding: Option<&'a str>,
    artifact: Uuid,
    revision: u64,
    text: String,
}
impl Worker {
    pub async fn invoke_adapter(
        &self,
        job: Job,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        ensure!(supports(&self.grant.node.node_type), WorkerError::Denied);
        self.execute(job, cancel).await
    }

    pub(super) fn authorize_adapter(&self) -> Result<()> {
        let grant = &self.grant;
        match (validate(&grant.node, grant.scope)?, &self.service) {
            (Some(reference), Service::External(registration)) => {
                ensure!(
                    reference == registration.reference
                        && grant.endpoint == Some(reference.endpoint)
                        && grant.credential == reference.credential,
                    WorkerError::Denied
                );
                registration.check()?;
            }
            (None, Service::None) => ensure!(
                grant.endpoint.is_none() && grant.credential.is_none(),
                WorkerError::Denied
            ),
            _ => return Err(WorkerError::Denied.into()),
        }
        Ok(())
    }

    async fn payload(&self, job: &Job, limit: u64) -> Result<Vec<u8>> {
        let node = &self.grant.node;
        let attempt = &job.attempt;
        let mut inputs = Vec::new();
        let mut remaining = limit;
        ensure!(
            job.inputs.len() == attempt.inputs.len() + attempt.flow_inputs.len(),
            WorkerError::Denied
        );
        for (index, ((key, output), (source, label, artifact))) in attempt
            .inputs
            .iter()
            .chain(&attempt.flow_inputs)
            .zip(&job.inputs)
            .enumerate()
        {
            ensure!(
                key == source && output.id == artifact.id && artifact.scope == job.scope,
                WorkerError::Denied
            );
            let bytes = self.artifacts.read(artifact, remaining).await?;
            remaining -= artifact.size;
            let text = String::from_utf8(bytes).map_err(|_| WorkerError::InputUnavailable)?;
            let binding = (index < attempt.inputs.len()).then_some(key.as_str());
            let source = if binding.is_some() { label } else { source };
            inputs.push(Input {
                source,
                binding,
                artifact: artifact.id,
                revision: output.revision,
                text,
            });
        }
        if let Some(Binding::Output { revision, .. }) = node.bindings.get("prior") {
            ensure!(
                attempt
                    .inputs
                    .get("prior")
                    .is_some_and(|output| output.revision == *revision),
                WorkerError::InputUnavailable
            );
        }
        let bound = |key: &str| {
            node.bindings
                .get(key)
                .and_then(|_| node.configuration[key].as_str())
        };
        let bytes = serde_json::to_vec(&Payload {
            attempt: attempt.id,
            task: bound("task"),
            thread: bound("thread"),
            iteration: node
                .bindings
                .contains_key("iteration")
                .then_some(&attempt.iteration),
            inputs,
        })?;
        ensure!(bytes.len() as u64 <= limit, WorkerError::Quota);
        Ok(bytes)
    }

    pub(super) async fn run_adapter(
        &self,
        execution: &mut Execution<'_>,
    ) -> Result<Vec<ArtifactRef>> {
        let limit = self.grant.quota.min(1024 * 1024);
        let node = &self.grant.node;
        if node.node_type == "document" {
            execution.claim(Effect::Idempotent).await?;
            let path = node.configuration["path"]
                .as_str()
                .ok_or(WorkerError::Denied)?;
            let file = scoped_file(&self.grant.root, Path::new(path))
                .map_err(|_| WorkerError::InputUnavailable)?;
            return Ok(vec![self.artifacts.write(file, "text/plain", limit).await?]);
        }
        let bytes = if node.node_type == "context-bucket" {
            execution.claim(Effect::Idempotent).await?;
            self.payload(execution.job, limit).await?
        } else {
            let Service::External(registration) = &self.service else {
                return Err(WorkerError::Denied.into());
            };
            let target = &registration.target;
            let read = matches!(target, Target::Url { .. } | Target::S3 { .. });
            let body = if read {
                Vec::new()
            } else {
                self.payload(execution.job, limit).await?
            };
            match target {
                Target::Cli { executable } => {
                    process(executable, None, body, limit, execution).await?
                }
                Target::Python { executable, script } => {
                    process(executable, Some(script), body, limit, execution).await?
                }
                _ => request(target, body, limit, execution).await?,
            }
        };
        ensure!(bytes.len() as u64 <= limit, WorkerError::Quota);
        std::str::from_utf8(&bytes).map_err(|_| WorkerError::Failed)?;
        let output = self
            .artifacts
            .write(bytes.as_slice(), "text/plain", limit)
            .await?;
        execution.phase = Phase::Claimed;
        Ok(vec![output])
    }
}

async fn request(
    target: &Target,
    body: Vec<u8>,
    limit: u64,
    execution: &mut Execution<'_>,
) -> Result<Vec<u8>> {
    static CLIENT: tokio::sync::OnceCell<reqwest::Client> = tokio::sync::OnceCell::const_new();
    let client = CLIENT
        .get_or_try_init(|| async {
            let client = tokio::task::spawn_blocking(|| {
                reqwest::Client::builder()
                    .redirect_policy(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .pool_max_idle_per_host(0)
                    .build()
            })
            .await??;
            Ok::<_, anyhow::Error>(client)
        })
        .await?;
    let url = target.url().ok_or(WorkerError::Denied)?;
    let read = matches!(target, Target::Url { .. } | Target::S3 { .. });
    let mut request = if read {
        client.get(url)
    } else {
        let body = if let Target::Mcp { tool, .. } = target {
            let arguments: Value = serde_json::from_slice(&body)?;
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0",
                "id":1,
                "method":"tools/call",
                "params":{"name":tool,"arguments":arguments}
            }))?
        } else {
            body
        };
        ensure!(body.len() as u64 <= limit, WorkerError::Quota);
        client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(body)
    };
    if let Some(token) = target.bearer() {
        request = request.bearer_auth(token);
    }
    let request = request.build()?;
    if read {
        execution.claim(Effect::Idempotent).await?;
    } else {
        execution.claim(Effect::Write).await?;
        execution.phase = Phase::WriteStarted;
    }
    let mut response = client.execute(request).await.map_err(|error| {
        if error.is_connect() {
            execution.phase = Phase::Claimed;
            WorkerError::Unavailable
        } else if read {
            WorkerError::Failed
        } else {
            WorkerError::Uncertain
        }
    })?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403) {
        execution.phase = Phase::Claimed;
        return Err(WorkerError::Authentication.into());
    }
    ensure!(!status.is_redirection(), WorkerError::Denied);
    ensure!(
        status.is_success(),
        if read {
            WorkerError::Failed
        } else {
            WorkerError::Uncertain
        }
    );
    ensure!(
        response.content_length().is_none_or(|size| size <= limit),
        WorkerError::Quota
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            (bytes.len() + chunk.len()) as u64 <= limit,
            WorkerError::Quota
        );
        bytes.extend_from_slice(&chunk);
    }
    let output = match target {
        Target::N8n { .. } => {
            #[derive(Deserialize)]
            struct Reply {
                output: String,
            }
            serde_json::from_slice::<Reply>(&bytes)?.output.into_bytes()
        }
        Target::Mcp { .. } => {
            let response: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                response["jsonrpc"] == "2.0"
                    && response["id"] == 1
                    && response.get("error").is_none()
                    && response["result"]["isError"] != true
                    && response["result"]["content"].is_array(),
                WorkerError::Failed
            );
            serde_json::to_vec(&response["result"]["content"])?
        }
        _ => bytes,
    };
    let signature = if matches!(target, Target::S3 { .. }) {
        url::Url::parse(url)?
            .query_pairs()
            .find(|(key, _)| key == "X-Amz-Signature")
            .map(|(_, value)| value.into_owned())
    } else {
        None
    };
    if let Some(token) = target.bearer().or(signature.as_deref()) {
        ensure!(
            !std::str::from_utf8(&output)?.contains(token),
            WorkerError::Denied
        );
    }
    Ok(output)
}

struct ProcessGroup(rustix::process::Pid);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Err(error) =
            rustix::process::kill_process_group(self.0, rustix::process::Signal::KILL)
            && error != rustix::io::Errno::SRCH
        {
            eprintln!("Workflow tool cleanup could not be confirmed");
        }
    }
}

async fn process(
    executable: &Path,
    script: Option<&Path>,
    body: Vec<u8>,
    limit: u64,
    execution: &mut Execution<'_>,
) -> Result<Vec<u8>> {
    let home = tempfile::tempdir()?;
    let mut command = Process::new(executable);
    command
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(script) = script {
        command.args(["-I", "-S", "-B"]).arg(script);
    }
    execution.claim(Effect::Write).await?;
    let mut child = command.spawn()?;
    execution.phase = Phase::WriteStarted;
    let _group = ProcessGroup(
        child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32))
            .ok_or(WorkerError::Failed)?,
    );
    let mut stdin = child.stdin.take().ok_or(WorkerError::Failed)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(WorkerError::Failed)?
        .take(limit + 1);
    let mut bytes = Vec::new();
    tokio::try_join!(
        async move { stdin.write_all(&body).await.map_err(anyhow::Error::from) },
        async {
            stdout.read_to_end(&mut bytes).await?;
            ensure!(bytes.len() as u64 <= limit, WorkerError::Quota);
            Ok(())
        }
    )?;
    ensure!(child.wait().await?.success(), WorkerError::Failed);
    Ok(bytes)
}
#[cfg(test)]
mod adapter_contract {
    use super::super::{Grant, Trust};
    use super::*;
    use anyhow::Context;
    use std::time::{Duration, SystemTime};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use workflow_core::{Attempt, ExecutionPolicy};

    fn fixture(root: &Path, target: Target) -> Result<(Worker, Job)> {
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let registration = Registration::new(scope, target)?;
        let reference = registration.reference.clone();
        let name = reference.kind.as_str();
        let node = Node {
            id: "adapter".into(),
            label: "Test".into(),
            node_type: name.into(),
            version: 1,
            configuration: serde_json::to_value(&reference)?,
            x: 0.,
            y: 0.,
            ports: workflow_core::migrated_ports(name),
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
        };
        let grant = Grant {
            trust: Trust::Trusted,
            id: Uuid::new_v4(),
            run: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            scope,
            root: root.into(),
            node,
            endpoint: Some(reference.endpoint),
            credential: reference.credential,
            quota: 512,
        };
        let job = Job {
            grant: grant.id,
            scope,
            run: grant.run,
            attempt: Attempt {
                id: Uuid::new_v4(),
                node: "adapter".into(),
                iteration: Default::default(),
                inputs: Default::default(),
                flow_inputs: Default::default(),
                number: 1,
                exchanges: vec![],
                async_parents: vec![],
            },
            inputs: vec![],
            deadline: SystemTime::now() + Duration::from_secs(5),
        };
        Ok((
            Worker::trusted(grant, root.join("cache"), Service::External(registration))?,
            job,
        ))
    }

    async fn server(
        reply: &'static str,
    ) -> Result<(String, tokio::task::JoinHandle<Result<String>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/hook", listener.local_addr()?);
        let capture = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut request = Vec::new();
            loop {
                request.push(socket.read_u8().await?);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let headers = String::from_utf8(request)?;
            let size = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap_or("0")
                .parse()?;
            let mut body = vec![0; size];
            socket.read_exact(&mut body).await?;
            if reply.is_empty() {
                socket.read_to_end(&mut Vec::new()).await?;
            } else {
                socket.write_all(reply.as_bytes()).await?;
            }
            Ok(headers + &String::from_utf8(body)?)
        });
        Ok((address, capture))
    }

    fn webhook(url: String) -> Target {
        Target::N8n {
            url,
            bearer: "fake-only".into(),
        }
    }

    #[tokio::test]
    async fn n8n_unavailable_native_ok() -> Result<()> {
        let root = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (mut worker, job) = fixture(
            root.path(),
            webhook(format!("http://{}", listener.local_addr()?)),
        )?;
        drop(listener);
        assert!(
            worker
                .invoke_adapter(job.clone(), CancellationToken::new())
                .await
                .is_err()
        );
        worker.service = Service::None;
        worker.grant.node.node_type = "context_file".into();
        worker.grant.node.configuration = serde_json::json!({"type":"context_file","path":"local"});
        worker.grant.endpoint = None;
        worker.grant.credential = None;
        std::fs::write(root.path().join("local"), "works")?;
        let output = worker.execute(job, CancellationToken::new()).await?;
        assert_eq!(
            worker
                .artifacts
                .read(output.first().context("file")?, 512)
                .await?,
            b"works"
        );
        Ok(())
    }

    #[tokio::test]
    async fn webhook_timeout_visible() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) = server("").await?;
        let (worker, mut job) = fixture(root.path(), webhook(url))?;
        job.deadline = SystemTime::now() + Duration::from_secs(2);
        let error = worker
            .invoke_adapter(job, CancellationToken::new())
            .await
            .expect_err("timeout");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Timeout));
        assert!(
            tokio::time::timeout(Duration::from_secs(2), capture)
                .await???
                .contains("POST /hook")
        );
        Ok(())
    }

    #[tokio::test]
    async fn bad_auth_redacted() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) =
            server("HTTP/1.1 401 Unauthorized\r\nContent-Length: 9\r\n\r\nfake-only").await?;
        let (worker, job) = fixture(root.path(), webhook(url))?;
        assert!(!serde_json::to_string(&worker.grant)?.contains("fake-only"));
        let error = worker
            .invoke_adapter(job, CancellationToken::new())
            .await
            .expect_err("auth");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Authentication));
        assert!(!format!("{error:?}").contains("fake-only"));
        assert!(capture.await??.contains("authorization: Bearer fake-only"));
        Ok(())
    }

    #[tokio::test]
    async fn undeclared_tool_denied() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) = server("").await?;
        let (mut worker, job) = fixture(
            root.path(),
            Target::Mcp {
                url,
                bearer: None,
                tool: "list".into(),
            },
        )?;
        worker.grant.node.configuration["tool"] = "other".into();
        let error = worker
            .invoke_adapter(job, CancellationToken::new())
            .await
            .expect_err("undeclared");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        capture.abort();
        Ok(())
    }

    #[tokio::test]
    async fn oversized_response_rejected() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) =
            server("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nabcdef\r\n0\r\n\r\n")
                .await?;
        let (mut worker, job) = fixture(root.path(), Target::Url { url })?;
        worker.grant.quota = 5;
        let error = worker
            .invoke_adapter(job, CancellationToken::new())
            .await
            .expect_err("quota");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Quota));
        capture.await??;
        Ok(())
    }

    #[tokio::test]
    async fn redirect_and_credential_echo_rejected() -> Result<()> {
        let root = tempfile::tempdir()?;
        for reply in [
            "HTTP/1.1 307 Redirect\r\nLocation: http://127.0.0.1:1/other\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"output\":\"fake-only\"}",
        ] {
            let (url, capture) = server(reply).await?;
            let (worker, job) = fixture(root.path(), webhook(url))?;
            let error = worker
                .invoke_adapter(job, CancellationToken::new())
                .await
                .expect_err("unsafe response");
            assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
            capture.await??;
        }
        Ok(())
    }

    #[tokio::test]
    async fn posted_inputs_and_output_mapping() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) = server(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"output\":\"mapped\",\"extra\":false}",
        )
        .await?;
        let (worker, mut job) = fixture(root.path(), webhook(url))?;
        let input = worker
            .artifacts
            .write(b"prior result".as_slice(), "text/plain", 512)
            .await?;
        let id = input.id;
        job.attempt.flow_inputs.insert(
            "document".into(),
            workflow_core::OutputRef {
                id,
                port: "output".into(),
                revision: 4,
            },
        );
        job.inputs.push(("document".into(), "notes".into(), input));
        let output = worker.invoke_adapter(job, CancellationToken::new()).await?;
        assert_eq!(
            worker
                .artifacts
                .read(output.first().context("mapped")?, 512)
                .await?,
            b"mapped"
        );
        let capture = capture.await??;
        let payload: Value =
            serde_json::from_str(capture.split_once("\r\n\r\n").context("body")?.1)?;
        assert_eq!(
            payload["inputs"][0],
            json!({"source":"document","artifact":id,"revision":4,"text":"prior result"})
        );
        Ok(())
    }

    #[tokio::test]
    async fn http_mcp_and_signed_s3() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) = server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nresult").await?;
        let (worker, job) = fixture(root.path(), Target::Http { url, bearer: None })?;
        worker.invoke_adapter(job, CancellationToken::new()).await?;
        assert!(capture.await??.starts_with("POST /hook "));
        let (url,capture)=server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}").await?;
        let (worker, job) = fixture(
            root.path(),
            Target::Mcp {
                url,
                bearer: None,
                tool: "list".into(),
            },
        )?;
        let output = worker.invoke_adapter(job, CancellationToken::new()).await?;
        let bytes = worker
            .artifacts
            .read(output.first().context("mcp")?, 512)
            .await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes)?,
            json!([{"type":"text","text":"done"}])
        );
        let capture = capture.await??;
        let payload: Value =
            serde_json::from_str(capture.split_once("\r\n\r\n").context("body")?.1)?;
        assert_eq!(payload["method"], "tools/call");
        assert_eq!(payload["params"]["name"], "list");
        let (url, capture) = server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nobject").await?;
        let (worker, job) = fixture(
            root.path(),
            Target::S3 {
                presigned_url: format!("{url}/key?X-Amz-Signature=fake-only"),
            },
        )?;
        assert!(!serde_json::to_string(&worker.grant)?.contains("fake-only"));
        let output = worker.invoke_adapter(job, CancellationToken::new()).await?;
        assert_eq!(
            worker
                .artifacts
                .read(output.first().context("object")?, 512)
                .await?,
            b"object"
        );
        assert!(
            capture
                .await??
                .starts_with("GET /hook/key?X-Amz-Signature=fake-only ")
        );
        Ok(())
    }

    #[tokio::test]
    async fn cli_python_and_cancellation() -> Result<()> {
        let root = tempfile::tempdir()?;
        let script = root.path().join("tool.py");
        std::fs::write(
            &script,
            "import sys,os\nassert 'PATH' not in os.environ\nsys.stdout.write(sys.stdin.read())",
        )?;
        for target in [
            Target::Cli {
                executable: "/bin/cat".into(),
            },
            Target::Python {
                executable: "/usr/bin/python3".into(),
                script,
            },
        ] {
            let (worker, job) = fixture(root.path(), target)?;
            let attempt = job.attempt.id;
            let output = worker.invoke_adapter(job, CancellationToken::new()).await?;
            let bytes = worker
                .artifacts
                .read(output.first().context("tool")?, 512)
                .await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes)?["attempt"],
                attempt.to_string()
            );
        }
        let (url, capture) = server("").await?;
        let (worker, job) = fixture(root.path(), webhook(url))?;
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let (result, ()) = tokio::join!(worker.invoke_adapter(job, cancel), async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            trigger.cancel();
        });
        assert_eq!(
            result.expect_err("canceled").downcast_ref(),
            Some(&WorkerError::Canceled)
        );
        tokio::time::timeout(Duration::from_secs(2), capture).await???;
        Ok(())
    }

    #[test]
    fn registration_and_scope_fail_closed() -> Result<()> {
        let root = tempfile::tempdir()?;
        for url in [
            "http://example.invalid/",
            "https://user@example.invalid/",
            "https://example.invalid/?key=other",
        ] {
            assert!(fixture(root.path(), webhook(url.into())).is_err());
        }
        let (mut worker, _) = fixture(root.path(), webhook("https://example.invalid/hook".into()))?;
        assert!(
            fixture(
                root.path(),
                Target::S3 {
                    presigned_url:
                        "https://example.invalid/key?X-Amz-Signature=&X-Amz-Signature=fake-only"
                            .into()
                }
            )
            .is_err()
        );
        worker.grant.scope.workspace = Uuid::new_v4();
        assert!(worker.authorize().is_err());
        assert!(
            fixture(
                root.path(),
                Target::S3 {
                    presigned_url: "https://example.invalid/".into()
                }
            )
            .is_err()
        );
        Ok(())
    }
    #[tokio::test]
    async fn interrupted_write_is_not_replayed() -> Result<()> {
        use workflow_core::{CoordinatorRef, WorkflowGraph, validate};
        let root = tempfile::tempdir()?;
        let (url, capture) = server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nnot-json").await?;
        let (mut worker, _) = fixture(root.path(), webhook(url))?;
        let mut graph =
            WorkflowGraph::template_agents_skill_loop().to_v2(worker.grant.scope.profile)?;
        graph.workspace = Some(worker.grant.scope.workspace);
        graph.nodes = vec![worker.grant.node.clone()];
        graph.edges.clear();
        let store = crate::Store::open(&root.path().join("db")).await?;
        let run = store
            .submit(
                Uuid::new_v4(),
                validate(&graph, &super::super::runtime_catalog()?)?,
                CoordinatorRef::Local,
                "pkg",
                1,
            )
            .await?;
        worker.grant.run = run;
        let command = store
            .commands(run, 1)
            .await?
            .into_iter()
            .next()
            .context("pending")?;
        let result = worker
            .dispatch(
                &store,
                &command,
                Duration::from_secs(5),
                CancellationToken::new(),
            )
            .await;
        assert!(result.is_err());
        assert!(capture.await??.starts_with("POST /hook "));
        assert!(store.recover().await?.is_empty());
        assert!(store.pending(run).await?.is_empty());
        assert_eq!(store.uncertain(run).await?.len(), 1);
        assert_eq!(
            worker
                .dispatch(
                    &store,
                    &command,
                    Duration::from_secs(5),
                    CancellationToken::new()
                )
                .await
                .expect_err("already dispatched")
                .downcast_ref(),
            Some(&WorkerError::Stale)
        );
        Ok(())
    }
}
