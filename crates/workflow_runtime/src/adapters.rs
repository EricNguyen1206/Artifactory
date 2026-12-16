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

pub const PARALLEL_BRANCHES: [[&str; 3]; 2] = [
    ["comfyui", "voiceover", "music"],
    ["frontend", "backend", "floci-docker"],
];

pub const EXTERNAL: [&str; 13] = [
    "floci-docker",
    "dev-tests",
    "aws-deploy",
    "comfyui",
    "render",
    "publish",
    "http",
    "n8n",
    "mcp",
    "cli",
    "python",
    "url",
    "s3",
];

pub fn supports(kind: &str) -> bool {
    matches!(
        kind,
        "document" | "context-bucket" | "voiceover" | "music" | "frontend" | "backend"
    ) || EXTERNAL.contains(&kind)
}

pub(super) fn ports(kind: &str) -> Vec<Port> {
    let mut ports = workflow_core::migrated_ports(kind);
    let media = match kind {
        "comfyui" => Some("visual"),
        "music" | "voiceover" => Some("audio/wav"),
        "render" => Some("video/mp4"),
        _ => None,
    };
    if let Some(media) = media
        && let Some(output) = ports.iter_mut().find(|port| port.name == "output")
    {
        output.kind = PortType::Artifact(media.into());
    }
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
    Floci(super::aws::Floci),
    Integration(super::aws::Release),
    DeploymentStub {
        release: super::aws::Release,
        identity: String,
    },
    ComfyUI {
        url: String,
        workflow: Box<super::media::Workflow>,
    },
    Render {
        executable: PathBuf,
    },
    YouTubeStub {
        url: String,
    },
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
            Self::Floci(_) => "floci-docker",
            Self::Integration(_) => "dev-tests",
            Self::DeploymentStub { .. } => "aws-deploy",
            Self::ComfyUI { .. } => "comfyui",
            Self::Render { .. } => "render",
            Self::YouTubeStub { .. } => "publish",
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
            Self::ComfyUI { url, .. }
            | Self::YouTubeStub { url, .. }
            | Self::Http { url, .. }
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
    pub(super) target: Target,
}

