use crate::store::{Decision, Repair, Supervision};
use crate::{
    Store, StoreError, broker::Broker, providers::ProviderSource, static_data::StaticData,
};
use crate::{
    artifacts::{ArtifactRef, Artifacts, Scope},
    worker::{Grant, Service, Worker, WorkerError, adapters},
};
use agent_harness::CancellationToken;
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    process::Command,
    time::{sleep, timeout},
};
use uuid::Uuid;
use workflow_core::{
    Binding, CoordinatorRef, ExecutionPlan, GraphV2, Node, NodeKind, RunEvent, RunStatus, validate,
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Launch {
    pub key: Uuid,
    pub revision: GraphV2,
    pub owner: CoordinatorRef,
    pub package_digest: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
pub enum CoordinatorError {
    #[error("Launch key already pinned to another request")]
    Conflict,
    #[error("Workflow access denied. Check profile, credentials and coordinator")]
    Denied,
    #[error("Workflow helper unavailable. Retry with the original coordinator")]
    Unavailable,
    #[error("Incompatible workflow helper. Restart the matching version of wu-workflow")]
    Incompatible,
    #[error("Invalid workflow revision. Check node versions and required inputs")]
    Invalid,
}

pub const PROTOCOL: u16 = 1;
const MAX_FRAME: usize = 4 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    Ping,
    Preview {
        run: Uuid,
        id: Uuid,
    },
    Supervise {
        run: Uuid,
    },
    Decide {
        run: Uuid,
        sequence: u64,
        decision: Decision,
    },
    Repair {
        launch: Box<Launch>,
        repair: Repair,
    },
    Pending {
        run: Uuid,
    },
    Activity {
        run: Uuid,
    },
    Failure {
        run: Uuid,
    },
    Status {
        run: Uuid,
    },
    Cancel {
        run: Uuid,
    },
    Dispatch(Box<Dispatch>),
    Submit(Box<Launch>),
    Events {
        run: Uuid,
        after: u64,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Reply {
    Ready,
    Preview {
        artifact: ArtifactRef,
        encoded: String,
    },
    PreviewStream(ArtifactRef),
    Supervision(Supervision),
    Status(Option<RunStatus>),
    Pending(Vec<workflow_core::Attempt>),
    Activity(Vec<(Uuid, String, bool)>),
    Failure(Option<(String, WorkerError)>),
    Run(Uuid),
    Events {
        page: Vec<RunEvent>,
        next: Option<u64>,
    },
}
pub(crate) type Response = std::result::Result<Reply, CoordinatorError>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretReference {
    profile: Uuid,
    id: Uuid,
}

fn check_configuration(node: &Node, profile: Uuid) -> Result<()> {
    if node.node_type == "bun" {
        ensure!(crate::worker::is_normalizer(node), CoordinatorError::Denied);
        return Ok(());
    }
    let configuration = node
        .configuration
        .as_object()
        .ok_or(CoordinatorError::Denied)?;
    let kind: NodeKind =
        serde_json::from_value(node.configuration.clone()).map_err(|_| CoordinatorError::Denied)?;
    let agent = matches!(kind, NodeKind::HarnessStep { .. } | NodeKind::Skill { .. });
    let canonical = serde_json::to_value(&kind)?;
    ensure!(
        canonical.get("type").and_then(|value| value.as_str()) == Some(node.node_type.as_str()),
        CoordinatorError::Denied
    );
    // NodeKind tolerates unknown fields when opening legacy documents. Launching one
    // must not persist those fields, even when the surrounding node type is known.
    for (key, value) in configuration {
        match key.as_str() {
            "secret_ref" if agent || matches!(kind, NodeKind::DbQuery { .. }) => {
                let reference: SecretReference =
                    serde_json::from_value(value.clone()).map_err(|_| CoordinatorError::Denied)?;
                ensure!(
                    reference.profile == profile && !reference.id.is_nil(),
                    CoordinatorError::Denied
                );
            }
            "max_tokens" if agent => {
                ensure!(
                    value
                        .as_u64()
                        .is_some_and(|limit| limit > 0 && u32::try_from(limit).is_ok()),
                    CoordinatorError::Denied
                );
            }
            _ => ensure!(canonical.get(key) == Some(value), CoordinatorError::Denied),
        }
    }
    Ok(())
}

fn check_text(value: &serde_json::Value) -> Result<()> {
    use serde_json::Value;
    match value {
        Value::Object(fields) => {
            for field in fields.values() {
                check_text(field)?;
            }
        }
        Value::Array(values) => {
            for field in values {
                check_text(field)?;
            }
        }
        Value::String(text) => {
            ensure!(
                !crate::contains_s3_credentials(text),
                CoordinatorError::Denied
            );
            let lower = text.to_ascii_lowercase();
            ensure!(
                ![
                    "bearer ",
                    "authorization:",
                    "authorization=",
                    "api-key:",
                    "api-key=",
                    "private key-----",
                    "password=",
                    "api_key=",
                    "token=",
                    "secret=",
                    "sk-proj-",
                    "ghp_"
                ]
                .iter()
                .any(|pattern| lower.contains(pattern)),
                CoordinatorError::Denied
            );
            if let Some((_, rest)) = lower.split_once("://") {
                ensure!(
                    !rest
                        .split('/')
                        .next()
                        .is_some_and(|host| host.contains('@')),
                    CoordinatorError::Denied
                );
            }
        }
        _ => {}
    }
    Ok(())
}

impl Launch {
    pub(crate) fn validate_plan(
        &self,
        profile: Uuid,
        owner: &CoordinatorRef,
        catalog: &workflow_core::Catalog,
    ) -> Result<ExecutionPlan> {
        ensure!(
            !profile.is_nil()
                && self.revision.profile == profile
                && &self.owner == owner
                && self.owner == self.revision.coordinator,
            CoordinatorError::Denied
        );
        ensure!(
            !self.key.is_nil()
                && self.package_digest.len() == 64
                && self
                    .package_digest
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()),
            CoordinatorError::Invalid
        );
        for node in &self.revision.nodes {
            if adapters::supports(&node.node_type) {
                adapters::validate(
                    node,
                    Scope {
                        profile,
                        workspace: self.revision.workspace.ok_or(CoordinatorError::Denied)?,
                    },
                )
                .map_err(|_| CoordinatorError::Denied)?;
            } else if node.configuration.is_null()
                && (crate::worker::is_core_node(node)
                    || crate::worker::is_sandboxed(node)
                    || !catalog.resolves(node))
            {
                // n8n-format nodes keep their settings in `parameters`; `check_text` below screens
                // them. An unresolved node is blocked by `validate`, not denied here.
            } else {
                check_configuration(node, profile)?;
            }
            // Built-ins have no schema for credentials inside structured binding values.
            for binding in node.bindings.values() {
                if let Binding::Static(value) = binding {
                    ensure!(
                        !value.is_object() && !value.is_array(),
                        CoordinatorError::Denied
                    );
                }
            }
        }
        check_text(&serde_json::to_value(&self.revision)?)?;
        validate(&self.revision, catalog).map_err(|_| CoordinatorError::Invalid.into())
    }
}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o077 == 0,
        CoordinatorError::Denied
    );
    Ok(())
}

