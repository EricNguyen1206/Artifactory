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
    broker::Broker,
    community::InstalledNode,
    harness,
    static_data::StaticData,
};
use agent_harness::{AgentEvent, CancellationToken, DoneStatus, Harness, PermissionMode, SkillRef};
use anyhow::{Context, Result, ensure};
pub(crate) use bun::is_normalizer;
pub use bun::is_sandboxed;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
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
use workflow_core::{
    Attempt, Command, GraphV2, Node, NodeKind, OnError, OutputRef, RunEvent,
    items::{Items, NodeOutput, item},
    nodes::RunContext,
    validation::NodeSchema,
};

/// Node types `workflow_core::nodes::run` executes natively:
/// (type, first typeVersion major, last major, minimum output ports, variable ports).
/// `executeWorkflow` is excluded because `run` rejects it.
const CORE_NODES: [(&str, u32, u32, usize, bool); 11] = [
    ("n8n-nodes-base.manualTrigger", 1, 1, 1, false),
    ("n8n-nodes-base.scheduleTrigger", 1, 1, 1, false),
    ("n8n-nodes-base.webhook", 1, 2, 1, false),
    ("n8n-nodes-base.noOp", 1, 1, 1, false),
    ("n8n-nodes-base.stickyNote", 1, 1, 1, false),
    ("n8n-nodes-base.set", 1, 3, 1, false),
    ("n8n-nodes-base.if", 1, 2, 1, true),
    ("n8n-nodes-base.filter", 1, 2, 1, true),
    ("n8n-nodes-base.switch", 1, 3, 1, true),
    ("n8n-nodes-base.merge", 1, 3, 1, true),
    ("n8n-nodes-base.splitInBatches", 1, 3, 1, true),
];

fn register_core_nodes(catalog: &mut workflow_core::Catalog) -> Result<()> {
    for (node_type, first, last, outputs, variable_ports) in CORE_NODES {
        catalog.register_node(NodeSchema {
            node_type: node_type.into(),
            versions: first..=last,
            ports: workflow_core::n8n::n8n_ports(node_type, outputs),
            credentials: Vec::new(),
            error_output: true,
            variable_ports,
        })?;
    }
    // Executed by `run_http_request` through the broker, not by `nodes::run`.
    catalog.register_node(NodeSchema {
        node_type: HTTP_REQUEST.into(),
        versions: 1..=4,
        ports: workflow_core::n8n::n8n_ports(HTTP_REQUEST, 1),
        credentials: Vec::new(),
        error_output: true,
        variable_ports: false,
    })?;
    Ok(())
}

/// Anything but a safe method may change remote state, so a crash mid-run must be reconciled.
fn http_effect(parameters: &serde_json::Value) -> Effect {
    match parameters.get("method") {
        None | Some(serde_json::Value::Null) => Effect::Idempotent,
        Some(serde_json::Value::String(method))
            if ["GET", "HEAD", "OPTIONS"]
                .iter()
                .any(|safe| method.eq_ignore_ascii_case(safe)) =>
        {
            Effect::Idempotent
        }
        Some(_) => Effect::Write,
    }
}

fn resolve_text(
    parameters: &serde_json::Value,
    name: &str,
    default: &str,
    entry: &workflow_core::items::Item,
    context: &RunContext,
) -> Result<String> {
    match parameters.get(name) {
        None | Some(serde_json::Value::Null) => Ok(default.to_owned()),
        Some(raw) => match workflow_core::nodes::resolve(raw, entry, parameters, context)? {
            serde_json::Value::String(text) => Ok(text),
            other => Ok(other.to_string()),
        },
    }
}

fn resolve_deep(
    value: &serde_json::Value,
    parameters: &serde_json::Value,
    entry: &workflow_core::items::Item,
    context: &RunContext,
) -> Result<serde_json::Value> {
    Ok(match value {
        serde_json::Value::String(_) => {
            workflow_core::nodes::resolve(value, entry, parameters, context)?
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .iter()
                .map(|value| resolve_deep(value, parameters, entry, context))
                .collect::<Result<_>>()?,
        ),
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, value)| {
                    Ok((
                        key.clone(),
                        resolve_deep(value, parameters, entry, context)?,
                    ))
                })
                .collect::<Result<_>>()?,
        ),
        other => other.clone(),
    })
}

fn flag(parameters: &serde_json::Value, name: &str) -> bool {
    parameters.get(name).and_then(serde_json::Value::as_bool) == Some(true)
}

/// Name and value pairs of an n8n `fixedCollection` (`{"parameters":[{"name","value"}]}`).
/// A null value drops the pair.
fn key_value_pairs(
    what: &str,
    collection: &serde_json::Value,
    parameters: &serde_json::Value,
    entry: &workflow_core::items::Item,
    context: &RunContext,
) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for pair in collection["parameters"].as_array().into_iter().flatten() {
        let name = match workflow_core::nodes::resolve(&pair["name"], entry, parameters, context)? {
            serde_json::Value::String(name) if !name.trim().is_empty() => name,
            _ => anyhow::bail!("{what} name is required"),
        };
        match workflow_core::nodes::resolve(&pair["value"], entry, parameters, context)? {
            serde_json::Value::Null => {}
            serde_json::Value::String(value) => pairs.push((name, value)),
            other => pairs.push((name, other.to_string())),
        }
    }
    Ok(pairs)
}

fn http_body(
    parameters: &serde_json::Value,
    entry: &workflow_core::items::Item,
    context: &RunContext,
    headers: &mut Vec<(String, String)>,
) -> Result<Option<Vec<u8>>> {
    if !flag(parameters, "sendBody") {
        return Ok(None);
    }
    let content_type = resolve_text(parameters, "contentType", "json", entry, context)?;
    let specify = resolve_text(parameters, "specifyBody", "keypair", entry, context)?;
    let mut set_content_type = |value: &str| {
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("content-type".into(), value.into()));
        }
    };
    let json_body = || -> Result<serde_json::Value> {
        let raw = parameters
            .get("jsonBody")
            .filter(|raw| !raw.is_null())
            .context("HTTP Request body could not be read: jsonBody is missing")?;
        match resolve_deep(raw, parameters, entry, context)? {
            serde_json::Value::String(text) => serde_json::from_str(&text).map_err(|_| {
                anyhow::anyhow!("HTTP Request body could not be read: jsonBody is not valid JSON")
            }),
            structured => Ok(structured),
        }
    };
    match content_type.as_str() {
        "json" => {
            let value = if specify == "json" {
                json_body()?
            } else {
                serde_json::Value::Object(
                    key_value_pairs(
                        "body field",
                        &parameters["bodyParameters"],
                        parameters,
                        entry,
                        context,
                    )?
                    .into_iter()
                    .map(|(name, value)| (name, serde_json::Value::String(value)))
                    .collect(),
                )
            };
            set_content_type("application/json");
            Ok(Some(serde_json::to_vec(&value)?))
        }
        "form-urlencoded" => {
            let pairs = if specify == "json" {
                match json_body()? {
                    serde_json::Value::Object(map) => map
                        .into_iter()
                        .map(|(name, value)| match value {
                            serde_json::Value::String(text) => (name, text),
                            other => (name, other.to_string()),
                        })
                        .collect(),
                    _ => anyhow::bail!(
                        "HTTP Request body could not be read: jsonBody must be an object"
                    ),
                }
            } else {
                key_value_pairs(
                    "body field",
                    &parameters["bodyParameters"],
                    parameters,
                    entry,
                    context,
                )?
            };
            set_content_type("application/x-www-form-urlencoded");
            Ok(Some(
                url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(pairs)
                    .finish()
                    .into_bytes(),
            ))
        }
        "raw" => {
            let content = resolve_text(parameters, "rawContentType", "text/plain", entry, context)?;
            set_content_type(&content);
            Ok(Some(
                resolve_text(parameters, "body", "", entry, context)?.into_bytes(),
            ))
        }
        other => anyhow::bail!("HTTP Request body type {other} is not supported"),
    }
}

fn http_broker_request(
    node: &Node,
    entry: &workflow_core::items::Item,
    context: &RunContext,
) -> Result<crate::broker::BrokerRequest> {
    let parameters = &node.parameters;
    let mut headers = if flag(parameters, "sendHeaders") {
        key_value_pairs(
            "header",
            &parameters["headerParameters"],
            parameters,
            entry,
            context,
        )?
    } else {
        Vec::new()
    };
    let mut url = resolve_text(parameters, "url", "", entry, context)?;
    if flag(parameters, "sendQuery") {
        let pairs = key_value_pairs(
            "query",
            &parameters["queryParameters"],
            parameters,
            entry,
            context,
        )?;
        if !pairs.is_empty() {
            let mut parsed = url::Url::parse(&url).context("HTTP Request url is not valid")?;
            parsed.query_pairs_mut().extend_pairs(pairs);
            url = parsed.into();
        }
    }
    let body = http_body(parameters, entry, context, &mut headers)?;
    Ok(crate::broker::BrokerRequest {
        method: resolve_text(parameters, "method", "GET", entry, context)?,
        url,
        headers,
        body,
        credential: node.credential,
    })
}