impl Registration {
    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    fn decode(bytes: &[u8], reference: &Reference) -> Result<Self> {
        let registration: Self = serde_json::from_slice(bytes).map_err(|_| WorkerError::Denied)?;
        ensure!(registration.reference == *reference, WorkerError::Denied);
        registration.check()?;
        Ok(registration)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", test))]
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
            if matches!(target, Target::YouTubeStub { .. }) {
                ensure!(loopback && url.path() == "/youtube", WorkerError::Denied);
            }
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
            Target::Floci(config) => config.validate()?,
            Target::Integration(release) | Target::DeploymentStub { release, .. } => {
                release.validate()?
            }
            Target::Mcp { tool, .. } => ensure!(
                !tool.is_empty()
                    && tool.len() <= 128
                    && tool
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)),
                WorkerError::Denied
            ),
            Target::ComfyUI { workflow, .. } => workflow.validate()?,
            Target::Render { executable }
            | Target::Cli { executable }
            | Target::Python { executable, .. } => {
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn service_name(scope: Scope) -> String {
    format!("Wu.Workflow.Adapters.{}.{}", scope.profile, scope.workspace)
}

/// Register only a trusted, fixed target approved for this workspace. CLI and Python run as the host user.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub async fn register(scope: Scope, target: Target) -> Result<Reference> {
    let registration = Registration::new(scope, target)?;
    crate::registry::store(
        service_name(scope),
        registration.reference.endpoint,
        serde_json::to_vec(&registration)?,
    )
    .await?;
    Ok(registration.reference)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) async fn resolve(reference: Reference) -> Result<Service> {
    let bytes = crate::registry::load(service_name(reference.scope), reference.endpoint).await?;
    Ok(Service::External(Registration::decode(&bytes, &reference)?))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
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
        "frontend" | "backend" => ensure!(config == &json!({"type":kind}), WorkerError::Denied),
        "document" | "voiceover" | "music" => {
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
                "publish" | "aws-deploy" => ensure!(
                    reference.credential.is_none()
                        && node.policy == workflow_core::ExecutionPolicy::Approval,
                    WorkerError::Denied
                ),
                "cli" | "python" | "url" | "comfyui" | "render" | "floci-docker" | "dev-tests" => {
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
        if matches!(
            node.node_type.as_str(),
            "frontend" | "backend" | "floci-docker" | "dev-tests" | "aws-deploy"
        ) {
            return self.run_fullstack(execution).await;
        }
        if matches!(node.node_type.as_str(), "document" | "voiceover" | "music") {
            execution.claim(Effect::Idempotent).await?;
            let path = node.configuration["path"]
                .as_str()
                .ok_or(WorkerError::Denied)?;
            let file = scoped_file(&self.grant.root, Path::new(path))
                .map_err(|_| WorkerError::InputUnavailable)?;
            let (kind, budget) = if node.node_type == "document" {
                ("text/plain", limit)
            } else {
                ("audio/wav", self.grant.quota)
            };
            return Ok(vec![self.artifacts.write(file, kind, budget).await?]);
        }
        let bytes = if node.node_type == "context-bucket" {
            execution.claim(Effect::Idempotent).await?;
            self.payload(execution.job, limit).await?
        } else {
            let Service::External(registration) = &self.service else {
                return Err(WorkerError::Denied.into());
            };
            let target = &registration.target;
            if super::media::supports(&node.node_type) {
                return self.run_media(target, execution).await;
            }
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
    let client = http_client().await?;
    request_with_client(client, target, body, limit, execution).await
}

pub(super) async fn http_client() -> Result<&'static reqwest::Client> {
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
    Ok(client)
}

async fn request_with_client(
    client: &reqwest::Client,
    target: &Target,
    body: Vec<u8>,
    limit: u64,
    execution: &mut Execution<'_>,
) -> Result<Vec<u8>> {
    let url = target.url().ok_or(WorkerError::Denied)?;
    let output = if let Target::Mcp { tool, bearer, .. } = target {
        let mut session = Mcp {
            client,
            url,
            bearer: bearer.as_deref(),
            session: None,
            limit,
        };
        let result = session.call(tool, &body, execution).await;
        if session.session.is_some() {
            let cleanup = session.request(reqwest::Method::DELETE).send();
            let result = tokio::time::timeout(std::time::Duration::from_secs(1), cleanup).await;
            if !matches!(result, Ok(Ok(reply)) if reply.status().is_success() || reply.status().as_u16()==405)
            {
                eprintln!("Workflow MCP session cleanup could not be confirmed");
            }
        }
        result?
    } else {
        let read = matches!(target, Target::Url { .. } | Target::S3 { .. });
        let mut request = if read {
            client.get(url)
        } else {
            client
                .post(url)
                .header("Content-Type", "application/json")
                .body(body)
        };
        if let Some(token) = target.bearer() {
            request = request.bearer_auth(token);
        }
        let request = request.build()?;
        let response = send(client, request, read, execution).await?;
        let bytes = receive(response, limit, None).await?;
        if matches!(target, Target::N8n { .. }) {
            #[derive(Deserialize)]
            struct Reply {
                output: String,
            }
            serde_json::from_slice::<Reply>(&bytes)?.output.into_bytes()
        } else {
            bytes
        }
    };
    let text = std::str::from_utf8(&output)?;
    if let Some(token) = target.bearer() {
        ensure!(!text.contains(token), WorkerError::Denied);
    }
    if matches!(target, Target::S3 { .. }) {
        let url = url::Url::parse(url)?;
        for (key, value) in url.query_pairs() {
            if key.eq_ignore_ascii_case("X-Amz-Signature")
                || key.eq_ignore_ascii_case("X-Amz-Security-Token")
            {
                ensure!(
                    !value.is_empty()
                        && !text.contains(value.as_ref())
                        && !url::form_urlencoded::parse(&output)
                            .any(|(name, field)| name.contains(value.as_ref())
                                || field.contains(value.as_ref())),
                    WorkerError::Denied
                );
            }
        }
    }
    Ok(output)
}

pub(super) async fn send(
    client: &reqwest::Client,
    request: reqwest::Request,
    read: bool,
    execution: &mut Execution<'_>,
) -> Result<reqwest::Response> {
    if read {
        execution.claim(Effect::Idempotent).await?;
    } else {
        execution.claim(Effect::Write).await?;
        execution.phase = Phase::WriteStarted;
    }
    let response = client.execute(request).await.map_err(|error| {
        if error.is_connect() {
            execution.phase = Phase::Claimed;
            WorkerError::Unavailable
        } else if read {
            WorkerError::Failed
        } else {
            WorkerError::Uncertain
        }
    })?;
    if matches!(response.status().as_u16(), 401 | 403) {
        execution.phase = Phase::Claimed;
        return Err(WorkerError::Authentication.into());
    }
    ensure!(!response.status().is_redirection(), WorkerError::Denied);
    ensure!(
        response.status().is_success(),
        if read {
            WorkerError::Failed
        } else {
            WorkerError::Uncertain
        }
    );
    Ok(response)
}

pub(super) async fn receive(
    mut response: reqwest::Response,
    limit: u64,
    stream_id: Option<u64>,
) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().is_none_or(|size| size <= limit),
        WorkerError::Quota
    );
    let mut bytes = Vec::new();
    let mut received = 0;
    let mut stream = EventStream::default();
    while let Some(chunk) = response.chunk().await? {
        received += chunk.len() as u64;
        ensure!(received <= limit, WorkerError::Quota);
        if let Some(id) = stream_id {
            if let Some(result) = stream.push(&chunk, id)? {
                return Ok(result);
            }
        } else {
            bytes.extend_from_slice(&chunk);
        }
    }
    ensure!(stream_id.is_none(), WorkerError::Failed);
    Ok(bytes)
}