fn socket(root: &Path) -> Result<PathBuf> {
    let direct = root.join("ipc");
    if direct.as_os_str().len() < 103 {
        return Ok(direct);
    }
    // Darwin sockaddr_un limits paths to 103 bytes even for long custom data roots.
    let hash = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let short = Path::new("/tmp").join(format!("wu-workflow-{hash:x}"));
    private_directory(&short)?;
    Ok(short.join("ipc"))
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Pin {
    profile: Uuid,
    owner: CoordinatorRef,
    hash: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reservation {
    New,
    Recorded,
}

#[derive(Clone)]
pub struct Coordinator {
    pub(crate) remote: Option<crate::remote::Peer>,
    root: PathBuf,
    profile: Uuid,
    helper: Option<PathBuf>,
}

impl Coordinator {
    pub fn new(root: &Path, profile: Uuid) -> Result<Self> {
        ensure!(!profile.is_nil(), CoordinatorError::Denied);
        private_directory(root)?;
        Ok(Self {
            root: root.canonicalize()?,
            profile,
            helper: None,
            remote: None,
        })
    }

    pub async fn launch(root: &Path, profile: Uuid, helper: &Path) -> Result<Self> {
        let mut client = Self::new(root, profile)?;
        let output = timeout(
            DEADLINE,
            Command::new(helper)
                .arg("--protocol-version")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("Workflow helper version check timed out")?
        .context("Cannot run wu-workflow. Install the helper alongside Wu")?;
        ensure!(
            output.status.success() && output.stdout == format!("{PROTOCOL}\n").as_bytes(),
            CoordinatorError::Incompatible
        );
        client.helper = Some(helper.to_path_buf());
        ensure!(
            matches!(client.call(Request::Ping).await?, Reply::Ready),
            CoordinatorError::Incompatible
        );
        Ok(client)
    }

    fn start(&self, helper: &Path) -> Result<()> {
        let mut child = Command::new(helper)
            .arg("--serve")
            .arg(&self.root)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not start wu-workflow")?;
        tokio::spawn(async move {
            if let Err(error) = child.wait().await {
                eprintln!("Workflow helper wait failed: {error}");
            }
        });
        Ok(())
    }

    pub async fn pinned_owner(&self, key: Uuid) -> Result<CoordinatorRef> {
        let bytes = tokio::fs::read(self.root.join(key.to_string())).await?;
        let pin: Pin = serde_json::from_slice(&bytes)?;
        ensure!(pin.profile == self.profile, CoordinatorError::Denied);
        Ok(pin.owner)
    }

    pub async fn submit(&self, request: Launch) -> Result<Uuid> {
        ensure!(self.remote.is_none(), CoordinatorError::Denied);
        let (catalog, _) = crate::worker::profile_catalog(&self.root, self.profile)?;
        request.validate_plan(self.profile, &CoordinatorRef::Local, &catalog)?;
        self.pin(&request, &[]).await?;
        match self.call(Request::Submit(Box::new(request))).await? {
            Reply::Run(run) => Ok(run),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn submit_repair(&self, launch: Launch, repair: Repair) -> Result<Uuid> {
        ensure!(self.remote.is_none(), CoordinatorError::Denied);
        let (catalog, _) = crate::worker::profile_catalog(&self.root, self.profile)?;
        launch.validate_plan(self.profile, &CoordinatorRef::Local, &catalog)?;
        self.pin(&launch, &serde_json::to_vec(&repair)?).await?;
        match self
            .call(Request::Repair {
                launch: Box::new(launch),
                repair,
            })
            .await?
        {
            Reply::Run(run) => Ok(run),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn supervision(&self, run: Uuid) -> Result<Supervision> {
        match self.call(Request::Supervise { run }).await? {
            Reply::Supervision(state) => Ok(state),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn decide(&self, run: Uuid, sequence: u64, decision: Decision) -> Result<()> {
        match self
            .call(Request::Decide {
                run,
                sequence,
                decision,
            })
            .await?
        {
            Reply::Ready => Ok(()),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub(crate) async fn pin(&self, request: &Launch, extra: &[u8]) -> Result<Reservation> {
        let bytes = serde_json::to_vec(&request)?;
        ensure!(bytes.len() + 32 <= MAX_FRAME, CoordinatorError::Invalid);
        let pin = Pin {
            profile: self.profile,
            owner: request.owner.clone(),
            hash: Sha256::new()
                .chain_update(bytes)
                .chain_update(extra)
                .finalize()
                .into(),
        };
        let root = self.root.clone();
        let key = request.key;
        tokio::task::spawn_blocking(move || -> Result<Reservation> {
            let path = root.join(key.to_string());
            let mut temp = tempfile::NamedTempFile::new_in(&root)?;
            serde_json::to_writer(&mut temp, &pin)?;
            temp.as_file().sync_all()?;
            match temp.persist_noclobber(&path) {
                Ok(_) => {
                    File::open(root)?.sync_all()?;
                    Ok(Reservation::New)
                }
                Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                    ensure!(
                        serde_json::from_slice::<Pin>(&fs::read(path)?)? == pin,
                        CoordinatorError::Conflict
                    );
                    Ok(Reservation::Recorded)
                }
                Err(error) => Err(error.into()),
            }
        })
        .await?
    }

    pub async fn events(&self, run: Uuid, after: u64) -> Result<Vec<RunEvent>> {
        let mut cursor = after;
        let mut events = Vec::new();
        loop {
            let Reply::Events { page, next } =
                self.call(Request::Events { run, after: cursor }).await?
            else {
                return Err(CoordinatorError::Incompatible.into());
            };
            events.extend(page);
            let Some(next) = next else {
                return Ok(events);
            };
            ensure!(next > cursor, CoordinatorError::Incompatible);
            cursor = next;
        }
    }

    pub fn local_worker_id(&self) -> Uuid {
        local_worker_id(&self.root, self.profile)
    }

    pub async fn status(&self, run: Uuid) -> Result<Option<RunStatus>> {
        match self.call(Request::Status { run }).await? {
            Reply::Status(status) => Ok(status),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn cancel(&self, run: Uuid) -> Result<()> {
        match self.call(Request::Cancel { run }).await? {
            Reply::Ready => Ok(()),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn failure(&self, run: Uuid) -> Result<Option<(String, WorkerError)>> {
        match self.call(Request::Failure { run }).await? {
            Reply::Failure(reason) => Ok(reason),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn activity(&self, run: Uuid) -> Result<Vec<(Uuid, String, bool)>> {
        match self.call(Request::Activity { run }).await? {
            Reply::Activity(activity) => Ok(activity),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn pending(&self, run: Uuid) -> Result<Vec<workflow_core::Attempt>> {
        match self.call(Request::Pending { run }).await? {
            Reply::Pending(attempts) => Ok(attempts),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub fn artifacts(&self, scope: Scope) -> Result<Artifacts> {
        ensure!(
            self.remote.is_none() && scope.profile == self.profile,
            CoordinatorError::Denied
        );
        Artifacts::open(&self.root.join("artifacts"), scope)
    }

    /// One host-approved attempt. Never resend a dispatch when the response is lost.
    pub async fn dispatch_trusted(
        &self,
        grant: &Grant,
        attempt: Uuid,
        duration: Duration,
        cancel: CancellationToken,
        host: Option<futures::future::BoxFuture<'_, Result<ArtifactRef>>>,
    ) -> Result<()> {
        ensure!(
            self.remote.is_none() && grant.scope.profile == self.profile,
            WorkerError::Denied
        );
        let request = Request::Dispatch(Box::new(Dispatch {
            grant: grant.clone(),
            attempt,
            duration,
            database: host.is_some(),
        }));
        let payload = serde_json::to_vec(&request)?;
        let session = async {
            let mut stream = self.connect().await?;
            send(&mut stream, &payload).await?;
            let mut reply = receive::<DispatchReply>(&mut stream).await?;
            if let DispatchReply::Query(id) = reply {
                ensure!(id == grant.id, WorkerError::Denied);
                let host = host.ok_or(WorkerError::WaitingForHost)?;
                let output = tokio::select! {
                    biased;
                    ended = receive::<DispatchReply>(&mut stream) => return ended?.finish(),
                    result = host => result.map_err(|error| error.downcast::<WorkerError>().unwrap_or(WorkerError::Uncertain)),
                };
                send(&mut stream, &serde_json::to_vec(&output)?).await?;
                reply = receive(&mut stream).await?;
            }
            reply.finish()
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(WorkerError::Canceled.into()),
            result = timeout(duration.saturating_add(DEADLINE), session) => {
                result.map_err(|_| WorkerError::Uncertain)?
                    .map_err(|error| error.downcast::<WorkerError>().unwrap_or(WorkerError::Uncertain).into())
            }
        }
    }

    async fn call(&self, request: Request) -> Result<Reply> {
        if let Some(peer) = &self.remote {
            return peer.call(request).await;
        }
        let payload = serde_json::to_vec(&request)?;
        ensure!(payload.len() <= MAX_FRAME, CoordinatorError::Invalid);
        let mut started = false;
        for delay in [0, 25, 50, 100, 200, 400, 800] {
            sleep(Duration::from_millis(delay)).await;
            match timeout(DEADLINE, self.exchange(&payload)).await {
                Ok(Ok(response)) => return Ok(response?),
                Ok(Err(error)) if error.is::<CoordinatorError>() => return Err(error),
                _ => {
                    if !started && let Some(helper) = &self.helper {
                        self.start(helper)?;
                        started = true;
                    }
                }
            }
        }
        Err(CoordinatorError::Unavailable.into())
    }

    async fn connect(&self) -> Result<UnixStream> {
        let mut stream = UnixStream::connect(socket(&self.root)?).await?;
        check_user(&stream)?;
        let token = tokio::fs::read(self.root.join("token")).await?;
        ensure!(token.len() == 16, CoordinatorError::Denied);
        stream.write_u16(PROTOCOL).await?;
        stream.write_all(&token).await?;
        stream.write_all(self.profile.as_bytes()).await?;
        match stream.read_u8().await? {
            0 => {}
            1 => return Err(CoordinatorError::Incompatible.into()),
            _ => return Err(CoordinatorError::Denied.into()),
        }
        Ok(stream)
    }
    async fn exchange(&self, payload: &[u8]) -> Result<Response> {
        let mut stream = self.connect().await?;
        send(&mut stream, payload).await?;
        receive(&mut stream).await
    }
}

fn check_user(stream: &UnixStream) -> Result<()> {
    ensure!(
        stream.peer_cred()?.uid() == rustix::process::geteuid().as_raw(),
        CoordinatorError::Denied
    );
    Ok(())
}

pub(crate) async fn send(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    payload: &[u8],
) -> Result<()> {
    ensure!(payload.len() <= MAX_FRAME, CoordinatorError::Invalid);
    stream.write_u32(u32::try_from(payload.len())?).await?;
    stream.write_all(payload).await?;
    Ok(())
}

pub(crate) async fn receive<T: DeserializeOwned>(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> Result<T> {
    let length = usize::try_from(stream.read_u32().await?)?;
    ensure!(length <= MAX_FRAME, CoordinatorError::Invalid);
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) async fn handle(
    store: &Store,
    root: &Path,
    profile: Uuid,
    request: Request,
) -> Result<Reply> {
    match request {
        Request::Ping => Ok(Reply::Ready),
        Request::Supervise { run } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            Ok(Reply::Supervision(store.supervision(run).await?))
        }
        Request::Decide {
            run,
            sequence,
            decision,
        } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            store.control(run, sequence, decision).await?;
            Ok(Reply::Ready)
        }
        Request::Repair { launch, repair } => {
            ensure!(
                store.owns_run(profile, repair.parent).await?,
                CoordinatorError::Denied
            );
            let (catalog, _) = crate::worker::profile_catalog(root, profile)?;
            let plan = launch.validate_plan(profile, &CoordinatorRef::Local, &catalog)?;
            Ok(Reply::Run(
                store
                    .submit_repair(launch.key, plan, &launch.package_digest, repair)
                    .await?,
            ))
        }
        Request::Dispatch(_) | Request::Preview { .. } => Err(CoordinatorError::Denied.into()),
        Request::Status { run } | Request::Cancel { run } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            loop {
                let sequence = store.sequence(run).await?;
                let status = store
                    .commands(run, sequence)
                    .await?
                    .into_iter()
                    .find_map(|command| {
                        if let workflow_core::Command::Finish(status) = command {
                            Some(status)
                        } else {
                            None
                        }
                    });
                if matches!(request, Request::Status { .. }) {
                    return Ok(Reply::Status(status));
                }
                if status.is_some() {
                    return Ok(Reply::Ready);
                }
                match store.apply(run, sequence, RunEvent::Cancel).await {
                    Ok(_) => return Ok(Reply::Ready),
                    Err(error) if matches!(error.downcast_ref(), Some(StoreError::Conflict)) => {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Request::Failure { run } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            Ok(Reply::Failure(store.failure(run).await?))
        }
        Request::Activity { run } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            Ok(Reply::Activity(store.activity(run).await?))
        }
        Request::Pending { run } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            Ok(Reply::Pending(store.pending(run).await?))
        }
        Request::Submit(launch) => {
            let (catalog, _) = crate::worker::profile_catalog(root, profile)?;
            let plan = launch.validate_plan(profile, &CoordinatorRef::Local, &catalog)?;
            let capacity = if adapters::PARALLEL_BRANCHES.iter().any(|group| {
                group
                    .iter()
                    .all(|kind| plan.graph.nodes.iter().any(|node| node.node_type == *kind))
            }) {
                3
            } else {
                1
            };
            let run = store
                .submit(
                    launch.key,
                    plan,
                    launch.owner,
                    &launch.package_digest,
                    capacity,
                )
                .await?;
            Ok(Reply::Run(run))
        }
        Request::Events { run, after } => {
            ensure!(
                store.owns_run(profile, run).await?,
                CoordinatorError::Denied
            );
            const PAGE_SIZE: usize = 64;
            let rows = store
                .event_page(run, after, i64::try_from(PAGE_SIZE + 1)?)
                .await?;
            let mut page = Vec::new();
            let mut cursor = after;
            // Reserve room for the response envelope and cursor.
            let mut remaining = MAX_FRAME - 128;
            for (sequence, event) in rows {
                let length = serde_json::to_vec(&event)?.len() + 1;
                if page.len() == PAGE_SIZE || length > remaining {
                    ensure!(!page.is_empty(), CoordinatorError::Invalid);
                    return Ok(Reply::Events {
                        page,
                        next: Some(cursor),
                    });
                }
                remaining -= length;
                cursor = sequence;
                page.push(event);
            }
            Ok(Reply::Events { page, next: None })
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Dispatch {
    grant: Grant,
    attempt: Uuid,
    duration: Duration,
    database: bool,
}

#[derive(Serialize, Deserialize)]
enum DispatchReply {
    Query(Uuid),
    Finished(std::result::Result<(), WorkerError>),
}

impl DispatchReply {
    fn finish(self) -> Result<()> {
        let Self::Finished(result) = self else {
            return Err(WorkerError::Denied.into());
        };
        Ok(result?)
    }
}

fn local_worker_id(root: &Path, profile: Uuid) -> Uuid {
    Uuid::new_v5(&profile, root.as_os_str().as_encoded_bytes())
}

async fn dispatch(
    stream: &mut UnixStream,
    root: &Path,
    store: &Store,
    profile: Uuid,
    request: Dispatch,
    provider: &ProviderSource,
) -> Result<()> {
    let Dispatch {
        grant,
        attempt,
        duration,
        database,
    } = request;
    ensure!(
        grant.valid_trust()
            && profile == grant.scope.profile
            && grant.worker == local_worker_id(root, profile)
            && store.owns_run(profile, grant.run).await?
            && duration <= Duration::from_secs(86400),
        WorkerError::Denied
    );
    let attempt = store
        .pending(grant.run)
        .await?
        .into_iter()
        .find(|pending| pending.id == attempt)
        .ok_or(WorkerError::Stale)?;
    let graph = store.graph(grant.run).await?;
    ensure!(
        graph.workspace == Some(grant.scope.workspace)
            && attempt.node == grant.node.id
            && graph.nodes.contains(&grant.node),
        WorkerError::Denied
    );
    let (service, mut host, _provider_home) = match grant.node.node_type.as_str() {
        "db_query" if database => {
            let (service, receiver) = Service::database(grant.endpoint.ok_or(WorkerError::Denied)?);
            (service, Some(receiver), None)
        }
        _ if crate::worker::is_sandboxed(&grant.node) => (
            crate::worker::community_service(root, profile, &grant.node)?,
            None,
            None,
        ),
        _ if crate::worker::is_core_node(&grant.node) => {
            let service = Service::Core {
                broker: Broker::new(root, profile)?,
                static_data: StaticData::open(store).await?,
                now_ms: i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?,
            };
            (service, None, None)
        }
        _ => {
            let (service, home) = registered_service(&grant, provider).await?;
            (service, None, home)
        }
    };
    let worker = Worker::trusted(grant, root.join("artifacts"), service)?;
    let command = workflow_core::Command::Dispatch(attempt);
    let run = worker.dispatch(store, &command, duration, CancellationToken::new());
    let exchange = async {
        if let Some(receiver) = host.as_mut() {
            let query = receiver.recv().await.ok_or(WorkerError::Uncertain)?;
            send(
                stream,
                &serde_json::to_vec(&DispatchReply::Query(query.grant))?,
            )
            .await?;
            let response = receive(stream).await?;
            query
                .reply
                .send(response)
                .map_err(|_| WorkerError::Uncertain)?;
        }
        // The authenticated session itself is the revocable host grant.
        stream.read_u8().await?;
        Err(WorkerError::Canceled.into())
    };
    tokio::select! {
        biased;
        result = exchange => result,
        result = run => result.map(|_|()),
    }
}

pub(crate) async fn registered_service(
    grant: &Grant,
    provider: &ProviderSource,
) -> Result<(Service, Option<tempfile::TempDir>)> {
    let mut home = None;
    let service = match grant.node.node_type.as_str() {
        "harness_step" | "skill" => {
            let kind: NodeKind = serde_json::from_value(grant.node.configuration.clone())?;
            let (NodeKind::HarnessStep { harness, .. } | NodeKind::Skill { harness, .. }) = kind
            else {
                return Err(WorkerError::Denied.into());
            };
            let directory = home.insert(tempfile::tempdir()?);
            crate::providers::service(provider, grant, harness, directory.path()).await?
        }
        kind if adapters::EXTERNAL.contains(&kind) => {
            let reference =
                adapters::validate(&grant.node, grant.scope)?.ok_or(WorkerError::Denied)?;
            ensure!(
                Some(reference.endpoint) == grant.endpoint
                    && reference.credential == grant.credential,
                WorkerError::Denied
            );
            match provider {
                ProviderSource::System => adapters::resolve(reference).await?,
                #[cfg(feature = "test-support")]
                ProviderSource::Disposable(_, _, registrations) => {
                    let expected = serde_json::to_value(&reference)?;
                    let record = registrations
                        .iter()
                        .find(|value| value["reference"] == expected)
                        .ok_or(WorkerError::Denied)?;
                    Service::External(serde_json::from_value(record.clone())?)
                }
            }
        }
        _ => Service::None,
    };
    Ok((service, home))
}

async fn handshake(stream: &mut UnixStream, token: Uuid) -> Result<Option<(Uuid, Request)>> {
    check_user(stream)?;
    let version = stream.read_u16().await?;
    let supplied = stream.read_u128().await?;
    let profile = Uuid::from_u128(stream.read_u128().await?);
    if version != PROTOCOL {
        stream.write_u8(1).await?;
        return Ok(None);
    }
    if supplied != token.as_u128() || profile.is_nil() {
        stream.write_u8(2).await?;
        return Ok(None);
    }
    stream.write_u8(0).await?;
    let request = receive(stream).await?;
    Ok(Some((profile, request)))
}

async fn serve_one(
    mut stream: UnixStream,
    token: Uuid,
    store: &Store,
    root: &Path,
    provider: &ProviderSource,
) -> Result<()> {
    let Some((profile, request)) = timeout(DEADLINE, handshake(&mut stream, token)).await?? else {
        return Ok(());
    };
    if let Request::Dispatch(dispatch_request) = request {
        let result = dispatch(
            &mut stream,
            root,
            store,
            profile,
            *dispatch_request,
            provider,
        )
        .await
        .map_err(|error| {
            error
                .downcast::<WorkerError>()
                .unwrap_or(WorkerError::Uncertain)
        });
        let bytes = serde_json::to_vec(&DispatchReply::Finished(result))?;
        return timeout(DEADLINE, send(&mut stream, &bytes)).await?;
    }
    timeout(DEADLINE, async {
        let result = handle(store, root, profile, request)
            .await
            .map_err(|error| {
                if error.downcast_ref() == Some(&StoreError::Conflict) {
                    CoordinatorError::Conflict
                } else if matches!(
                    error.downcast_ref(),
                    Some(StoreError::Denied | StoreError::Closed)
                ) || error.is::<workflow_core::scheduler::AuthorizationError>()
                {
                    CoordinatorError::Denied
                } else {
                    error
                        .downcast::<CoordinatorError>()
                        .unwrap_or(CoordinatorError::Unavailable)
                }
            });
        let bytes = serde_json::to_vec(&result)?;
        send(&mut stream, &bytes).await
    })
    .await?
}

pub async fn serve(root: &Path) -> Result<()> {
    serve_with(root, ProviderSource::System).await
}

#[cfg(feature = "test-support")]
pub async fn serve_with_test_provider(
    root: &Path,
    reference: crate::providers::ProviderRef,
    executable: PathBuf,
) -> Result<()> {
    serve_with_fixtures(root, reference, executable, Vec::new()).await
}

#[cfg(feature = "test-support")]
pub(crate) async fn serve_with_fixtures(
    root: &Path,
    reference: crate::providers::ProviderRef,
    executable: PathBuf,
    registrations: Vec<serde_json::Value>,
) -> Result<()> {
    serve_with(
        root,
        ProviderSource::Disposable(reference, executable, registrations.into()),
    )
    .await
}

async fn serve_with(root: &Path, provider: ProviderSource) -> Result<()> {
    private_directory(root)?;
    let root = root.canonicalize()?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("daemon.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let socket = socket(&root)?;
    if socket.try_exists()? {
        fs::remove_file(&socket)?;
    }
    let store = Store::open(&root.join("runs.sqlite")).await?;
    store.recover().await?;
    let token = Uuid::new_v4();
    let mut temp = tempfile::NamedTempFile::new_in(&root)?;
    temp.write_all(token.as_bytes())?;
    temp.persist(root.join("token"))?;
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let mut sweep = tokio::time::interval(Duration::from_secs(1));
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = sweep.tick() => {
                store.expire_leases().await?;
            }
            connection = listener.accept() => {
                let (stream, _) = connection?;
                let store = store.clone();
                let root=root.clone();
                let provider=provider.clone();
                tokio::spawn(async move {
                    if serve_one(stream,token,&store,&root,&provider).await.is_err(){eprintln!("Workflow IPC request failed")}
                });
            }
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use workflow_core::WorkflowGraph;

    fn launch(profile: Uuid) -> Result<Launch> {
        let mut revision = WorkflowGraph::template_agents_skill_loop().to_v2(profile)?;
        revision.nodes.truncate(2);
        revision.edges.truncate(1);
        revision.workspace = Some(Uuid::new_v4());
        revision.description = "private-draft-marker".into();
        Ok(Launch {
            key: Uuid::new_v4(),
            revision,
            owner: CoordinatorRef::Local,
            package_digest: "a".repeat(64),
        })
    }

    #[test]
    fn installed_community_nodes_are_planned_and_uninstalled_ones_are_blocked() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let package = root.path().join("pkg");
        fs::create_dir_all(package.join("dist"))?;
        fs::write(
            package.join("package.json"),
            r#"{"name":"n8n-nodes-fixture","version":"1.0.0","n8n":{"n8nNodesApiVersion":1,"nodes":["dist/Fixture.node.js"],"credentials":[]}}"#,
        )?;
        fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
        let installed = crate::community::install_into(root.path(), &package, profile)?.nodes[0]
            .kind
            .clone();
        let file = workflow_core::n8n::read(
            format!(
                r#"{{"name":"W","nodes":[
                {{"parameters":{{}},"type":"{installed}","typeVersion":1,"position":[0,0],"id":"a","name":"A"}},
                {{"parameters":{{}},"type":"acme.absent","typeVersion":1,"position":[0,0],"id":"b","name":"B"}}],"connections":{{}}}}"#
            )
            .as_bytes(),
        )?;
        let mut revision = workflow_core::n8n::to_graph(&file, profile)?;
        revision.workspace = Some(Uuid::new_v4());
        let launch = Launch {
            key: Uuid::new_v4(),
            owner: CoordinatorRef::Local,
            revision,
            package_digest: "a".repeat(64),
        };
        let (catalog, _) = crate::worker::profile_catalog(root.path(), profile)?;
        let plan = launch.validate_plan(profile, &CoordinatorRef::Local, &catalog)?;
        assert!(!plan.blocked.contains("a"), "installed node must run");
        assert!(plan.blocked.contains("b"), "uninstalled node stays blocked");
        let plan = launch.validate_plan(
            profile,
            &CoordinatorRef::Local,
            &crate::worker::runtime_catalog()?,
        )?;
        assert!(plan.blocked.contains("a"));
        Ok(())
    }

    fn n8n_launch(profile: Uuid, nodes: &str, connections: &str) -> Result<Launch> {
        let file = workflow_core::n8n::read(
            format!(r#"{{"name":"W","nodes":[{nodes}],"connections":{connections}}}"#).as_bytes(),
        )?;
        let mut revision = workflow_core::n8n::to_graph(&file, profile)?;
        revision.workspace = Some(Uuid::new_v4());
        Ok(Launch {
            key: Uuid::new_v4(),
            owner: CoordinatorRef::Local,
            revision,
            package_digest: "a".repeat(64),
        })
    }

    #[test]
    fn unresolved_n8n_nodes_block_only_their_branch() -> Result<()> {
        let profile = Uuid::new_v4();
        let launch = n8n_launch(
            profile,
            r#"{"parameters":{},"type":"n8n-nodes-base.manualTrigger","typeVersion":1,"position":[0,0],"id":"t","name":"T"},
            {"parameters":{},"type":"n8n-nodes-base.slack","typeVersion":2,"position":[0,0],"id":"slack","name":"Slack"},
            {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"after","name":"After"},
            {"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"fine","name":"Fine"}"#,
            r#"{"T":{"main":[[{"node":"Slack","type":"main","index":0},{"node":"Fine","type":"main","index":0}]]},
            "Slack":{"main":[[{"node":"After","type":"main","index":0}]]}}"#,
        )?;
        let plan = launch.validate_plan(
            profile,
            &CoordinatorRef::Local,
            &crate::worker::runtime_catalog()?,
        )?;
        assert!(plan.blocked.contains("slack"));
        assert!(!plan.blocked.contains("t") && !plan.blocked.contains("fine"));
        Ok(())
    }

    #[test]
    fn core_n8n_nodes_pass_and_null_configured_legacy_nodes_stay_denied() -> Result<()> {
        let profile = Uuid::new_v4();
        let n8n = n8n_launch(
            profile,
            r#"{"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a","name":"A"}"#,
            "{}",
        )?;
        let catalog = crate::worker::runtime_catalog()?;
        let plan = n8n.validate_plan(profile, &CoordinatorRef::Local, &catalog)?;
        assert!(plan.blocked.is_empty());

        let mut legacy = launch(profile)?;
        legacy.revision.nodes[0].configuration = serde_json::Value::Null;
        assert!(
            legacy
                .validate_plan(profile, &CoordinatorRef::Local, &catalog)
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn gpui_b_recovery_reserves_once_and_keeps_offline_owner() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("owner");
        let profile = Uuid::new_v4();
        let request = launch(profile)?;
        let client = Coordinator::new(&root, profile)?;
        let path = root.join(request.key.to_string());
        fs::create_dir(&path)?;
        assert!(client.pin(&request, &[]).await.is_err());
        fs::remove_dir(&path)?;

        let (first, second) = tokio::join!(client.pin(&request, &[]), client.pin(&request, &[]));
        use Reservation::{New, Recorded};
        assert!(matches!(
            (first?, second?),
            (New, Recorded) | (Recorded, New)
        ));
        drop(client);

        let reopened = Coordinator::new(&root, profile)?;
        assert_eq!(
            reopened.pinned_owner(request.key).await?,
            CoordinatorRef::Local
        );
        assert!(reopened.connect().await.is_err());
        assert_eq!(reopened.pin(&request, &[]).await?, Recorded);
        assert!(!fs::read_to_string(path)?.contains(&request.revision.description));
        assert!(
            Coordinator::new(&root, Uuid::new_v4())?
                .pinned_owner(request.key)
                .await
                .is_err()
        );
        let mut changed = request.clone();
        changed.revision.workspace = Some(Uuid::new_v4());
        assert!(reopened.pin(&changed, &[]).await.is_err());
        assert!(!root.join("runs.sqlite").try_exists()?);
        Ok(())
    }

    #[tokio::test]
    async fn gpui_b_recovery_lost_reply_and_late_submission() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("owner");
        let database = root.join("runs.sqlite");
        let profile = Uuid::new_v4();
        let request = launch(profile)?;
        let client = Coordinator::new(&root, profile)?;
        let store = Store::open(&database).await?;
        assert_eq!(client.pin(&request, &[]).await?, Reservation::New);
        let submit = || Request::Submit(Box::new(request.clone()));
        let (mut server, receiver) = UnixStream::pair()?;
        let reply = Response::Ok(handle(&store, &root, profile, submit()).await?);
        drop(receiver);
        assert!(
            send(&mut server, &serde_json::to_vec(&reply)?)
                .await
                .is_err()
        );
        drop(store);
        drop(client);

        let reopened = Coordinator::new(&root, profile)?;
        assert_eq!(reopened.pin(&request, &[]).await?, Reservation::Recorded);
        let store = Store::open(&database).await?;
        let run = store
            .resolve_launch(
                request.key,
                &request.revision,
                &request.package_digest,
                false,
            )
            .await?
            .context("missing run after lost reply")?;
        assert!(
            matches!(handle(&store, &root, profile, submit()).await?, Reply::Run(existing) if existing == run)
        );
        assert_eq!(store.events(run, 0).await?, vec![(1, RunEvent::Start)]);

        let cancelled = launch(profile)?;
        assert_eq!(reopened.pin(&cancelled, &[]).await?, Reservation::New);
        assert!(
            store
                .resolve_launch(
                    cancelled.key,
                    &cancelled.revision,
                    &cancelled.package_digest,
                    true
                )
                .await?
                .is_none()
        );
        drop(store);
        let store = Store::open(&database).await?;
        let late = handle(&store, &root, profile, Request::Submit(Box::new(cancelled))).await;
        assert_eq!(
            late.err()
                .and_then(|error| error.downcast::<StoreError>().ok()),
            Some(StoreError::Conflict)
        );
        Ok(())
    }
}