fn http_response_item(
    parameters: &serde_json::Value,
    entry: &workflow_core::items::Item,
    context: &RunContext,
    response: crate::broker::BrokerResponse,
) -> Result<workflow_core::items::Item> {
    ensure!(
        (200..300).contains(&response.status),
        "HTTP request failed with status {}",
        response.status
    );
    let json = if response.body.is_empty() {
        serde_json::json!({})
    } else if resolve_text(parameters, "responseFormat", "json", entry, context)? == "text" {
        serde_json::json!({"data": String::from_utf8_lossy(&response.body)})
    } else {
        match serde_json::from_slice::<serde_json::Value>(&response.body) {
            Ok(object @ serde_json::Value::Object(_)) => object,
            Ok(other) => serde_json::json!({"data": other}),
            Err(_) if http_declares_json(&response.headers) => {
                anyhow::bail!("HTTP response is not valid JSON")
            }
            Err(_) => serde_json::json!({"data": String::from_utf8_lossy(&response.body)}),
        }
    };
    Ok(workflow_core::items::Item {
        paired_item: entry.paired_item,
        ..item(json)
    })
}

fn http_declares_json(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type") && value.to_ascii_lowercase().contains("json")
    })
}

const HTTP_REQUEST: &str = "n8n-nodes-base.httpRequest";

pub fn is_core_node(node: &Node) -> bool {
    let mut catalog = workflow_core::Catalog::default();
    register_core_nodes(&mut catalog).is_ok() && catalog.schema(node).is_some()
}