#[derive(Default)]
struct EventStream {
    line: Vec<u8>,
    data: Vec<u8>,
    carriage_return: bool,
}

impl EventStream {
    fn push(&mut self, chunk: &[u8], id: u64) -> Result<Option<Vec<u8>>> {
        for &byte in chunk {
            let previous = self.carriage_return;
            self.carriage_return = byte == b'\r';
            if byte == b'\n' && previous {
                continue;
            }
            if !matches!(byte, b'\r' | b'\n') {
                self.line.push(byte);
                continue;
            }
            if self.line.is_empty() {
                if !self.data.is_empty() {
                    let message: Value = serde_json::from_slice(&self.data)?;
                    if message["id"] == id {
                        return Ok(Some(std::mem::take(&mut self.data)));
                    }
                    self.data.clear();
                }
            } else if let Some(value) = self.line.strip_prefix(b"data:") {
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data
                    .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
            }
            self.line.clear();
        }
        Ok(None)
    }
}

const MCP_VERSION: &str = "2025-11-25";

fn contains_credential(value: &Value, credential: &str) -> bool {
    match value {
        Value::String(text) => text.contains(credential),
        Value::Array(items) => items
            .iter()
            .any(|item| contains_credential(item, credential)),
        Value::Object(fields) => fields.iter().any(|(name, field)| {
            name.contains(credential) || contains_credential(field, credential)
        }),
        _ => false,
    }
}

struct Mcp<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    bearer: Option<&'a str>,
    session: Option<reqwest::header::HeaderValue>,
    limit: u64,
}

impl Mcp<'_> {
    fn request(&self, method: reqwest::Method) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .request(method, self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", MCP_VERSION);
        if let Some(token) = self.bearer {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &self.session {
            request = request.header("MCP-Session-Id", session);
        }
        request
    }

    fn post(&self, payload: Value) -> Result<reqwest::Request> {
        let body = serde_json::to_vec(&payload)?;
        ensure!(body.len() as u64 <= self.limit, WorkerError::Quota);
        Ok(self
            .request(reqwest::Method::POST)
            .header("Content-Type", "application/json")
            .body(body)
            .build()?)
    }

    async fn setup(&self, message: Value) -> Result<reqwest::Response> {
        let response = self
            .client
            .execute(self.post(message)?)
            .await
            .map_err(|_| WorkerError::Unavailable)?;
        ensure!(
            !matches!(response.status().as_u16(), 401 | 403),
            WorkerError::Authentication
        );
        ensure!(!response.status().is_redirection(), WorkerError::Denied);
        ensure!(response.status().is_success(), WorkerError::Failed);
        Ok(response)
    }

    async fn result(&self, response: reqwest::Response, id: u64) -> Result<Value> {
        let media_type = response
            .headers()
            .get("content-type")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.split(';').next())
            .ok_or(WorkerError::Failed)?;
        let stream = match media_type.trim().to_ascii_lowercase().as_str() {
            "application/json" => None,
            "text/event-stream" => Some(id),
            _ => return Err(WorkerError::Failed.into()),
        };
        let bytes = receive(response, self.limit, stream).await?;
        let mut message: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            message["jsonrpc"] == "2.0"
                && message["id"] == id
                && message.get("error").is_none()
                && message["result"].is_object(),
            WorkerError::Failed
        );
        Ok(message["result"].take())
    }

    async fn call(
        &mut self,
        tool: &str,
        body: &[u8],
        execution: &mut Execution<'_>,
    ) -> Result<Vec<u8>> {
        let init = self
            .setup(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MCP_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "wu-workflow", "version": env!("CARGO_PKG_VERSION")}
                }
            }))
            .await?;
        let mut session = init.headers().get("mcp-session-id").cloned();
        if let Some(value) = &mut session {
            ensure!(
                !value.is_empty() && value.as_bytes().iter().all(u8::is_ascii_graphic),
                WorkerError::Denied
            );
            value.set_sensitive(true);
        }
        let server = self.result(init, 1).await?;
        ensure!(
            server["protocolVersion"] == MCP_VERSION && server["capabilities"]["tools"].is_object(),
            WorkerError::Denied
        );
        self.session = session;
        let ready = self
            .setup(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        ensure!(ready.status().as_u16() == 202, WorkerError::Failed);
        let arguments: Value = serde_json::from_slice(body)?;
        let request = self.post(json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":tool,"arguments":arguments}
        }))?;
        let response = send(self.client, request, false, execution).await?;
        let result = self.result(response, 2).await?;
        ensure!(
            result["isError"] != true && result["content"].is_array(),
            WorkerError::Failed
        );
        let content = &result["content"];
        let session = self
            .session
            .as_ref()
            .map(|header| header.to_str())
            .transpose()?;
        for credential in session.into_iter().chain(self.bearer) {
            ensure!(
                !contains_credential(content, credential),
                WorkerError::Denied
            );
        }
        let output = serde_json::to_string(content)?;
        if let Some(session) = session {
            ensure!(!output.contains(session), WorkerError::Denied);
        }
        Ok(output.into_bytes())
    }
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

    #[test]
    fn registered_adapter_must_match_workspace_and_endpoint() -> Result<()> {
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let registered = Registration::new(
            scope,
            Target::Render {
                executable: std::env::current_exe()?,
            },
        )?;
        let bytes = serde_json::to_vec(&registered)?;
        let reference = registered.reference;
        Registration::decode(&bytes, &reference)?;
        let mut changed = reference.clone();
        changed.scope.workspace = Uuid::new_v4();
        assert!(Registration::decode(&bytes, &changed).is_err());
        let mut changed = reference;
        changed.endpoint = Uuid::new_v4();
        assert!(Registration::decode(&bytes, &changed).is_err());
        Ok(())
    }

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
            type_version: 1.0,
            parameters: serde_json::json!({}),
            on_error: Default::default(),
            retry_on_fail: false,
            always_output_data: false,
            credential: None,
            configuration: serde_json::to_value(&reference)?,
            x: 0.,
            y: 0.,
            ports: workflow_core::migrated_ports(name),
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
            source: None,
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
                output_ports: vec![],
            },
            inputs: vec![],
            deadline: SystemTime::now() + Duration::from_secs(5),
            workflow: String::new(),
        };
        Ok((
            Worker::trusted(grant, root.join("cache"), Service::External(registration))?,
            job,
        ))
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Result<String> {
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
        Ok(headers + &String::from_utf8(body)?)
    }

    async fn server(
        reply: &'static str,
    ) -> Result<(String, tokio::task::JoinHandle<Result<String>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/hook", listener.local_addr()?);
        let capture = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let request = read_request(&mut socket).await?;
            if reply.is_empty() {
                socket.read_to_end(&mut Vec::new()).await?;
            } else {
                socket.write_all(reply.as_bytes()).await?;
            }
            Ok(request)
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
    async fn http_and_signed_s3() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (url, capture) = server("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nresult").await?;
        let (worker, job) = fixture(root.path(), Target::Http { url, bearer: None })?;
        worker.invoke_adapter(job, CancellationToken::new()).await?;
        assert!(capture.await??.starts_with("POST /hook "));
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

    #[test]
    fn signed_url_rejected_before_launch() -> Result<()> {
        let profile = Uuid::new_v4();
        let mut revision =
            workflow_core::WorkflowGraph::template_agents_skill_loop().to_v2(profile)?;
        revision.workspace = Some(Uuid::new_v4());
        let node = revision.nodes.first_mut().context("node")?;
        node.node_type = "context-bucket".into();
        node.ports = ports(&node.node_type);
        node.configuration = json!({"type":"context-bucket","thread":"https://example.invalid/object?X-Amz-Signature=fake"});
        node.bindings
            .insert("thread".into(), Binding::ThreadSummary);
        let launch = crate::Launch {
            key: Uuid::new_v4(),
            owner: revision.coordinator.clone(),
            revision,
            package_digest: "0".repeat(64),
        };
        let error = launch
            .validate_plan(profile, &launch.owner, &super::super::runtime_catalog()?)
            .expect_err("signed URL");
        assert_eq!(error.downcast_ref(), Some(&crate::CoordinatorError::Denied));
        Ok(())
    }

    #[tokio::test]
    async fn s3_session_credential_echo_denied() -> Result<()> {
        let root = tempfile::tempdir()?;
        for reply in [
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nonly/session",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nonly%2Fsession",
        ] {
            let (url, capture) = server(reply).await?;
            let (worker, job) = fixture(
                root.path(),
                Target::S3 {
                    presigned_url: format!(
                        "{url}?X-Amz-Signature=fake-only&X-Amz-Security-Token=only%2Fsession"
                    ),
                },
            )?;
            let result = worker.invoke_adapter(job, CancellationToken::new()).await;
            capture.await??;
            assert_eq!(
                result.expect_err("session leak").downcast_ref(),
                Some(&WorkerError::Denied)
            );
        }
        Ok(())
    }

    async fn mcp_server(
        streaming: bool,
        session: &'static str,
        content: Value,
    ) -> Result<(String, tokio::task::JoinHandle<Result<()>>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/mcp", listener.local_addr()?);
        let capture = tokio::spawn(async move {
            for method in [
                "initialize",
                "notifications/initialized",
                "tools/call",
                "delete",
            ] {
                let (mut socket, _) = listener.accept().await?;
                let request = read_request(&mut socket).await?;
                let (headers, body) = request.split_once("\r\n\r\n").context("body")?;
                ensure!(headers.contains("authorization: Bearer fake-only"));
                if method != "initialize" {
                    ensure!(headers.contains(&format!("mcp-session-id: {session}")));
                    ensure!(headers.contains("mcp-protocol-version: 2025-11-25"));
                }
                if method == "delete" {
                    ensure!(headers.starts_with("DELETE /mcp "));
                    socket.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await?;
                    break;
                }
                ensure!(headers.starts_with("POST /mcp "));
                ensure!(headers.contains("accept: application/json, text/event-stream"));
                let payload: Value = serde_json::from_str(body)?;
                ensure!(payload["method"] == method, "wrong sequence");
                let id = payload["id"].clone();
                match method {
                    "initialize" => {
                        ensure!(payload["params"]["protocolVersion"] == "2025-11-25");
                        let reply = json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-11-25","serverInfo":{"name":"fixture","version":"1"},"capabilities":{"tools":{}}}});
                        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: {session}\r\nConnection: close\r\n\r\n{reply}").as_bytes()).await?;
                    }
                    "notifications/initialized" => {
                        ensure!(payload.get("id").is_none());
                        socket
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                            .await?;
                    }
                    _ => {
                        ensure!(payload["params"]["name"] == "list");
                        let reply = json!({"jsonrpc":"2.0","id":id,"result":{"content":content}});
                        if streaming {
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\r\n: ready\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\nda").await?;
                            tokio::task::yield_now().await;
                            socket
                                .write_all(format!("ta: {reply}\r\n\r\n").as_bytes())
                                .await?;
                            socket.read_to_end(&mut Vec::new()).await?;
                        } else {
                            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}").as_bytes()).await?;
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        });
        Ok((url, capture))
    }

    #[tokio::test]
    async fn mcp_initializes_and_reads_json_or_streamed_result() -> Result<()> {
        for streaming in [false, true] {
            let (url, capture) = mcp_server(
                streaming,
                "local-session",
                json!([{"type":"text","text":"done"}]),
            )
            .await?;
            let root = tempfile::tempdir()?;
            let (mut worker, job) = fixture(
                root.path(),
                Target::Mcp {
                    url,
                    bearer: Some("fake-only".into()),
                    tool: "list".into(),
                },
            )?;
            worker.grant.quota = 4096;
            let output = worker.invoke_adapter(job, CancellationToken::new()).await?;
            let bytes = worker
                .artifacts
                .read(output.first().context("content")?, 512)
                .await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes)?,
                json!([{"type":"text","text":"done"}])
            );
            tokio::time::timeout(Duration::from_secs(2), capture).await???;
        }
        Ok(())
    }

    #[tokio::test]
    async fn mcp_escaped_session_echo_denied_before_artifact() -> Result<()> {
        for (streaming, session, detail) in [
            (false, r#"local"session"#, json!(r#"echo local"session"#)),
            (true, r"local\session", json!(r"echo local\session")),
            (false, "123456", json!(123456)),
        ] {
            let content = json!([{"type":"text","text":"ok","_meta":{"details":[detail]}}]);
            let (url, capture) = mcp_server(streaming, session, content).await?;
            let root = tempfile::tempdir()?;
            let (mut worker, job) = fixture(
                root.path(),
                Target::Mcp {
                    url,
                    bearer: Some("fake-only".into()),
                    tool: "list".into(),
                },
            )?;
            worker.grant.quota = 4096;
            let result = worker.invoke_adapter(job, CancellationToken::new()).await;
            tokio::time::timeout(Duration::from_secs(2), capture).await???;
            assert_eq!(
                result.expect_err("session leaked").downcast_ref(),
                Some(&WorkerError::Denied)
            );
            let scope = worker.grant.scope;
            let cache = root
                .path()
                .join("cache")
                .join(scope.profile.to_string())
                .join(scope.workspace.to_string());
            assert!(std::fs::read_dir(cache)?.next().is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn mcp_requires_tools_and_bounds_stream_before_call() -> Result<()> {
        let root = tempfile::tempdir()?;
        for (response, expected) in [
            (
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{}}}",
                WorkerError::Denied,
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 2048\r\n\r\n: waiting\n\n",
                WorkerError::Quota,
            ),
        ] {
            let (url, capture) = server(response).await?;
            let (worker, job) = fixture(
                root.path(),
                Target::Mcp {
                    url,
                    bearer: None,
                    tool: "list".into(),
                },
            )?;
            let result = worker.invoke_adapter(job, CancellationToken::new()).await;
            assert_eq!(
                result.expect_err("invalid initialization").downcast_ref(),
                Some(&expected)
            );
            let request = capture.await??;
            assert!(request.contains("\"method\":\"initialize\""));
            assert!(!request.contains("tools/call"));
        }
        Ok(())
    }
}