pub fn runtime_catalog() -> Result<workflow_core::Catalog> {
    let mut catalog = bun::runtime_catalog()?;
    register_core_nodes(&mut catalog)?;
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

/// The runtime catalog plus the profile's installed community nodes, with the installed
/// records that could not be registered.
pub fn profile_catalog(
    root: &Path,
    profile: Uuid,
) -> Result<(workflow_core::Catalog, Vec<String>)> {
    let mut catalog = runtime_catalog()?;
    let skipped = crate::community::register(&mut catalog, root, profile)?;
    Ok((catalog, skipped))
}

pub(crate) fn is_disabled(node: &Node) -> bool {
    node.source
        .as_ref()
        .and_then(|source| source.get("disabled"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// n8n `continueRegularOutput` puts the error item on the normal output; only
/// `continueErrorOutput` has a branch of its own.
pub(crate) fn failure_output(node: &Node, failure: &anyhow::Error) -> NodeOutput {
    NodeOutput {
        port: if node.on_error == OnError::ErrorOutput {
            "error"
        } else {
            "out"
        }
        .into(),
        items: vec![item(serde_json::json!({"error": failure.to_string()}))],
    }
}

fn apply_always_output_data(node: &Node, outputs: &mut Vec<NodeOutput>) {
    if node.always_output_data && outputs.iter().all(|output| output.items.is_empty()) {
        let empty = item(serde_json::json!({}));
        match outputs.first_mut() {
            Some(first) => first.items.push(empty),
            None => outputs.push(NodeOutput {
                port: "out".into(),
                items: vec![empty],
            }),
        }
    }
}

/// Builds the sandbox service for a community or Code node: resolves the installed
/// package (digest-verified) and registers only its declared credential types with the broker.
pub(crate) fn community_service(root: &Path, profile: Uuid, node: &Node) -> Result<Service> {
    let mut broker = Broker::new(root, profile)?;
    let installed = if node.node_type == bun::CODE_NODE {
        None
    } else {
        let installed = crate::community::resolve(root, profile, &node.node_type)
            .map_err(|_| WorkerError::Denied)?;
        for credential_type in &installed.credentials {
            broker
                .register_type(credential_type.clone())
                .map_err(|_| WorkerError::Denied)?;
        }
        Some(installed)
    };
    Ok(Service::Community {
        broker,
        docker: bun::docker_path()?.to_path_buf(),
        installed,
    })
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
    /// The only trust level a local grant for `node` may carry; `valid_trust` enforces it.
    pub fn trust_for(node: &Node) -> Trust {
        if node.node_type == "bun" || is_sandboxed(node) {
            Trust::RequiresIsolation
        } else {
            Trust::Trusted
        }
    }

    pub fn valid_trust(&self) -> bool {
        self.trust == Self::trust_for(&self.node)
            && if self.node.node_type == "bun" {
                is_normalizer(&self.node) && self.credential.is_none() && self.endpoint.is_none()
            } else if is_sandboxed(&self.node) {
                self.endpoint.is_none()
            } else {
                true
            }
    }
}

enum Adapter {
    Native(NodeKind),
    Bun,
    External,
    Core,
    Community,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    grant: Uuid,
    scope: Scope,
    run: Uuid,
    attempt: Attempt,
    inputs: Vec<(String, String, ArtifactRef)>,
    deadline: SystemTime,
    #[serde(default)]
    workflow: String,
}

/// Which declared output each artifact of a core node belongs to.
struct CoreReport {
    ports: Vec<String>,
    error: bool,
}

#[derive(Serialize, Deserialize)]
struct CorePayload {
    items: Items,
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
    core: Option<CoreReport>,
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
    Core {
        broker: Broker,
        static_data: StaticData,
        now_ms: i64,
    },
    /// The Docker-isolated Bun sandbox for community and Code nodes. `docker` is the
    /// launcher binary (production: `docker_path()`); `installed` is `None` for the Code node.
    Community {
        broker: Broker,
        docker: PathBuf,
        installed: Option<InstalledNode>,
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
        if is_sandboxed(&grant.node) {
            let Service::Community {
                docker, installed, ..
            } = &self.service
            else {
                return Err(WorkerError::Denied.into());
            };
            ensure!(
                grant.trust == Trust::RequiresIsolation
                    && grant.endpoint.is_none()
                    && grant.credential == grant.node.credential
                    && match installed {
                        Some(installed) => installed.kind == grant.node.node_type,
                        None => grant.node.node_type == bun::CODE_NODE,
                    },
                WorkerError::Denied
            );
            // A disabled node never reaches the sandbox, so it does not need Docker.
            ensure!(
                is_disabled(&grant.node) || docker.is_file(),
                WorkerError::IsolationUnavailable
            );
            return Ok(Adapter::Community);
        }
        if adapters::supports(&grant.node.node_type) {
            self.authorize_adapter()?;
            return Ok(Adapter::External);
        }
        if is_core_node(&grant.node) {
            ensure!(
                matches!(self.service, Service::Core { .. })
                    && grant.trust == Trust::Trusted
                    && grant.endpoint.is_none()
                    && grant.credential.is_none(),
                WorkerError::Denied
            );
            return Ok(Adapter::Core);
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
            workflow: graph.name.clone(),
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
            core: None,
        };
        let result = self.execute_tracking(&mut execution, cancel.clone()).await;
        let event = match result {
            Ok(ref artifacts) if execution.core.is_some() => {
                let report = execution.core.take().context("core report")?;
                RunEvent::Succeeded {
                    attempt: attempt.id,
                    outputs: artifacts
                        .iter()
                        .zip(report.ports)
                        .map(|(artifact, port)| OutputRef {
                            id: artifact.id,
                            port,
                            revision: graph.revision,
                        })
                        .collect(),
                    condition: None,
                    error: report.error,
                }
            }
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
            workflow: String::new(),
        };
        self.execute(job, CancellationToken::new()).await
    }

    pub async fn execute(&self, job: Job, cancel: CancellationToken) -> Result<Vec<ArtifactRef>> {
        let mut execution = Execution {
            store: None,
            job: &job,
            phase: Phase::Preparing,
            reservation: self.reservation,
            core: None,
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
        if matches!(adapter, Adapter::Core | Adapter::Community) && is_disabled(&self.grant.node) {
            return self.run_disabled_job(execution).await;
        }
        if matches!(adapter, Adapter::Core) {
            return self.run_core_job(execution).await;
        }
        if matches!(adapter, Adapter::Community) {
            return self.run_community_job(execution, cancel).await;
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

    /// Runs the node's transform and applies `always_output_data`; error
    /// routing and artifact writing belong to `run_core_job`.
    fn core_context(&self, attempt: &Attempt, workflow_name: &str) -> Result<RunContext> {
        let Service::Core { now_ms, .. } = &self.service else {
            return Err(WorkerError::Denied.into());
        };
        Ok(RunContext {
            now_ms: *now_ms,
            execution_id: self.grant.run.to_string(),
            workflow_name: workflow_name.to_owned(),
            iteration: attempt
                .iteration
                .get(&attempt.node)
                .copied()
                .unwrap_or_default(),
        })
    }

    /// One request per input item, all through the profile-scoped broker (allowlist,
    /// credential injection, size and time caps). Error messages never carry a response
    /// body or headers. Returns the outputs and whether any item failed.
    async fn run_http_request(
        &self,
        attempt: &Attempt,
        inputs: &BTreeMap<String, Items>,
        workflow_name: &str,
    ) -> Result<(Vec<NodeOutput>, bool)> {
        let Service::Core { broker, .. } = &self.service else {
            return Err(WorkerError::Denied.into());
        };
        let context = self.core_context(attempt, workflow_name)?;
        let node = &self.grant.node;
        let scope = crate::broker::Scope {
            profile: self.grant.scope.profile,
            workspace: self.grant.scope.workspace,
        };
        let (mut produced, mut failed) = (Items::new(), Items::new());
        for (index, entry) in inputs
            .get("in")
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let result = async {
                let request = http_broker_request(node, entry, &context)?;
                let response = broker.request(request, scope).await?;
                http_response_item(&node.parameters, entry, &context, response)
            }
            .await;
            match result {
                Ok(item) => produced.push(item),
                Err(failure) if node.on_error == OnError::Continue => produced.push(item(
                    serde_json::json!({"error": failure.to_string(), "item": index}),
                )),
                Err(failure) if node.on_error == OnError::ErrorOutput => failed.push(item(
                    serde_json::json!({"error": failure.to_string(), "item": index}),
                )),
                Err(failure) => return Err(failure),
            }
        }
        let error = !failed.is_empty();
        let mut outputs = vec![NodeOutput {
            port: "out".into(),
            items: produced,
        }];
        if error {
            outputs.push(NodeOutput {
                port: "error".into(),
                items: failed,
            });
        }
        apply_always_output_data(node, &mut outputs);
        Ok((outputs, error))
    }

    pub(crate) fn run_core(
        &self,
        attempt: &Attempt,
        inputs: &BTreeMap<String, Items>,
        workflow_name: &str,
    ) -> Result<Vec<NodeOutput>> {
        let context = self.core_context(attempt, workflow_name)?;
        let node = &self.grant.node;
        let mut outputs =
            workflow_core::nodes::run(&node.node_type, &node.parameters, inputs, &context)?;
        apply_always_output_data(node, &mut outputs);
        Ok(outputs)
    }

    async fn item_inputs(&self, job: &Job) -> Result<BTreeMap<String, Items>> {
        let mut remaining = self.grant.quota;
        let mut inputs = BTreeMap::new();
        for (port, _, artifact) in &job.inputs {
            ensure!(
                artifact.media_type == "application/json",
                WorkerError::InputUnavailable
            );
            let bytes = self.artifacts.read(artifact, remaining).await?;
            remaining -= artifact.size;
            let payload: CorePayload =
                serde_json::from_slice(&bytes).map_err(|_| WorkerError::InputUnavailable)?;
            inputs.insert(port.clone(), payload.items);
        }
        Ok(inputs)
    }

    /// n8n passes a disabled node's input through unchanged without running it.
    async fn run_disabled_job(&self, execution: &mut Execution<'_>) -> Result<Vec<ArtifactRef>> {
        execution.claim(Effect::Idempotent).await?;
        let mut inputs = self.item_inputs(execution.job).await?;
        let outputs = vec![NodeOutput {
            port: "out".into(),
            items: inputs.remove("in").unwrap_or_default(),
        }];
        self.write_item_outputs(execution, outputs, false).await
    }

    async fn run_core_job(&self, execution: &mut Execution<'_>) -> Result<Vec<ArtifactRef>> {
        let is_http = self.grant.node.node_type == HTTP_REQUEST;
        execution
            .claim(if is_http {
                http_effect(&self.grant.node.parameters)
            } else {
                Effect::Idempotent
            })
            .await?;
        let job = execution.job;
        let inputs = self.item_inputs(job).await?;
        let produced = if is_http {
            self.run_http_request(&job.attempt, &inputs, &job.workflow)
                .await
        } else {
            self.run_core(&job.attempt, &inputs, &job.workflow)
                .map(|outputs| (outputs, false))
        };
        let (outputs, error) = match produced {
            Ok(produced) => produced,
            Err(failure) if self.grant.node.on_error != OnError::Stop => (
                vec![failure_output(&self.grant.node, &failure)],
                self.grant.node.on_error == OnError::ErrorOutput,
            ),
            Err(failure) => return Err(failure),
        };
        self.write_item_outputs(execution, outputs, error).await
    }

    async fn write_item_outputs(
        &self,
        execution: &mut Execution<'_>,
        outputs: Vec<NodeOutput>,
        error: bool,
    ) -> Result<Vec<ArtifactRef>> {
        let limit = self.grant.quota;
        let mut artifacts = Vec::new();
        let mut ports = Vec::new();
        // An empty port stays unreported so the scheduler does not activate its branch.
        for output in outputs
            .into_iter()
            .filter(|output| !output.items.is_empty())
        {
            let bytes = serde_json::to_vec(&CorePayload {
                items: output.items,
            })?;
            artifacts.push(
                self.artifacts
                    .write(bytes.as_slice(), "application/json", limit)
                    .await?,
            );
            ports.push(output.port);
        }
        execution.core = Some(CoreReport { ports, error });
        Ok(artifacts)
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
            workflow: String::new(),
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

#[cfg(test)]
mod core_nodes {
    use super::*;
    use crate::{broker::Broker, credentials::SecretStore, static_data::StaticData};
    use serde_json::{Value, json};
    use std::{collections::BTreeMap, fs};
    use workflow_core::{
        CoordinatorRef, ExecutionPolicy, OnError, RunStatus,
        items::{Items, item},
        n8n, validate,
    };

    #[derive(Deserialize)]
    struct Stored {
        items: Items,
    }

    fn node(node_type: &str, parameters: Value, on_error: OnError) -> Node {
        let outputs = if node_type.ends_with(".if") { 2 } else { 1 };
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
            ports: n8n::n8n_ports(node_type, outputs),
            bindings: Default::default(),
            worker: None,
            policy: ExecutionPolicy::Automatic,
            source: None,
        }
    }

    async fn core_service(directory: &Path) -> Result<Service> {
        let store = Store::open(&directory.join("db")).await?;
        Ok(Service::Core {
            broker: Broker::with_secrets(directory, Uuid::new_v4(), SecretStore::memory())?,
            static_data: StaticData::open(&store).await?,
            now_ms: 1_700_000_000_000,
        })
    }

    struct Core {
        _directory: tempfile::TempDir,
        worker: Worker,
        attempt: Attempt,
    }

    impl Core {
        async fn new(node: Node) -> Result<Self> {
            let directory = tempfile::tempdir()?;
            let root = directory.path().join("project");
            fs::create_dir(&root)?;
            let service = core_service(directory.path()).await?;
            Self::with_service(directory, node, service)
        }

        fn with_service(
            directory: tempfile::TempDir,
            node: Node,
            service: Service,
        ) -> Result<Self> {
            Self::with_profile(directory, node, Uuid::new_v4(), service)
        }

        fn with_profile(
            directory: tempfile::TempDir,
            node: Node,
            profile: Uuid,
            service: Service,
        ) -> Result<Self> {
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
            let root = directory.path().join("project");
            fs::create_dir_all(&root)?;
            let grant = Grant {
                trust: Trust::Trusted,
                id: Uuid::new_v4(),
                run: Uuid::new_v4(),
                scope: Scope {
                    profile,
                    workspace: Uuid::new_v4(),
                },
                worker: Uuid::new_v4(),
                root,
                node,
                endpoint: None,
                credential: None,
                quota: 1 << 20,
            };
            let worker = Worker::trusted(grant, directory.path().join("cache"), service)?;
            Ok(Self {
                _directory: directory,
                worker,
                attempt,
            })
        }

        fn run_core(&self, inputs: Items) -> Result<Vec<workflow_core::items::NodeOutput>> {
            self.worker.run_core(
                &self.attempt,
                &BTreeMap::from([("in".to_owned(), inputs)]),
                "workflow",
            )
        }

        async fn execute(
            &self,
            inputs: &[(&str, Items)],
        ) -> Result<(Result<Vec<ArtifactRef>>, Option<CoreReport>)> {
            let mut stored = Vec::new();
            for (port, items) in inputs {
                let bytes = serde_json::to_vec(&json!({ "items": items }))?;
                let artifact = self
                    .worker
                    .artifacts
                    .write(bytes.as_slice(), "application/json", 1 << 20)
                    .await?;
                stored.push((port.to_string(), port.to_string(), artifact));
            }
            let job = Job {
                grant: self.worker.grant.id,
                scope: self.worker.grant.scope,
                run: self.worker.grant.run,
                attempt: self.attempt.clone(),
                inputs: stored,
                deadline: SystemTime::now() + Duration::from_secs(10),
                workflow: "workflow".into(),
            };
            let mut execution = Execution {
                store: None,
                job: &job,
                phase: Phase::Preparing,
                reservation: None,
                core: None,
            };
            let result = self
                .worker
                .execute_tracking(&mut execution, CancellationToken::new())
                .await;
            Ok((result, execution.core.take()))
        }

        async fn produced(
            &self,
            inputs: &[(&str, Items)],
        ) -> Result<(BTreeMap<String, Items>, bool)> {
            let (result, report) = self.execute(inputs).await?;
            let artifacts = result?;
            let report = report.context("core report")?;
            let mut produced = BTreeMap::new();
            for (artifact, port) in artifacts.iter().zip(report.ports) {
                ensure!(artifact.media_type == "application/json");
                let bytes = self.worker.artifacts.read(artifact, 1 << 20).await?;
                produced.insert(port, serde_json::from_slice::<Stored>(&bytes)?.items);
            }
            Ok((produced, report.error))
        }
    }

    #[tokio::test]
    async fn core_nodes_run_without_worker_ipc() -> Result<()> {
        let core = Core::new(node(
            "n8n-nodes-base.set",
            json!({"values":{"string":[{"name":"b","value":"x"}]}}),
            OnError::Stop,
        ))
        .await?;
        let outputs = core.run_core(vec![item(json!({"a":1}))])?;
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].port, "out");
        assert_eq!(outputs[0].items[0].json["b"], json!("x"));
        Ok(())
    }

    #[tokio::test]
    async fn core_expression_with_script_requires_the_script_worker() -> Result<()> {
        let core = Core::new(node(
            "n8n-nodes-base.set",
            json!({"values":{"string":[{"name":"b","value":"={{ $now }}"}]}}),
            OnError::Stop,
        ))
        .await?;
        let error = core.run_core(vec![item(json!({}))]).expect_err("script");
        assert!(error.to_string().contains("script"));
        Ok(())
    }

    #[tokio::test]
    async fn if_outputs_land_on_distinct_artifacts() -> Result<()> {
        let parameters = json!({"conditions":{"number":[{"value1":"={{ $json.n }}","operator":{"operation":"gt"},"value2":3}]}});
        let core = Core::new(node("n8n-nodes-base.if", parameters, OnError::Stop)).await?;
        let inputs = vec![item(json!({"n":1})), item(json!({"n":5}))];
        let (produced, error) = core.produced(&[("in", inputs.clone())]).await?;
        assert!(!error);
        assert_eq!(produced.len(), 2);
        assert_eq!(produced["out"][0].json["n"], json!(5));
        assert_eq!(produced["out1"][0].json["n"], json!(1));

        let (produced, _) = core.produced(&[("in", vec![inputs[1].clone()])]).await?;
        assert_eq!(produced.keys().collect::<Vec<_>>(), ["out"]);
        Ok(())
    }

    #[tokio::test]
    async fn always_output_data_emits_one_empty_item() -> Result<()> {
        let mut plain = node("n8n-nodes-base.noOp", json!({}), OnError::Stop);
        let core = Core::new(plain.clone()).await?;
        let (produced, _) = core.produced(&[]).await?;
        assert!(produced.is_empty());

        plain.always_output_data = true;
        let core = Core::new(plain).await?;
        let (produced, _) = core.produced(&[]).await?;
        assert_eq!(produced.len(), 1);
        assert_eq!(produced["out"].len(), 1);
        assert_eq!(produced["out"][0].json, json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn on_error_modes_pick_the_output_port() -> Result<()> {
        let parameters = json!({"values":{"number":[{"name":"n","value":"abc"}]}});
        for (on_error, port) in [(OnError::Continue, "out"), (OnError::ErrorOutput, "error")] {
            let core = Core::new(node("n8n-nodes-base.set", parameters.clone(), on_error)).await?;
            let (produced, error) = core.produced(&[("in", vec![item(json!({}))])]).await?;
            assert_eq!(error, port == "error");
            assert_eq!(produced.keys().collect::<Vec<_>>(), [port]);
            assert!(
                produced[port][0].json["error"]
                    .as_str()
                    .is_some_and(|message| !message.is_empty())
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn stop_on_error_fails_the_step() -> Result<()> {
        let parameters = json!({"values":{"number":[{"name":"n","value":"abc"}]}});
        let core = Core::new(node("n8n-nodes-base.set", parameters, OnError::Stop)).await?;
        let (result, report) = core.execute(&[("in", vec![item(json!({}))])]).await?;
        let error = result.expect_err("stopped");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Failed));
        assert!(report.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn merge_reads_inputs_by_port() -> Result<()> {
        let parameters = json!({"mode":"combine","combineBy":"combineByPosition"});
        let core = Core::new(node("n8n-nodes-base.merge", parameters, OnError::Stop)).await?;
        let (produced, _) = core
            .produced(&[
                ("in", vec![item(json!({"a":1}))]),
                ("in1", vec![item(json!({"b":2}))]),
            ])
            .await?;
        assert_eq!(produced["out"][0].json, json!({"a":1,"b":2}));
        Ok(())
    }

    #[tokio::test]
    async fn only_trusted_registered_core_nodes_are_authorized() -> Result<()> {
        let core = Core::new(node("n8n-nodes-base.noOp", json!({}), OnError::Stop)).await?;
        core.worker.check_authorization()?;

        let directory = tempfile::tempdir()?;
        let unknown = node("n8n-nodes-base.doesNotExist", json!({}), OnError::Stop);
        let service = core_service(directory.path()).await?;
        let worker = Core::with_service(directory, unknown, service)?;
        assert_eq!(
            worker
                .worker
                .check_authorization()
                .expect_err("unknown")
                .downcast_ref(),
            Some(&WorkerError::Denied)
        );

        let directory = tempfile::tempdir()?;
        let mut future = node("n8n-nodes-base.noOp", json!({}), OnError::Stop);
        future.type_version = 9.0;
        let service = core_service(directory.path()).await?;
        let worker = Core::with_service(directory, future, service)?;
        assert!(worker.worker.check_authorization().is_err());

        let directory = tempfile::tempdir()?;
        let bare = node("n8n-nodes-base.noOp", json!({}), OnError::Stop);
        let worker = Core::with_service(directory, bare, Service::None)?;
        assert_eq!(
            worker
                .worker
                .check_authorization()
                .expect_err("no core service")
                .downcast_ref(),
            Some(&WorkerError::Denied)
        );

        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        fs::create_dir(&root)?;
        let grant = Grant {
            trust: Trust::RequiresIsolation,
            id: Uuid::new_v4(),
            run: Uuid::new_v4(),
            scope: Scope {
                profile: Uuid::new_v4(),
                workspace: Uuid::new_v4(),
            },
            worker: Uuid::new_v4(),
            root,
            node: node("n8n-nodes-base.noOp", json!({}), OnError::Stop),
            endpoint: None,
            credential: None,
            quota: 1024,
        };
        let service = core_service(directory.path()).await?;
        let error = Worker::trusted(grant, directory.path().join("cache"), service)
            .err()
            .context("untrusted")?;
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        Ok(())
    }

    #[test]
    fn runtime_catalog_registers_the_native_nodes() -> Result<()> {
        let catalog = runtime_catalog()?;
        let set = node("n8n-nodes-base.set", json!({}), OnError::Stop);
        assert!(catalog.schema(&set).is_some());
        let mut unsupported = set.clone();
        unsupported.node_type = "n8n-nodes-base.executeWorkflow".into();
        assert!(catalog.schema(&unsupported).is_none());
        Ok(())
    }

    struct Server {
        port: u16,
        task: tokio::task::JoinHandle<Vec<String>>,
    }

    /// Answers `count` connections with `status` and `body`, returning each request head.
    async fn serve(count: usize, status: &'static str, body: &'static str) -> Result<Server> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut seen = Vec::new();
            for _ in 0..count {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut received = Vec::new();
                let mut chunk = [0u8; 4096];
                while !received.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => received.extend_from_slice(&chunk[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&received).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let payload = body.replace("PATH", &path);
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                            payload.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .ok();
                stream.shutdown().await.ok();
                seen.push(head);
            }
            seen
        });
        Ok(Server { port, task })
    }

    async fn http_core(parameters: Value, on_error: OnError, port: Option<u16>) -> Result<Core> {
        let directory = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let mut broker = Broker::with_secrets(directory.path(), profile, SecretStore::memory())?;
        if let Some(port) = port {
            broker.allow(crate::broker::AllowedEndpoint {
                scheme: "http".into(),
                host: "127.0.0.1".into(),
                port,
            });
        }
        let store = Store::open(&directory.path().join("db")).await?;
        let service = Service::Core {
            broker,
            static_data: StaticData::open(&store).await?,
            now_ms: 1_700_000_000_000,
        };
        Core::with_profile(
            directory,
            node("n8n-nodes-base.httpRequest", parameters, on_error),
            profile,
            service,
        )
    }

    #[tokio::test]
    async fn http_request_node_calls_the_broker_once_per_item() -> Result<()> {
        let server = serve(2, "200 OK", r#"{"path":"PATH"}"#).await?;
        let core = http_core(
            json!({
                "method":"post",
                "url": format!("=http://127.0.0.1:{}{{{{ $json.path }}}}", server.port),
                "sendHeaders": true,
                "headerParameters":{"parameters":[{"name":"X-Trace","value":"=t-{{ $json.path }}"}]},
                "sendBody": true,
                "specifyBody": "json",
                "jsonBody": {"hello":"world"},
            }),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        let (produced, error) = core
            .produced(&[(
                "in",
                vec![item(json!({"path":"/a"})), item(json!({"path":"/b"}))],
            )])
            .await?;
        assert!(!error);
        assert_eq!(
            produced["out"]
                .iter()
                .map(|entry| entry.json.clone())
                .collect::<Vec<_>>(),
            vec![json!({"path":"/a"}), json!({"path":"/b"})]
        );
        let seen = server.task.await?;
        assert!(seen[0].starts_with("POST /a "));
        assert!(seen[0].to_ascii_lowercase().contains("x-trace: t-/a"));
        assert!(seen[1].starts_with("POST /b "));
        Ok(())
    }

    #[tokio::test]
    async fn http_request_text_format_wraps_the_body() -> Result<()> {
        let server = serve(1, "200 OK", "plain PATH").await?;
        let core = http_core(
            json!({"url": format!("http://127.0.0.1:{}/t", server.port), "responseFormat":"text"}),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        let (produced, _) = core.produced(&[("in", vec![item(json!({}))])]).await?;
        assert_eq!(produced["out"][0].json, json!({"data":"plain /t"}));
        Ok(())
    }

    #[tokio::test]
    async fn http_request_errors_follow_on_error_and_omit_the_body() -> Result<()> {
        let server = serve(1, "500 Internal Server Error", "echoed-secret-token").await?;
        let core = http_core(
            json!({"url": format!("http://127.0.0.1:{}/x", server.port)}),
            OnError::ErrorOutput,
            Some(server.port),
        )
        .await?;
        let (produced, error) = core.produced(&[("in", vec![item(json!({}))])]).await?;
        assert!(error);
        let message = produced["error"][0].json["error"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("500"), "{message}");
        assert!(!message.contains("echoed-secret-token"));

        let stopped = http_core(
            json!({"url": format!("http://127.0.0.1:{}/x", server.port)}),
            OnError::Stop,
            None,
        )
        .await?;
        let (result, _) = stopped.execute(&[("in", vec![item(json!({}))])]).await?;
        assert!(result.is_err());
        let blocked = http_core(
            json!({"url": "http://127.0.0.1:9/x"}),
            OnError::Continue,
            None,
        )
        .await?;
        let (produced, error) = blocked.produced(&[("in", vec![item(json!({}))])]).await?;
        assert!(!error);
        assert!(
            produced["out"][0].json["error"]
                .as_str()
                .unwrap_or_default()
                .contains("allowlist")
        );
        Ok(())
    }

    fn raw(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    /// Replies to each connection with the next canned response; returns whole requests.
    async fn serve_raw(responses: Vec<Vec<u8>>) -> Result<Server> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut seen = Vec::new();
            for response in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut received = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let text = String::from_utf8_lossy(&received).into_owned();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .to_ascii_lowercase()
                            .split("content-length: ")
                            .nth(1)
                            .and_then(|rest| {
                                rest.split("\r\n").next()?.trim().parse::<usize>().ok()
                            })
                            .unwrap_or(0);
                        if received.len() >= end + 4 + length {
                            break;
                        }
                    }
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => received.extend_from_slice(&chunk[..read]),
                    }
                }
                stream.write_all(&response).await.ok();
                stream.shutdown().await.ok();
                seen.push(String::from_utf8_lossy(&received).into_owned());
            }
            seen
        });
        Ok(Server { port, task })
    }

    async fn one_item(core: &Core) -> Result<(BTreeMap<String, Items>, bool)> {
        core.produced(&[("in", vec![item(json!({"id": 7}))])]).await
    }

    #[tokio::test]
    async fn http_request_keeps_the_input_lineage() -> Result<()> {
        let server = serve(1, "200 OK", r#"{"ok":true}"#).await?;
        let core = http_core(
            json!({"url": format!("http://127.0.0.1:{}/p", server.port)}),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        let mut input = item(json!({}));
        input.paired_item = Some(3);
        let (result, report) = core.execute(&[("in", vec![input])]).await?;
        let artifact = &result?[0];
        assert_eq!(report.context("report")?.ports, ["out"]);
        let bytes = core.worker.artifacts.read(artifact, 4096).await?;
        assert_eq!(
            serde_json::from_slice::<Stored>(&bytes)?.items[0].paired_item,
            Some(3)
        );
        Ok(())
    }

    #[test]
    fn only_unsafe_methods_claim_a_write_effect() {
        for (method, effect) in [
            (json!("GET"), Effect::Idempotent),
            (json!("head"), Effect::Idempotent),
            (json!("OPTIONS"), Effect::Idempotent),
            (json!(null), Effect::Idempotent),
            (json!("POST"), Effect::Write),
            (json!("delete"), Effect::Write),
            (json!("={{ $json.method }}"), Effect::Write),
        ] {
            let parameters = if method.is_null() {
                json!({})
            } else {
                json!({"method": method})
            };
            assert_eq!(http_effect(&parameters), effect, "{method}");
        }
    }

    #[tokio::test]
    async fn http_request_item_failure_is_isolated_unless_the_node_stops() -> Result<()> {
        let responses = || {
            vec![
                raw("200 OK", "", br#"{"n":1}"#),
                raw(
                    "500 Internal Server Error",
                    "Set-Cookie: sid=hidden\r\n",
                    b"echoed-secret",
                ),
                raw("200 OK", "", br#"{"n":3}"#),
            ]
        };
        let server = serve_raw(responses()).await?;
        let parameters =
            json!({"url": format!("http://127.0.0.1:{}/x", server.port), "method":"POST"});
        let core = http_core(parameters.clone(), OnError::ErrorOutput, Some(server.port)).await?;
        let inputs = vec![item(json!({})), item(json!({})), item(json!({}))];
        let (produced, error) = core.produced(&[("in", inputs.clone())]).await?;
        assert!(error);
        assert_eq!(
            produced["out"]
                .iter()
                .map(|entry| entry.json.clone())
                .collect::<Vec<_>>(),
            vec![json!({"n":1}), json!({"n":3})]
        );
        assert_eq!(produced["error"].len(), 1);
        let failure = &produced["error"][0].json;
        assert_eq!(failure["item"], json!(1));
        let rendered = failure.to_string();
        assert!(rendered.contains("500"));
        assert!(!rendered.contains("echoed-secret") && !rendered.contains("hidden"));

        let server = serve_raw(responses()).await?;
        let stopping = http_core(
            json!({"url": format!("http://127.0.0.1:{}/x", server.port), "method":"POST"}),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        let (result, _) = stopping.execute(&[("in", inputs)]).await?;
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn http_request_resolves_expressions_inside_json_bodies() -> Result<()> {
        let server = serve_raw(vec![raw("200 OK", "", b"{}")]).await?;
        let core = http_core(
            json!({
                "url": format!("http://127.0.0.1:{}/b", server.port),
                "method": "POST",
                "sendBody": true,
                "specifyBody": "json",
                "jsonBody": {"id": "={{ $json.id }}", "list": ["={{ $json.id }}", 2], "keep": true},
            }),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        one_item(&core).await?;
        let seen = server.task.await?;
        let body = seen[0].split("\r\n\r\n").nth(1).unwrap_or_default();
        assert_eq!(
            serde_json::from_str::<Value>(body)?,
            json!({"id": 7, "list": [7, 2], "keep": true})
        );

        let scripted = http_core(
            json!({"url":"http://127.0.0.1:9/x","method":"POST","sendBody":true,"specifyBody":"json","jsonBody":{"a":"={{ [1,2].map((n) => n) }}"}}),
            OnError::Continue,
            None,
        )
        .await?;
        let (produced, error) = one_item(&scripted).await?;
        assert!(!error);
        assert!(
            produced["out"][0].json["error"]
                .as_str()
                .unwrap_or_default()
                .contains("script")
        );
        Ok(())
    }

    async fn request_seen(parameters: Value) -> Result<(String, String)> {
        let server = serve_raw(vec![raw("200 OK", "", b"{}")]).await?;
        let mut parameters = parameters;
        parameters["url"] = json!(format!("http://127.0.0.1:{}/q", server.port));
        let core = http_core(parameters, OnError::Stop, Some(server.port)).await?;
        one_item(&core).await?;
        let seen = server.task.await?.remove(0);
        let (head, body) = seen.split_once("\r\n\r\n").unwrap_or_default();
        Ok((head.to_ascii_lowercase(), body.to_owned()))
    }

    #[tokio::test]
    async fn http_request_maps_n8n_query_header_and_body_parameters() -> Result<()> {
        let (head, _) = request_seen(json!({
            "sendQuery": true,
            "queryParameters": {"parameters": [
                {"name": "a", "value": "={{ $json.id }}"},
                {"name": "b", "value": "x y"}
            ]},
            "headerParameters": {"parameters": [{"name": "X-Ignored", "value": "1"}]},
        }))
        .await?;
        assert!(head.starts_with("get /q?a=7&b=x+y "), "{head}");
        assert!(!head.contains("x-ignored"), "headers need sendHeaders");

        let (head, _) = request_seen(json!({
            "queryParameters": {"parameters": [{"name": "a", "value": "1"}]},
            "sendHeaders": true,
            "headerParameters": {"parameters": [{"name": "X-Real", "value": "={{ $json.id }}"}]},
        }))
        .await?;
        assert!(
            head.starts_with("get /q "),
            "queries need sendQuery: {head}"
        );
        assert!(head.contains("x-real: 7"));

        let (head, body) = request_seen(json!({
            "method": "POST",
            "sendBody": true,
            "contentType": "json",
            "specifyBody": "json",
            "jsonBody": "={ \"id\": {{ $json.id }}, \"keep\": true }",
        }))
        .await?;
        assert!(head.contains("content-type: application/json"), "{head}");
        assert_eq!(
            serde_json::from_str::<Value>(&body)?,
            json!({"id": 7, "keep": true})
        );

        let (head, body) = request_seen(json!({
            "method": "POST",
            "sendBody": true,
            "contentType": "form-urlencoded",
            "specifyBody": "keypair",
            "bodyParameters": {"parameters": [
                {"name": "id", "value": "={{ $json.id }}"},
                {"name": "note", "value": "a b"}
            ]},
        }))
        .await?;
        assert!(head.contains("application/x-www-form-urlencoded"), "{head}");
        assert_eq!(body, "id=7&note=a+b");

        let (head, body) = request_seen(json!({
            "method": "POST",
            "sendBody": true,
            "contentType": "raw",
            "rawContentType": "text/plain",
            "body": "hello {{ $json.id }}",
        }))
        .await?;
        assert!(head.contains("content-type: text/plain"), "{head}");
        assert_eq!(body, "hello 7");
        Ok(())
    }

    #[tokio::test]
    async fn http_request_fails_named_on_unsupported_or_unreadable_bodies() -> Result<()> {
        for (parameters, expected) in [
            (
                json!({"sendBody": true, "contentType": "multipart-form-data"}),
                "multipart-form-data",
            ),
            (
                json!({"sendBody": true, "contentType": "binaryData"}),
                "binaryData",
            ),
            (
                json!({"sendBody": true, "contentType": "json", "specifyBody": "json", "jsonBody": "{not json"}),
                "body",
            ),
        ] {
            let mut parameters = parameters;
            parameters["url"] = json!("http://127.0.0.1:9/x");
            let core = http_core(parameters, OnError::ErrorOutput, None).await?;
            let (produced, error) = one_item(&core).await?;
            assert!(error);
            let message = produced["error"][0].json["error"]
                .as_str()
                .unwrap_or_default();
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("allowlist"), "{message}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn http_request_parses_responses_by_content_type() -> Result<()> {
        let server = serve_raw(vec![
            raw("204 No Content", "", b""),
            raw("200 OK", "", b""),
            raw("200 OK", "Content-Type: text/plain\r\n", b"hello"),
            raw("200 OK", "Content-Type: application/json\r\n", b"{not json"),
        ])
        .await?;
        let url = format!("http://127.0.0.1:{}/r", server.port);
        let core = http_core(json!({"url": url}), OnError::ErrorOutput, Some(server.port)).await?;
        let inputs = vec![item(json!({})); 4];
        let (produced, error) = core.produced(&[("in", inputs)]).await?;
        let out: Vec<Value> = produced["out"]
            .iter()
            .map(|entry| entry.json.clone())
            .collect();
        assert_eq!(out, vec![json!({}), json!({}), json!({"data":"hello"})]);
        assert!(error);
        assert_eq!(produced["error"][0].json["item"], json!(3));
        assert!(
            produced["error"][0].json["error"]
                .as_str()
                .unwrap_or_default()
                .contains("JSON")
        );

        let server = serve_raw(vec![raw("200 OK", "", &[0xff, b'a'])]).await?;
        let core = http_core(
            json!({"url": format!("http://127.0.0.1:{}/r", server.port), "responseFormat":"text"}),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        let (produced, _) = one_item(&core).await?;
        assert_eq!(produced["out"][0].json, json!({"data":"\u{fffd}a"}));
        Ok(())
    }

    #[tokio::test]
    async fn http_request_headers_are_validated() -> Result<()> {
        let server = serve_raw(vec![raw("200 OK", "", b"{}")]).await?;
        let core = http_core(
            json!({
                "url": format!("http://127.0.0.1:{}/h", server.port),
                "method": "POST",
                "sendHeaders": true,
                "sendBody": true,
                "specifyBody": "json",
                "headerParameters": {"parameters": [
                    {"name": "Content-Type", "value": "application/vnd.api+json"},
                    {"name": "X-Null", "value": null},
                    {"name": "X-Real", "value": "yes"},
                ]},
                "jsonBody": {"a": 1},
            }),
            OnError::Stop,
            Some(server.port),
        )
        .await?;
        one_item(&core).await?;
        let head = server.task.await?.remove(0).to_ascii_lowercase();
        assert_eq!(head.matches("content-type:").count(), 1);
        assert!(head.contains("content-type: application/vnd.api+json"));
        assert!(head.contains("x-real: yes"));
        assert!(!head.contains("x-null"));
        assert!(!head.contains("null"));

        for name in [json!(""), json!(null)] {
            let nameless = http_core(
                json!({"url":"http://127.0.0.1:9/x","sendHeaders":true,"headerParameters":{"parameters":[{"name":name,"value":"v"}]}}),
                OnError::Continue,
                None,
            )
            .await?;
            let (produced, error) = one_item(&nameless).await?;
            assert!(!error);
            assert!(
                produced["out"][0].json["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("header name")
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn http_request_is_registered_as_a_core_node() -> Result<()> {
        let catalog = runtime_catalog()?;
        let mut http = node("n8n-nodes-base.httpRequest", json!({}), OnError::Stop);
        assert!(is_core_node(&http));
        for (version, resolves) in [(1.0, true), (4.2, true), (5.0, false)] {
            http.type_version = version;
            assert_eq!(catalog.schema(&http).is_some(), resolves);
        }
        Ok(())
    }

    async fn drive(
        workflow: Value,
        edit: impl FnOnce(&mut workflow_core::GraphV2),
    ) -> Result<(Vec<String>, Option<RunStatus>)> {
        let (dispatched, finished, _) = drive_with(workflow, edit, None).await?;
        Ok((dispatched, finished))
    }

    /// Also allowlists `port` on the brokers and returns the `in` items each node received.
    async fn drive_with(
        workflow: Value,
        edit: impl FnOnce(&mut workflow_core::GraphV2),
        port: Option<u16>,
    ) -> Result<(Vec<String>, Option<RunStatus>, BTreeMap<String, Items>)> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("project");
        fs::create_dir(&root)?;
        let file = n8n::read(workflow.to_string().as_bytes())?;
        let profile = Uuid::new_v4();
        let scope = Scope {
            profile,
            workspace: Uuid::new_v4(),
        };
        let mut graph = n8n::to_graph(&file, profile)?;
        graph.workspace = Some(scope.workspace);
        graph.cwd = Some(root.canonicalize()?.to_string_lossy().into_owned());
        graph.coordinator = CoordinatorRef::Local;
        edit(&mut graph);
        let store = Store::open(&directory.path().join("db")).await?;
        let run = store
            .submit(
                Uuid::new_v4(),
                validate(&graph, &runtime_catalog()?)?,
                CoordinatorRef::Local,
                "pkg",
                4,
            )
            .await?;
        let graph = store.graph(run).await?;
        let mut queue = store.commands(run, 1).await?;
        let (mut dispatched, mut finished) = (Vec::new(), None);
        let mut received = BTreeMap::new();
        while !queue.is_empty() {
            match queue.remove(0) {
                Command::Dispatch(attempt) => {
                    let node = graph
                        .nodes
                        .iter()
                        .find(|node| node.id == attempt.node)
                        .cloned()
                        .context("node")?;
                    dispatched.push(node.id.clone());
                    let grant = Grant {
                        trust: Trust::Trusted,
                        id: Uuid::new_v4(),
                        run,
                        scope,
                        worker: Uuid::new_v4(),
                        root: root.clone(),
                        node,
                        endpoint: None,
                        credential: None,
                        quota: 1 << 20,
                    };
                    let mut service = core_service(directory.path()).await?;
                    if let Service::Core { broker, .. } = &mut service {
                        *broker =
                            Broker::with_secrets(directory.path(), profile, SecretStore::memory())?;
                        if let Some(port) = port {
                            broker.allow(crate::broker::AllowedEndpoint {
                                scheme: "http".into(),
                                host: "127.0.0.1".into(),
                                port,
                            });
                        }
                    }
                    let worker = Worker::trusted(grant, directory.path().join("cache"), service)?;
                    if let Some(output) = attempt.inputs.get("in") {
                        let artifact = worker.artifacts.lookup(output.id).await?;
                        let bytes = worker.artifacts.read(&artifact, 1 << 20).await?;
                        received.insert(
                            attempt.node.clone(),
                            serde_json::from_slice::<Stored>(&bytes)?.items,
                        );
                    }
                    queue.extend(
                        worker
                            .dispatch(
                                &store,
                                &Command::Dispatch(attempt),
                                Duration::from_secs(10),
                                CancellationToken::new(),
                            )
                            .await?,
                    );
                }
                Command::Finish(status) => finished = Some(status),
                _ => {}
            }
        }
        Ok((dispatched, finished, received))
    }

    fn workflow(expected: &str) -> Value {
        json!({
        "name": "Routing",
        "nodes": [
            {"id":"t","name":"Trigger","type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"parameters":{}},
            {"id":"s","name":"Set","type":"n8n-nodes-base.set","typeVersion":1,"position":[0,0],"parameters":{"values":{"string":[{"name":"a","value":"x"}]}}},
            {"id":"c","name":"If","type":"n8n-nodes-base.if","typeVersion":1,"position":[0,0],"parameters":{"conditions":{"string":[{"value1":"={{ $json.a }}","operator":{"operation":"equals"},"value2":expected}]}}},
            {"id":"l","name":"Left","type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"parameters":{}},
            {"id":"r","name":"Right","type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"parameters":{}}
        ],
        "connections": {
            "Trigger": {"main":[[{"node":"Set","type":"main","index":0}]]},
            "Set": {"main":[[{"node":"If","type":"main","index":0}]]},
            "If": {"main":[[{"node":"Left","type":"main","index":0}],[{"node":"Right","type":"main","index":0}]]}
        }
            })
    }

    #[tokio::test]
    async fn scheduler_routes_if_branches_by_output_artifact() -> Result<()> {
        for (expected, taken, skipped) in [("x", "l", "r"), ("y", "r", "l")] {
            let (dispatched, finished) = drive(workflow(expected), |_| {}).await?;
            assert!(dispatched.contains(&taken.to_owned()), "{dispatched:?}");
            assert!(!dispatched.contains(&skipped.to_owned()), "{dispatched:?}");
            assert!(
                matches!(finished, Some(RunStatus::Succeeded)),
                "{finished:?}"
            );
        }
        Ok(())
    }

    fn plain(id: &str, node_type: &str, parameters: Value) -> Value {
        json!({"id":id,"name":id,"type":node_type,"typeVersion":1,"position":[0,0],"parameters":parameters})
    }

    #[tokio::test]
    async fn split_in_batches_routes_done_and_loop_by_port() -> Result<()> {
        let trigger = plain("t", "n8n-nodes-base.manualTrigger", json!({}));
        let (dispatched, finished) = drive(
            json!({
            "name": "Batches",
            "nodes": [
                trigger,
                plain("m", "n8n-nodes-base.merge", json!({"mode":"append"})),
                plain("b", "n8n-nodes-base.splitInBatches", json!({"batchSize":1})),
                plain("done", "n8n-nodes-base.noOp", json!({})),
                plain("loop", "n8n-nodes-base.noOp", json!({}))
            ],
            "connections": {
                "t": {"main":[[{"node":"m","type":"main","index":0},{"node":"m","type":"main","index":1}]]},
                "m": {"main":[[{"node":"b","type":"main","index":0}]]},
                "b": {"main":[[{"node":"done","type":"main","index":0}],[{"node":"loop","type":"main","index":0}]]}
            }
        }),
            |_| {},
        )
        .await?;
        assert!(dispatched.contains(&"done".to_owned()), "{dispatched:?}");
        assert!(dispatched.contains(&"loop".to_owned()), "{dispatched:?}");
        assert!(
            matches!(finished, Some(RunStatus::Succeeded)),
            "{finished:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn split_in_batches_loop_blocks_the_run_instead_of_failing_it() -> Result<()> {
        let link = |node: &str, index: u32| json!({"node": node, "type": "main", "index": index});
        let (dispatched, finished) = drive(
            json!({
                "name": "Loop",
                "nodes": [
                    plain("t", "n8n-nodes-base.manualTrigger", json!({})),
                    plain("b", "n8n-nodes-base.splitInBatches", json!({"batchSize":1})),
                    plain("body", "n8n-nodes-base.set", json!({})),
                    plain("done", "n8n-nodes-base.noOp", json!({}))
                ],
                "connections": {
                    "t": {"main":[[link("b", 0)]]},
                    "b": {"main":[[link("done", 0)],[link("body", 0)]]},
                    "body": {"main":[[link("b", 0)]]}
                }
            }),
            |_| {},
        )
        .await?;
        assert_eq!(dispatched, vec!["t".to_owned()]);
        assert!(matches!(finished, Some(RunStatus::Blocked)), "{finished:?}");
        Ok(())
    }

    #[tokio::test]
    async fn error_port_consumer_receives_the_error_item() -> Result<()> {
        let mut failing = plain(
            "s",
            "n8n-nodes-base.set",
            json!({"values":{"number":[{"name":"n","value":"abc"}]}}),
        );
        failing["onError"] = json!("continueErrorOutput");
        let trigger = plain("t", "n8n-nodes-base.manualTrigger", json!({}));
        let (dispatched, finished) = drive(
            json!({
                "name": "Errors",
                "nodes": [
                    trigger,
                    failing,
                    plain("ok", "n8n-nodes-base.noOp", json!({})),
                    plain("recover", "n8n-nodes-base.noOp", json!({}))
                ],
                "connections": {
                    "t": {"main":[[{"node":"s","type":"main","index":0}]]},
                    "s": {"main":[[{"node":"ok","type":"main","index":0}]]}
                }
            }),
            |graph| {
                graph.edges.push(workflow_core::Edge {
                    id: "s-error-recover".into(),
                    from: workflow_core::Endpoint {
                        node: "s".into(),
                        port: "error".into(),
                    },
                    to: workflow_core::Endpoint {
                        node: "recover".into(),
                        port: "in".into(),
                    },
                    branch: workflow_core::EdgeBranch::Always,
                    kind: workflow_core::EdgeKind::Flow,
                });
            },
        )
        .await?;
        assert!(dispatched.contains(&"recover".to_owned()), "{dispatched:?}");
        assert!(!dispatched.contains(&"ok".to_owned()), "{dispatched:?}");
        assert!(
            matches!(finished, Some(RunStatus::Succeeded)),
            "{finished:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn disabled_http_node_passes_items_through_without_a_request() -> Result<()> {
        let server = serve_raw(vec![raw("200 OK", "", b"{}")]).await?;
        let mut disabled = node(
            "n8n-nodes-base.httpRequest",
            json!({"url": format!("http://127.0.0.1:{}/x", server.port)}),
            OnError::Stop,
        );
        disabled.source = Some(json!({"disabled": true}));
        let core = Core::new(disabled).await?;
        let (produced, error) = core
            .produced(&[("in", vec![item(json!({"a": 1})), item(json!({"a": 2}))])])
            .await?;
        assert!(!error);
        let out: Vec<Value> = produced["out"]
            .iter()
            .map(|entry| entry.json.clone())
            .collect();
        assert_eq!(out, vec![json!({"a": 1}), json!({"a": 2})]);
        server.task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn continue_regular_output_delivers_the_error_item_to_the_out_consumer() -> Result<()> {
        let server =
            serve_raw(vec![raw("500 Internal Server Error", "", b"echoed-secret")]).await?;
        let mut http = plain(
            "h",
            "n8n-nodes-base.httpRequest",
            json!({"url": format!("http://127.0.0.1:{}/x", server.port)}),
        );
        http["onError"] = json!("continueRegularOutput");
        http["typeVersion"] = json!(4);
        let link = |node: &str| json!({"node": node, "type": "main", "index": 0});
        let (dispatched, finished, received) = drive_with(
            json!({
                "name": "Continue",
                "nodes": [
                    plain("t", "n8n-nodes-base.manualTrigger", json!({})),
                    http,
                    plain("next", "n8n-nodes-base.noOp", json!({}))
                ],
                "connections": {"t": {"main":[[link("h")]]}, "h": {"main":[[link("next")]]}}
            }),
            |_| {},
            Some(server.port),
        )
        .await?;
        assert!(dispatched.contains(&"next".to_owned()), "{dispatched:?}");
        assert!(
            matches!(finished, Some(RunStatus::Succeeded)),
            "{finished:?}"
        );
        let delivered = received["next"][0].json.to_string();
        assert!(delivered.contains("500") && !delivered.contains("echoed-secret"));
        Ok(())
    }

    #[tokio::test]
    async fn imported_error_branch_runs_the_error_consumer() -> Result<()> {
        let mut failing = plain(
            "s",
            "n8n-nodes-base.set",
            json!({"values":{"number":[{"name":"n","value":"abc"}]}}),
        );
        failing["onError"] = json!("continueErrorOutput");
        let link = |node: &str| json!({"node": node, "type": "main", "index": 0});
        let (dispatched, finished) = drive(
            json!({
                "name": "Imported errors",
                "nodes": [
                    plain("t", "n8n-nodes-base.manualTrigger", json!({})),
                    failing,
                    plain("ok", "n8n-nodes-base.noOp", json!({})),
                    plain("recover", "n8n-nodes-base.noOp", json!({}))
                ],
                "connections": {
                    "t": {"main":[[link("s")]]},
                    "s": {"main":[[link("ok")],[link("recover")]]}
                }
            }),
            |_| {},
        )
        .await?;
        assert!(dispatched.contains(&"recover".to_owned()), "{dispatched:?}");
        assert!(!dispatched.contains(&"ok".to_owned()), "{dispatched:?}");
        assert!(
            matches!(finished, Some(RunStatus::Succeeded)),
            "{finished:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn mixed_http_results_reach_both_consumers() -> Result<()> {
        let server = serve_raw(vec![
            raw("200 OK", "", br#"{"n":1}"#),
            raw("500 Internal Server Error", "", b"echoed-secret"),
            raw("200 OK", "", br#"{"n":3}"#),
        ])
        .await?;
        let mut http = plain(
            "h",
            "n8n-nodes-base.httpRequest",
            json!({"url": format!("http://127.0.0.1:{}/x", server.port)}),
        );
        http["onError"] = json!("continueErrorOutput");
        http["typeVersion"] = json!(4);
        let mut triggers = Vec::new();
        for id in ["t1", "t2", "t3"] {
            let trigger = plain(id, "n8n-nodes-base.manualTrigger", json!({}));
            triggers.push(trigger);
        }
        let link = |node: &str, index: u32| json!({"node": node, "type": "main", "index": index});
        let mut nodes = triggers;
        nodes.extend([
            plain("m", "n8n-nodes-base.merge", json!({"mode":"append"})),
            http,
            plain("ok", "n8n-nodes-base.noOp", json!({})),
            plain("recover", "n8n-nodes-base.noOp", json!({})),
        ]);
        let (dispatched, finished, received) = drive_with(
            json!({
                "name": "Mixed",
                "nodes": nodes,
                "connections": {
                    "t1": {"main":[[link("m", 0)]]},
                    "t2": {"main":[[link("m", 1)]]},
                    "t3": {"main":[[link("m", 2)]]},
                    "m": {"main":[[link("h", 0)]]},
                    "h": {"main":[[link("ok", 0)]]}
                }
            }),
            |graph| {
                graph.edges.push(workflow_core::Edge {
                    id: "h-error-recover".into(),
                    from: workflow_core::Endpoint {
                        node: "h".into(),
                        port: "error".into(),
                    },
                    to: workflow_core::Endpoint {
                        node: "recover".into(),
                        port: "in".into(),
                    },
                    branch: workflow_core::EdgeBranch::Always,
                    kind: workflow_core::EdgeKind::Flow,
                });
            },
            Some(server.port),
        )
        .await?;
        assert!(dispatched.contains(&"ok".to_owned()), "{dispatched:?}");
        assert!(dispatched.contains(&"recover".to_owned()), "{dispatched:?}");
        assert!(
            matches!(finished, Some(RunStatus::Succeeded)),
            "{finished:?}"
        );
        let json_of = |node: &str| -> Vec<Value> {
            received[node]
                .iter()
                .map(|entry| entry.json.clone())
                .collect()
        };
        assert_eq!(json_of("ok"), vec![json!({"n":1}), json!({"n":3})]);
        let failure = json_of("recover");
        assert_eq!(failure.len(), 1);
        assert_eq!(failure[0]["item"], json!(1));
        assert!(!failure[0].to_string().contains("echoed-secret"));
        Ok(())
    }

    fn imported(workflow: Value) -> Result<workflow_core::GraphV2> {
        let file = n8n::read(workflow.to_string().as_bytes())?;
        let mut graph = n8n::to_graph(&file, Uuid::new_v4())?;
        graph.coordinator = CoordinatorRef::Local;
        Ok(graph)
    }

    #[test]
    fn imported_variable_port_nodes_validate_against_the_runtime_catalog() -> Result<()> {
        let link = |name: &str, index: u32| json!({"node":name,"type":"main","index":index});
        let graph = imported(json!({
            "name": "Variable",
            "nodes": [
                plain("t", "n8n-nodes-base.manualTrigger", json!({})),
                plain("sw", "n8n-nodes-base.switch", json!({})),
                plain("m", "n8n-nodes-base.merge", json!({})),
                plain("c", "n8n-nodes-base.if", json!({})),
                plain("a", "n8n-nodes-base.noOp", json!({})),
                plain("b", "n8n-nodes-base.noOp", json!({})),
                plain("d", "n8n-nodes-base.noOp", json!({})),
                plain("e", "n8n-nodes-base.noOp", json!({}))
            ],
            "connections": {
                "t": {"main":[[link("sw", 0), link("m", 0), link("m", 1), link("c", 0)]]},
                "sw": {"main":[[link("a", 0)],[link("b", 0)],[link("d", 0)]]},
                "c": {"main":[[link("e", 0)]]}
            }
        }))?;
        let plan = validate(&graph, &runtime_catalog()?)?;
        assert!(plan.blocked.is_empty(), "{:?}", plan.blocked);
        Ok(())
    }

    #[test]
    fn fixed_port_core_nodes_still_reject_extra_ports() -> Result<()> {
        let mut graph = imported(json!({
            "name": "Fixed",
            "nodes": [plain("s", "n8n-nodes-base.set", json!({}))],
            "connections": {}
        }))?;
        let extra = n8n::n8n_ports("set", 2).pop().context("port")?;
        graph.nodes[0].ports.push(extra);
        assert!(validate(&graph, &runtime_catalog()?).is_err());
        Ok(())
    }
}
