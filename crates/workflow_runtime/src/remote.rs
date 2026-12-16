use crate::{
    Coordinator, CoordinatorError, Effect, Launch, Store, StoreError,
    artifacts::{Artifacts, Scope, scoped_file},
    coordinator::{PROTOCOL, Reply, Request, Response, handle, private_directory, receive, send},
    providers::{ProviderRef, ProviderSource},
    worker::{Grant, Service, Trust, Worker, WorkerError, adapters, media},
};
use agent_harness::CancellationToken;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
    server::WebPkiClientVerifier,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::{Mutex, Semaphore},
    time::{sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, client::TlsStream};
use uuid::Uuid;
use workflow_core::{Attempt, CoordinatorRef, Node, OutputRef, RunEvent};

const LIMIT: u64 = 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Destination {
    scope: Scope,
    server: Uuid,
}

impl Destination {
    fn from_launch(launch: &Launch) -> Result<Self> {
        let CoordinatorRef::Server { profile, server } = launch.owner else {
            return Err(CoordinatorError::Denied.into());
        };
        let workspace = launch.revision.workspace.ok_or(CoordinatorError::Denied)?;
        ensure!(
            !server.is_nil() && !workspace.is_nil() && profile == launch.revision.profile,
            CoordinatorError::Denied
        );
        Ok(Self {
            scope: Scope { profile, workspace },
            server,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct WorkerOffer {
    pub worker: Uuid,
    pub scope: Scope,
    pub tools: Vec<String>,
    pub cpu: u32,
    pub ram_bytes: u64,
    pub gpu: Option<String>,
    pub storage_bytes: u64,
    pub slots: u16,
}

#[derive(Serialize, Deserialize)]
pub struct Job {
    pub scope: Scope,
    pub worker: Uuid,
    pub tool: String,
    pub cpu: u32,
    pub ram_bytes: u64,
    pub gpu: Option<String>,
    pub storage_bytes: u64,
}

pub fn select_worker(job: &Job, candidates: &[WorkerOffer]) -> Result<Option<Uuid>> {
    ensure!(
        !job.scope.profile.is_nil()
            && !job.scope.workspace.is_nil()
            && !job.worker.is_nil()
            && !job.tool.is_empty(),
        CoordinatorError::Denied
    );
    Ok(candidates
        .iter()
        .find(|offer| {
            offer.worker == job.worker
                && offer.scope == job.scope
                && offer.tools.contains(&job.tool)
                && offer.cpu >= job.cpu
                && offer.ram_bytes >= job.ram_bytes
                && offer.storage_bytes >= job.storage_bytes
                && job
                    .gpu
                    .as_ref()
                    .is_none_or(|gpu| offer.gpu.as_ref() == Some(gpu))
                && offer.slots > 0
        })
        .map(|offer| offer.worker))
}

fn placement(scope: Scope, node: &Node) -> Result<Job> {
    ensure!(
        matches!(
            node.node_type.as_str(),
            "context_file" | "condition_loop" | "bun"
        ),
        "Server supports file, condition and isolated Bun steps only"
    );
    Ok(Job {
        scope,
        worker: node
            .worker
            .context("Choose an enrolled worker UUID for every server step")?,
        tool: node.node_type.clone(),
        cpu: 1,
        ram_bytes: if node.node_type == "bun" {
            256 * LIMIT
        } else {
            64 * LIMIT
        },
        gpu: None,
        storage_bytes: 4 * LIMIT,
    })
}

type Files = BTreeMap<String, String>;

#[derive(Clone)]
pub struct TransferPreview {
    launch_hash: [u8; 32],
    files: Files,
}

impl TransferPreview {
    pub fn files(&self) -> impl Iterator<Item = (&str, usize)> {
        self.files.iter().map(|(path, data)| {
            (
                path.as_str(),
                data.len() / 4 * 3 - data.bytes().rev().take_while(|byte| *byte == b'=').count(),
            )
        })
    }
}

fn file_path(node: &Node) -> Result<Option<&str>> {
    if node.node_type != "context_file" {
        return Ok(None);
    }
    let path = node
        .configuration
        .get("path")
        .and_then(|path| path.as_str())
        .ok_or(CoordinatorError::Invalid)?;
    ensure!(
        !path.is_empty()
            && !path.chars().any(char::is_control)
            && Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Choose a project-relative file"
    );
    Ok(Some(path))
}

fn resident_step(node: &Node) -> bool {
    matches!(
        node.node_type.as_str(),
        "document"
            | "harness_step"
            | "comfyui"
            | "voiceover"
            | "music"
            | "render"
            | "publish"
            | "frontend"
            | "backend"
            | "floci-docker"
            | "dev-tests"
            | "aws-deploy"
    )
}

pub async fn preflight(launch: &Launch) -> Result<TransferPreview> {
    let destination = Destination::from_launch(launch)?;
    // The destination validates again against its own installed packages.
    launch.validate_plan(
        destination.scope.profile,
        &launch.owner,
        &crate::worker::runtime_catalog()?,
    )?;
    let root = Path::new(
        launch
            .revision
            .cwd
            .as_deref()
            .context("Select the project root")?,
    );
    ensure!(root.is_absolute(), CoordinatorError::Denied);
    let resident = launch.revision.nodes.iter().any(resident_step);
    let mut files = Files::new();
    let mut remaining = LIMIT;
    for node in &launch.revision.nodes {
        if resident {
            ensure!(
                resident_step(node) && node.worker.is_some_and(|id| !id.is_nil()),
                "Assign the recipe to an enrolled server worker"
            );
            continue;
        }
        placement(destination.scope, node)?;
        if let Some(path) = file_path(node)?
            && !files.contains_key(path)
        {
            let mut bytes = Vec::new();
            scoped_file(root, Path::new(path))?
                .take(remaining + 1)
                .read_to_end(&mut bytes)
                .await?;
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or(WorkerError::Quota)?;
            files.insert(path.into(), STANDARD.encode(bytes));
        }
    }
    Ok(TransferPreview {
        launch_hash: Sha256::digest(serde_json::to_vec(launch)?).into(),
        files,
    })
}

#[derive(Clone, Serialize, Deserialize)]
struct Endpoint {
    destination: Destination,
    address: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Policy {
    destination: Destination,
    address: String,
    workers: BTreeMap<Uuid, Vec<String>>,
    concurrency: u16,
    resident: Option<Resident>,
}

#[derive(Serialize, Deserialize)]
struct Resident {
    worker: Uuid,
    project: PathBuf,
    revision: workflow_core::GraphV2,
    package_digest: String,
    provider: Option<ProviderRef>,
}

impl Resident {
    fn digest(&self) -> Result<String> {
        Ok(format!(
            "resident:{:x}",
            Sha256::digest(serde_json::to_vec(self)?)
        ))
    }

    fn grant(&self, scope: Scope, run: Uuid, node: &Node) -> Result<Grant> {
        ensure!(
            node.worker == Some(self.worker) && resident_step(node),
            CoordinatorError::Denied
        );
        let (endpoint, credential) = if node.node_type == "harness_step" {
            let provider = self.provider.ok_or(CoordinatorError::Denied)?;
            ensure!(provider.profile == scope.profile, CoordinatorError::Denied);
            (Some(provider.endpoint), Some(provider.credential))
        } else if let Some(reference) = adapters::validate(node, scope)? {
            (Some(reference.endpoint), reference.credential)
        } else {
            (None, None)
        };
        Ok(Grant {
            trust: Trust::Trusted,
            id: Uuid::new_v4(),
            run,
            worker: self.worker,
            scope,
            root: self.project.clone(),
            node: node.clone(),
            endpoint,
            credential,
            quota: if media::supports(&node.node_type) {
                media::MEDIA_LIMIT
            } else {
                LIMIT
            },
        })
    }
}

fn roots(root: &Path) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(root.join("ca.pem"))?)?;
    Ok(roots)
}

fn identity(root: &Path) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    Ok((
        vec![CertificateDer::from_pem_file(root.join("identity.pem"))?],
        PrivateKeyDer::from_pem_file(root.join("key.pem"))?,
    ))
}

#[derive(Clone)]
pub(crate) struct Peer {
    endpoint: Arc<Endpoint>,
    connector: TlsConnector,
    certificate: CertificateDer<'static>,
}

#[derive(Serialize, Deserialize)]
enum Message {
    Prepare {
        launch: Box<Launch>,
        hash: [u8; 32],
        cancel: bool,
    },
    Control(Request),
    Poll(WorkerOffer),
}

impl Peer {
    fn open(root: &Path) -> Result<Self> {
        private_directory(root)?;
        let endpoint: Endpoint = serde_json::from_slice(&fs::read(root.join("endpoint.json"))?)?;
        let (certs, key) = identity(root)?;
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots(root)?)
                .with_client_auth_cert(certs, key)?;
        Ok(Self {
            endpoint: Arc::new(endpoint),
            connector: TlsConnector::from(Arc::new(config)),
            certificate: CertificateDer::from_pem_file(root.join("server.pem"))?,
        })
    }

    async fn connect(&self) -> Result<TlsStream<TcpStream>> {
        let stream = TcpStream::connect(&self.endpoint.address).await?;
        let mut stream = self
            .connector
            .connect(ServerName::try_from(self.endpoint.name.clone())?, stream)
            .await?;
        ensure!(
            stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                == Some(&self.certificate),
            CoordinatorError::Denied
        );
        let (version, destination): (u16, Destination) = receive(&mut stream).await?;
        ensure!(
            version == PROTOCOL && destination == self.endpoint.destination,
            CoordinatorError::Denied
        );
        Ok(stream)
    }

    pub(crate) async fn call(&self, request: Request) -> Result<Reply> {
        timeout(DEADLINE, async {
            let mut stream = self.connect().await?;
            send(
                &mut stream,
                &serde_json::to_vec(&Message::Control(request))?,
            )
            .await?;
            Ok(receive::<Response>(&mut stream).await??)
        })
        .await?
    }
}

fn contains_output(events: impl IntoIterator<Item = RunEvent>, id: Uuid) -> bool {
    events.into_iter().any(|event|matches!(event,RunEvent::Succeeded{outputs,..} if outputs.iter().any(|output|output.id==id)))
}

impl Coordinator {
    pub fn remote(root: &Path, launch: &Launch) -> Result<Self> {
        let destination = Destination::from_launch(launch)?;
        let Scope { profile, workspace } = destination.scope;
        let mut client = Self::new(root, profile)?;
        let peer = Peer::open(&root.join(format!("{profile}-{workspace}-{}", destination.server)))?;
        ensure!(
            peer.endpoint.destination == destination,
            CoordinatorError::Denied
        );
        client.remote = Some(peer);
        Ok(client)
    }

    pub async fn preview(&self, scope: Scope, run: Uuid, id: Uuid) -> Result<(String, Vec<u8>)> {
        if let Some(peer) = &self.remote {
            ensure!(
                scope == peer.endpoint.destination.scope,
                CoordinatorError::Denied
            );
            let (artifact, bytes) = timeout(Duration::from_secs(35), async {
                let mut stream = peer.connect().await?;
                send(
                    &mut stream,
                    &serde_json::to_vec(&Message::Control(Request::Preview { run, id }))?,
                )
                .await?;
                match receive::<Response>(&mut stream).await?? {
                    Reply::Preview { artifact, encoded } if artifact.size <= LIMIT => {
                        Ok((artifact, STANDARD.decode(encoded)?))
                    }
                    Reply::PreviewStream(artifact) => {
                        ensure!(
                            artifact.scope == scope
                                && artifact.id == id
                                && artifact.media_type == "video/mp4"
                                && artifact.size <= media::MEDIA_LIMIT,
                            CoordinatorError::Invalid
                        );
                        let mut bytes = vec![0; usize::try_from(artifact.size)?];
                        stream.read_exact(&mut bytes).await?;
                        Ok((artifact, bytes))
                    }
                    _ => Err(anyhow::Error::from(CoordinatorError::Incompatible)),
                }
            })
            .await??;
            ensure!(
                artifact.scope == scope
                    && artifact.id == id
                    && artifact.size == bytes.len() as u64
                    && artifact.hash == <[u8; 32]>::from(Sha256::digest(&bytes)),
                CoordinatorError::Invalid
            );
            Ok((artifact.media_type, bytes))
        } else {
            ensure!(
                contains_output(self.events(run, 0).await?, id),
                CoordinatorError::Denied
            );
            let artifacts = self.artifacts(scope)?;
            let artifact = artifacts.lookup(id).await?;
            let limit = if artifact.media_type == "video/mp4" {
                crate::worker::media::MEDIA_LIMIT
            } else {
                LIMIT
            };
            let bytes = artifacts.read(&artifact, limit).await?;
            Ok((artifact.media_type, bytes))
        }
    }

    async fn prepare(
        &self,
        launch: &Launch,
        preview: &TransferPreview,
        cancel: bool,
    ) -> Result<(TlsStream<TcpStream>, Option<Uuid>)> {
        let peer = self.remote.as_ref().ok_or(CoordinatorError::Denied)?;
        ensure!(
            Destination::from_launch(launch)? == peer.endpoint.destination
                && preview.launch_hash
                    == <[u8; 32]>::from(Sha256::digest(serde_json::to_vec(launch)?)),
            CoordinatorError::Denied
        );
        let mut revision = launch.clone();
        revision.revision.cwd = None;
        let files = serde_json::to_vec(&preview.files)?;
        let hash = Sha256::digest(&files).into();
        let payload = serde_json::to_vec(&Message::Prepare {
            launch: Box::new(revision),
            hash,
            cancel,
        })?;
        let fingerprint = Sha256::new()
            .chain_update(peer.certificate.as_ref())
            .chain_update(hash)
            .finalize();
        self.pin(launch, &fingerprint).await?;
        let mut stream = peer.connect().await?;
        send(&mut stream, &payload).await?;
        match receive::<Response>(&mut stream).await?? {
            Reply::Ready => Ok((stream, None)),
            Reply::Run(run) => Ok((stream, Some(run))),
            _ => Err(CoordinatorError::Incompatible.into()),
        }
    }

    pub async fn cancel_launch(
        &self,
        launch: &Launch,
        preview: &TransferPreview,
    ) -> Result<Option<Uuid>> {
        Ok(timeout(DEADLINE, self.prepare(launch, preview, true))
            .await??
            .1)
    }

    async fn send_approved(
        &self,
        launch: &Launch,
        preview: &TransferPreview,
    ) -> Result<(TlsStream<TcpStream>, Option<Uuid>)> {
        let (mut stream, run) = self.prepare(launch, preview, false).await?;
        if run.is_none() {
            send(&mut stream, &serde_json::to_vec(&preview.files)?).await?;
        }
        Ok((stream, run))
    }

    pub async fn submit_approved(
        &self,
        launch: &Launch,
        preview: &TransferPreview,
    ) -> Result<Uuid> {
        timeout(DEADLINE, async {
            let (mut stream, existing) = self.send_approved(launch, preview).await?;
            if let Some(run) = existing {
                return Ok(run);
            }
            match receive::<Response>(&mut stream).await?? {
                Reply::Run(run) => Ok(run),
                _ => Err(CoordinatorError::Incompatible.into()),
            }
        })
        .await?
    }
}

#[derive(Serialize, Deserialize)]
struct Lease {
    run: Uuid,
    attempt: Attempt,
    node: Node,
    file: Option<String>,
    inputs: Vec<(String, String, String)>,
}

#[derive(Serialize, Deserialize)]
struct Output {
    data: String,
    hash: [u8; 32],
}

struct Server {
    policy: Policy,
    provider: ProviderSource,
    active: Mutex<BTreeMap<Uuid, CancellationToken>>,
    root: PathBuf,
    store: Store,
    editor: CertificateDer<'static>,
    workers: BTreeMap<Uuid, CertificateDer<'static>>,
    acceptor: TlsAcceptor,
    _lock: fs::File,
}

fn persist_once(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut temporary = tempfile::NamedTempFile::new_in(root)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    let target = root.join(name);
    match temporary.persist_noclobber(&target) {
        Ok(_) => fs::File::open(root)?.sync_all()?,
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(fs::read(target)? == bytes, CoordinatorError::Conflict)
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

impl Server {
    async fn open(root: &Path) -> Result<Self> {
        private_directory(root)?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("daemon.lock"))?;
        lock.try_lock()?;
        let policy: Policy = serde_json::from_slice(&fs::read(root.join("server.json"))?)?;
        ensure!(policy.concurrency > 0, CoordinatorError::Invalid);
        if let Some(resident) = &policy.resident {
            let destination = policy.destination;
            ensure!(
                !resident.worker.is_nil()
                    && !policy.workers.contains_key(&resident.worker)
                    && resident.project.is_dir()
                    && resident.project.canonicalize()? == resident.project
                    && resident.revision.cwd.is_none()
                    && resident.revision.profile == destination.scope.profile
                    && resident.revision.workspace == Some(destination.scope.workspace)
                    && resident.revision.coordinator
                        == CoordinatorRef::Server {
                            profile: destination.scope.profile,
                            server: destination.server
                        }
                    && resident
                        .revision
                        .nodes
                        .iter()
                        .all(|node| resident_step(node) && node.worker == Some(resident.worker)),
                CoordinatorError::Denied
            );
        }
        let (certs, key) = identity(root)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots(root)?), provider.clone())
                .build()?;
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)?;
        let editor = CertificateDer::from_pem_file(root.join("editor.pem"))?;
        let mut workers = BTreeMap::new();
        for worker in policy.workers.keys() {
            let cert = CertificateDer::from_pem_file(root.join(format!("{worker}.pem")))?;
            ensure!(
                !worker.is_nil() && cert != editor && !workers.values().any(|other| other == &cert),
                CoordinatorError::Denied
            );
            workers.insert(*worker, cert);
        }
        persist_once(
            root,
            "destination.json",
            &serde_json::to_vec(&policy.destination)?,
        )?;
        let store = Store::open(&root.join("runs.sqlite")).await?;
        store.recover().await?;
        Ok(Self {
            policy,
            provider: ProviderSource::System,
            active: Mutex::default(),
            root: root.to_owned(),
            store,
            editor,
            workers,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            _lock: lock,
        })
    }

    async fn submit(
        &self,
        launch: Launch,
        hash: [u8; 32],
        cancel: bool,
        stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
    ) -> Result<Reply> {
        let destination = self.policy.destination;
        ensure!(
            Destination::from_launch(&launch)? == destination && launch.revision.cwd.is_none(),
            CoordinatorError::Denied
        );
        let (catalog, _) = crate::worker::profile_catalog(&self.root, destination.scope.profile)?;
        let plan = launch.validate_plan(destination.scope.profile, &launch.owner, &catalog)?;
        let resident = launch.revision.nodes.iter().any(resident_step);
        let digest = if resident {
            let approved = self
                .policy
                .resident
                .as_ref()
                .ok_or(CoordinatorError::Denied)?;
            ensure!(
                approved.revision == launch.revision
                    && approved.package_digest == launch.package_digest
                    && hash == <[u8; 32]>::from(Sha256::digest(b"{}")),
                CoordinatorError::Denied
            );
            approved.digest()?
        } else {
            format!("{}:{}", launch.package_digest, STANDARD.encode(hash))
        };
        if let Some(run) = self
            .store
            .resolve_launch(launch.key, &launch.revision, &digest, cancel)
            .await?
        {
            if cancel {
                self.control(Request::Cancel { run }).await?;
            }
            return Ok(Reply::Run(run));
        }
        if cancel {
            return Ok(Reply::Ready);
        }
        let mut required = std::collections::BTreeSet::new();
        for node in &launch.revision.nodes {
            if resident {
                self.resident_worker(Uuid::new_v4(), node).await?;
                continue;
            }
            let job = placement(destination.scope, node)?;
            ensure!(
                self.policy
                    .workers
                    .get(&job.worker)
                    .is_some_and(|tools| tools.contains(&job.tool)),
                CoordinatorError::Denied
            );
            if let Some(path) = file_path(node)? {
                required.insert(path);
            }
        }
        Artifacts::open(&self.root.join("artifacts"), destination.scope)?;
        send(stream, &serde_json::to_vec(&Response::Ok(Reply::Ready))?).await?;
        let files: Files = receive(stream).await?;
        ensure!(
            required.into_iter().eq(files.keys().map(String::as_str)),
            CoordinatorError::Denied
        );
        let mut remaining = LIMIT;
        for bytes in files.values() {
            remaining = remaining
                .checked_sub(STANDARD.decode(bytes)?.len() as u64)
                .ok_or(WorkerError::Quota)?;
        }
        let bytes = serde_json::to_vec(&files)?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(&bytes)) == hash,
            CoordinatorError::Invalid
        );
        persist_once(&self.root, &format!("{}.snapshot", launch.key), &bytes)?;
        let capacity = launch.revision.nodes.len().max(1);
        let run = self
            .store
            .submit(launch.key, plan, launch.owner, &digest, capacity)
            .await?;
        Ok(Reply::Run(run))
    }

    async fn control(&self, request: Request) -> Result<Reply> {
        let run = match &request {
            Request::Preview { run, .. }
            | Request::Supervise { run }
            | Request::Decide { run, .. }
            | Request::Failure { run }
            | Request::Activity { run }
            | Request::Status { run }
            | Request::Cancel { run }
            | Request::Events { run, .. }
            | Request::Pending { run } => *run,
            _ => return Err(CoordinatorError::Denied.into()),
        };
        let graph = self.store.graph(run).await?;
        let destination = self.policy.destination;
        ensure!(
            graph.workspace == Some(destination.scope.workspace)
                && graph.coordinator
                    == CoordinatorRef::Server {
                        profile: destination.scope.profile,
                        server: destination.server
                    },
            CoordinatorError::Denied
        );
        if let Request::Preview { id, .. } = request {
            let events = self.store.events(run, 0).await?;
            ensure!(
                contains_output(events.into_iter().map(|(_, event)| event), id),
                CoordinatorError::Denied
            );
            let artifacts = Artifacts::open(&self.root.join("artifacts"), destination.scope)?;
            let artifact = artifacts.lookup(id).await?;
            if artifact.media_type == "video/mp4" && artifact.size > LIMIT {
                ensure!(artifact.size <= media::MEDIA_LIMIT, WorkerError::Quota);
                return Ok(Reply::PreviewStream(artifact));
            }
            let encoded = STANDARD.encode(artifacts.read(&artifact, LIMIT).await?);
            return Ok(Reply::Preview { artifact, encoded });
        }
        let cancel = matches!(request, Request::Cancel { .. });
        let reply = handle(&self.store, &self.root, destination.scope.profile, request).await?;
        if cancel && let Some(token) = self.active.lock().await.get(&run) {
            token.cancel();
        }
        Ok(reply)
    }

    async fn reserve(&self, offer: &WorkerOffer) -> Result<Option<Lease>> {
        let scope = self.policy.destination.scope;
        let allowed = self
            .policy
            .workers
            .get(&offer.worker)
            .ok_or(CoordinatorError::Denied)?;
        ensure!(offer.scope == scope, CoordinatorError::Denied);
        for (run, key, digest) in self.store.queued_runs().await? {
            if digest.starts_with("resident:") {
                continue;
            }
            let graph = self.store.graph(run).await?;
            ensure!(
                graph.profile == scope.profile
                    && graph.workspace == Some(scope.workspace)
                    && graph.coordinator
                        == CoordinatorRef::Server {
                            profile: scope.profile,
                            server: self.policy.destination.server
                        },
                CoordinatorError::Denied
            );
            for attempt in self.store.pending(run).await? {
                let node = graph
                    .nodes
                    .iter()
                    .find(|node| node.id == attempt.node)
                    .ok_or(CoordinatorError::Invalid)?;
                let job = placement(scope, node)?;
                if !allowed.contains(&job.tool)
                    || select_worker(&job, std::slice::from_ref(offer))?.is_none()
                {
                    continue;
                }
                // Size every slot for the largest tool the worker can run concurrently.
                let slot_memory = if offer.tools.iter().any(|tool| tool == "bun") {
                    256 * LIMIT
                } else {
                    job.ram_bytes
                };
                let slots = u64::from(offer.slots)
                    .min(u64::from(offer.cpu))
                    .min(offer.storage_bytes / job.storage_bytes)
                    .min((offer.ram_bytes / slot_memory).max(1));
                let expiry =
                    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?
                        + 30000;
                match self
                    .store
                    .claim_reserved(
                        run,
                        attempt.id,
                        Effect::Idempotent,
                        expiry,
                        Some((offer.worker, u16::try_from(slots)?, self.policy.concurrency)),
                    )
                    .await
                {
                    Ok(()) => {
                        let id = attempt.id;
                        match self
                            .prepare_lease(run, key, &digest, &graph, node, attempt)
                            .await
                        {
                            Ok(lease) => return Ok(Some(lease)),
                            Err(error) => {
                                let reason = error
                                    .downcast::<WorkerError>()
                                    .unwrap_or(WorkerError::InputUnavailable);
                                self.record(run, RunEvent::Failed(id), Some(reason)).await?;
                                break;
                            }
                        }
                    }
                    Err(error)
                        if matches!(
                            error.downcast_ref(),
                            Some(StoreError::Conflict | StoreError::Stale)
                        ) =>
                    {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(None)
    }

    async fn prepare_lease(
        &self,
        run: Uuid,
        key: Uuid,
        digest: &str,
        graph: &workflow_core::GraphV2,
        node: &Node,
        attempt: Attempt,
    ) -> Result<Lease> {
        let scope = self.policy.destination.scope;
        let file = if let Some(path) = file_path(node)? {
            let snapshot = tokio::fs::read(self.root.join(format!("{key}.snapshot"))).await?;
            ensure!(
                digest.ends_with(&format!(":{}", STANDARD.encode(Sha256::digest(&snapshot)))),
                CoordinatorError::Invalid
            );
            let mut files: Files = serde_json::from_slice(&snapshot)?;
            Some(files.remove(path).ok_or(CoordinatorError::Invalid)?)
        } else {
            None
        };
        let artifacts = Artifacts::open(&self.root.join("artifacts"), scope)?;
        let mut inputs = Vec::new();
        let mut remaining = LIMIT;
        for (id, output) in attempt.inputs.iter().chain(&attempt.flow_inputs) {
            let artifact = artifacts.lookup(output.id).await?;
            let bytes = artifacts.read(&artifact, remaining).await?;
            remaining -= artifact.size;
            let label = graph
                .nodes
                .iter()
                .find(|source| source.id == *id)
                .map_or(id, |source| &source.label);
            inputs.push((id.clone(), label.clone(), STANDARD.encode(bytes)));
        }
        Ok(Lease {
            run,
            attempt,
            node: node.clone(),
            file,
            inputs,
        })
    }

    async fn finish(&self, lease: Lease, output: Result<Output, WorkerError>) -> Result<()> {
        let attempt = lease.attempt.id;
        let output = match output {
            Ok(output) => output,
            Err(reason) => {
                return self
                    .record(lease.run, RunEvent::Failed(attempt), Some(reason))
                    .await;
            }
        };
        let event = {
            let bytes = STANDARD.decode(output.data)?;
            ensure!(
                bytes.len() as u64 <= LIMIT
                    && <[u8; 32]>::from(Sha256::digest(&bytes)) == output.hash,
                CoordinatorError::Invalid
            );
            let (media, condition) = if lease.node.node_type == "condition_loop" {
                (
                    "application/x-wu-condition",
                    Some(serde_json::from_slice(&bytes)?),
                )
            } else {
                ("text/plain", None)
            };
            let artifacts =
                Artifacts::open(&self.root.join("artifacts"), self.policy.destination.scope)?;
            let artifact = artifacts.write(bytes.as_slice(), media, LIMIT).await?;
            let revision = self.store.graph(lease.run).await?.revision;
            RunEvent::Succeeded {
                attempt,
                condition,
                outputs: vec![OutputRef {
                    id: artifact.id,
                    port: "output".into(),
                    revision,
                }],
                error: false,
            }
        };
        self.record(lease.run, event, None).await
    }

    async fn record(&self, run: Uuid, event: RunEvent, reason: Option<WorkerError>) -> Result<()> {
        loop {
            let sequence = self.store.sequence(run).await?;
            match self
                .store
                .apply_with_failure(run, sequence, event.clone(), reason)
                .await
            {
                Err(error) if error.downcast_ref() == Some(&StoreError::Conflict) => continue,
                result => return result.map(|_| ()),
            }
        }
    }

    async fn session(&self, stream: TcpStream) -> Result<()> {
        let mut stream = self.acceptor.accept(stream).await?;
        let cert = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or(CoordinatorError::Denied)?
            .clone();
        ensure!(
            cert == self.editor || self.workers.values().any(|peer| peer == &cert),
            CoordinatorError::Denied
        );
        send(
            &mut stream,
            &serde_json::to_vec(&(PROTOCOL, self.policy.destination))?,
        )
        .await?;
        let response = match receive(&mut stream).await? {
            Message::Prepare {
                launch,
                hash,
                cancel,
            } if cert == self.editor => self.submit(*launch, hash, cancel, &mut stream).await,
            Message::Control(request) if cert == self.editor => self.control(request).await,
            Message::Poll(offer) if self.workers.get(&offer.worker) == Some(&cert) => {
                let lease = self.reserve(&offer).await?;
                send(&mut stream, &serde_json::to_vec(&lease)?).await?;
                if let Some(lease) = lease {
                    let output = receive(&mut stream).await?;
                    self.finish(lease, output).await?;
                    send(&mut stream, &serde_json::to_vec(&true)?).await?;
                }
                return Ok(());
            }
            _ => Err(CoordinatorError::Denied.into()),
        }
        .map_err(|error| {
            if error.downcast_ref() == Some(&StoreError::Conflict) {
                CoordinatorError::Conflict
            } else {
                error
                    .downcast::<CoordinatorError>()
                    .unwrap_or(CoordinatorError::Unavailable)
            }
        });
        send(&mut stream, &serde_json::to_vec(&response)?).await?;
        if let Ok(Reply::PreviewStream(artifact)) = response {
            let artifacts =
                Artifacts::open(&self.root.join("artifacts"), self.policy.destination.scope)?;
            let file = artifacts.file(&artifact.id.to_string(), rustix::fs::OFlags::RDONLY)?;
            ensure!(
                file.metadata().await?.len() == artifact.size,
                CoordinatorError::Invalid
            );
            let sent = tokio::io::copy(&mut file.take(artifact.size), &mut stream).await?;
            ensure!(sent == artifact.size, CoordinatorError::Invalid);
        }
        Ok(())
    }

    async fn resident_worker(
        &self,
        run: Uuid,
        node: &Node,
    ) -> Result<(Worker, Option<tempfile::TempDir>)> {
        let resident = self
            .policy
            .resident
            .as_ref()
            .ok_or(CoordinatorError::Denied)?;
        ensure!(
            resident.project.canonicalize()? == resident.project,
            CoordinatorError::Denied
        );
        let grant = resident.grant(self.policy.destination.scope, run, node)?;
        let (service, home) =
            crate::coordinator::registered_service(&grant, &self.provider).await?;
        let mut worker = Worker::trusted(grant, self.root.join("artifacts"), service)?;
        worker.check_authorization()?;
        worker.reserve_on_server(self.policy.concurrency);
        Ok((worker, home))
    }

    async fn dispatch_resident(
        &self,
        resident: &Resident,
        run: Uuid,
        attempt: Attempt,
        cancel: CancellationToken,
    ) -> Result<()> {
        let id = attempt.id;
        let node = resident
            .revision
            .nodes
            .iter()
            .find(|node| node.id == attempt.node)
            .ok_or(CoordinatorError::Invalid)?;
        let result = async {
            let (worker, _provider_home) = self.resident_worker(run, node).await?;
            worker
                .dispatch(
                    &self.store,
                    &workflow_core::Command::Dispatch(attempt),
                    Duration::from_secs(300),
                    cancel,
                )
                .await
        }
        .await;
        if let Err(error) = result {
            if matches!(
                error.downcast_ref(),
                Some(StoreError::Conflict | StoreError::Stale)
            ) {
                return Ok(());
            }
            // Only a preparation error can still own a pending attempt. Never settle an ambiguous write.
            if self
                .store
                .pending(run)
                .await?
                .iter()
                .any(|attempt| attempt.id == id)
            {
                let expiry =
                    i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?
                        + 30000;
                self.store
                    .claim(run, id, Effect::Idempotent, expiry)
                    .await?;
                let reason = error
                    .downcast::<WorkerError>()
                    .unwrap_or(WorkerError::Failed);
                self.record(run, RunEvent::Failed(id), Some(reason)).await?;
            }
        }
        Ok(())
    }

    async fn serve_resident(&self) -> Result<()> {
        use futures::{StreamExt, stream};
        let Some(resident) = &self.policy.resident else {
            return std::future::pending().await;
        };
        let expected = resident.digest()?;
        loop {
            for (run, _, digest) in self.store.queued_runs().await? {
                if digest != expected || self.store.graph(run).await? != resident.revision {
                    continue;
                }
                let cancel = CancellationToken::new();
                self.active.lock().await.insert(run, cancel.clone());
                stream::iter(self.store.pending(run).await?)
                    .for_each_concurrent(usize::from(self.policy.concurrency), |attempt| async {
                        let token = cancel.child_token();
                        if self
                            .dispatch_resident(resident, run, attempt, token)
                            .await
                            .is_err()
                        {
                            eprintln!("Workflow server dispatch failed");
                        }
                    })
                    .await;
                self.active.lock().await.remove(&run);
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn listen(self, listener: TcpListener) -> Result<()> {
        let server = Arc::new(self);
        // The store has one connection. Lease sweeps must not suspend the future holding it.
        tokio::try_join!(
            server.serve_resident(),
            server.clone().accept_sessions(listener)
        )?;
        Ok(())
    }

    async fn accept_sessions(self: Arc<Self>, listener: TcpListener) -> Result<()> {
        let connections = Arc::new(Semaphore::new(64));
        let mut sweep = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = sweep.tick() => {
                    self.store.expire_leases().await?;
                }
                connection = listener.accept() => {
                    let (stream, _) = connection?;
                    let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
                    let server = self.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let session = timeout(Duration::from_secs(35), server.session(stream)).await;
                        if !matches!(session, Ok(Ok(()))) {
                            eprintln!("Workflow server session failed");
                        }
                    });
                }
            }
        }
    }
}

pub async fn serve(root: &Path) -> Result<()> {
    let server = Server::open(root).await?;
    let listener = TcpListener::bind(&server.policy.address).await?;
    server.listen(listener).await
}

async fn execute(offer: &WorkerOffer, lease: Lease) -> Result<Output> {
    let job = placement(offer.scope, &lease.node)?;
    ensure!(
        select_worker(&job, std::slice::from_ref(offer))? == Some(offer.worker),
        CoordinatorError::Denied
    );
    use std::os::unix::fs::PermissionsExt;
    let temporary = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let root = temporary.path().join("project");
    tokio::fs::create_dir(&root).await?;
    if let Some(path) = file_path(&lease.node)? {
        let target = root.join(path);
        tokio::fs::create_dir_all(target.parent().context("Invalid file path")?).await?;
        tokio::fs::write(
            target,
            STANDARD.decode(lease.file.ok_or(CoordinatorError::Invalid)?)?,
        )
        .await?;
    }
    let cache = temporary.path().join("artifacts");
    let artifacts = Artifacts::open(&cache, offer.scope)?;
    let mut inputs = Vec::new();
    let mut remaining = LIMIT;
    for (id, label, encoded) in lease.inputs {
        let bytes = STANDARD.decode(encoded)?;
        let artifact = artifacts
            .write(bytes.as_slice(), "text/plain", remaining)
            .await?;
        remaining -= artifact.size;
        inputs.push((id, label, artifact));
    }
    let grant = Grant {
        trust: if lease.node.node_type == "bun" {
            Trust::RequiresIsolation
        } else {
            Trust::Trusted
        },
        id: Uuid::new_v4(),
        worker: offer.worker,
        scope: offer.scope,
        run: lease.run,
        root,
        node: lease.node,
        endpoint: None,
        credential: None,
        quota: LIMIT,
    };
    let worker = Worker::trusted(grant, cache, Service::None)?;
    let outputs = worker.execute_snapshot(lease.attempt, inputs).await?;
    let artifact = outputs.first().context("No step output")?;
    let bytes = artifacts.read(artifact, LIMIT).await?;
    Ok(Output {
        data: STANDARD.encode(bytes),
        hash: artifact.hash,
    })
}

async fn poll(peer: &Peer, offer: &WorkerOffer) -> Result<()> {
    ensure!(
        peer.endpoint.destination.scope == offer.scope,
        CoordinatorError::Denied
    );
    let mut stream = peer.connect().await?;
    send(
        &mut stream,
        &serde_json::to_vec(&Message::Poll(offer.clone()))?,
    )
    .await?;
    if let Some(lease) = receive::<Option<Lease>>(&mut stream).await? {
        let output = execute(offer, lease).await.map_err(|error| {
            error
                .downcast::<WorkerError>()
                .unwrap_or(WorkerError::Failed)
        });
        send(&mut stream, &serde_json::to_vec(&output)?).await?;
        ensure!(
            receive::<bool>(&mut stream).await?,
            CoordinatorError::Unavailable
        );
    }
    Ok(())
}

pub async fn worker(root: &Path) -> Result<()> {
    let peer = Peer::open(root)?;
    let offer: WorkerOffer = serde_json::from_slice(&fs::read(root.join("offer.json"))?)?;
    ensure!(
        offer.slots > 0 && offer.scope == peer.endpoint.destination.scope,
        CoordinatorError::Denied
    );
    loop {
        if !matches!(
            timeout(Duration::from_secs(35), poll(&peer, &offer)).await,
            Ok(Ok(()))
        ) {
            eprintln!("Workflow worker unavailable. Retrying");
            sleep(Duration::from_secs(2)).await;
        }
        sleep(Duration::from_millis(500)).await;
    }
}
#[cfg(any(test, feature = "test-support"))]
pub mod coordinator_ownership {
    use super::*;
    use workflow_core::WorkflowGraph;

    fn launch(
        root: &Path,
        scope: Scope,
        server: Uuid,
        worker: Uuid,
        laptop: Uuid,
    ) -> Result<Launch> {
        let mut graph = WorkflowGraph::template_agents_skill_loop();
        graph.nodes.truncate(2);
        graph.edges.truncate(1);
        graph.nodes.last_mut().context("second node")?.kind =
            workflow_core::NodeKind::ContextFile {
                path: "second.txt".into(),
            };
        let mut revision = graph.to_v2(scope.profile)?;
        revision.workspace = Some(scope.workspace);
        revision.cwd = Some(root.to_string_lossy().into_owned());
        revision.coordinator = CoordinatorRef::Server {
            profile: scope.profile,
            server,
        };
        revision.nodes.first_mut().context("first")?.worker = Some(worker);
        revision.nodes.last_mut().context("last")?.worker = Some(laptop);
        Ok(Launch {
            key: Uuid::new_v4(),
            owner: revision.coordinator.clone(),
            revision,
            package_digest: "a".repeat(64),
        })
    }

    #[tokio::test]
    async fn exact_preview_excludes_other_files_and_rejects_symlinks() -> Result<()> {
        let project = tempfile::tempdir()?;
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let request = launch(
            project.path(),
            scope,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )?;
        fs::write(project.path().join("AGENTS.md"), "first")?;
        fs::write(project.path().join("second.txt"), "second")?;
        fs::write(project.path().join("excluded"), "private")?;
        let preview = preflight(&request).await?;
        assert_eq!(
            preview.files().collect::<Vec<_>>(),
            vec![("AGENTS.md", 5), ("second.txt", 6)]
        );
        fs::write(project.path().join("second.txt"), vec![0; 1024 * 1024])?;
        assert_eq!(
            preflight(&request)
                .await
                .err()
                .and_then(|error| error.downcast().ok()),
            Some(WorkerError::Quota)
        );
        fs::remove_file(project.path().join("second.txt"))?;
        std::os::unix::fs::symlink("excluded", project.path().join("second.txt"))?;
        assert!(preflight(&request).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn approval_revision_remote_gate() -> Result<()> {
        use crate::store::Decision;
        let fixture = Fixture::start().await?;
        let mut launch = fixture.launch.clone();
        launch.revision.nodes.first_mut().context("first")?.policy =
            workflow_core::ExecutionPolicy::Approval;
        launch.revision.nodes.last_mut().context("last")?.policy =
            workflow_core::ExecutionPolicy::Approval;
        let preview = preflight(&launch).await?;
        let client = &fixture.client;
        let run = client.submit_approved(&launch, &preview).await?;
        fixture.poll(false).await?;
        assert!(client.activity(run).await?.is_empty());
        let wait = client.supervision(run).await?;
        let intent = wait.waiting.first().context("waiting gate")?.intent.clone();
        client
            .decide(run, wait.sequence, Decision::Approve(intent.clone()))
            .await?;
        assert!(
            client
                .decide(run, wait.sequence, Decision::Approve(intent))
                .await
                .is_err()
        );
        fixture.poll(false).await?;
        let scope = Destination::from_launch(&launch)?.scope;
        let output = client
            .events(run, 0)
            .await?
            .into_iter()
            .find_map(|event| {
                if let RunEvent::Succeeded { outputs, .. } = event {
                    outputs.first().map(|output| output.id)
                } else {
                    None
                }
            })
            .context("output")?;
        assert_eq!(client.preview(scope, run, output).await?.1, b"first");
        assert!(client.preview(scope, run, Uuid::new_v4()).await.is_err());
        assert!(
            client
                .preview(
                    Scope {
                        workspace: Uuid::new_v4(),
                        ..scope
                    },
                    run,
                    output
                )
                .await
                .is_err()
        );
        assert_eq!(client.activity(run).await?.len(), 1);
        let wait = client.supervision(run).await?;
        let attempt = wait.waiting.first().context("last gate")?.intent.attempt;
        client
            .decide(run, wait.sequence, Decision::Reject(attempt))
            .await?;
        fixture.poll(true).await?;
        assert_eq!(
            client.status(run).await?,
            Some(workflow_core::RunStatus::Rejected)
        );
        assert_eq!(client.activity(run).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn disconnected_client_and_lost_ack() -> Result<()> {
        let fixture = Fixture::start().await?;
        let preview = preflight(&fixture.launch).await?;
        assert!(fixture.client.submit(fixture.launch.clone()).await.is_err());
        assert_eq!(fixture.snapshot_bytes().await?, 0);
        fs::write(
            fixture._temporary.path().join("project/AGENTS.md"),
            "changed after approval",
        )?;
        let stream = fixture
            .client
            .send_approved(&fixture.launch, &preview)
            .await?;
        drop(stream);
        fixture.wait_for_runs(1).await?;
        let mut local = fixture.launch.clone();
        local.owner = CoordinatorRef::Local;
        local.revision.coordinator = CoordinatorRef::Local;
        assert_eq!(
            fixture
                .local
                .submit(local)
                .await
                .err()
                .and_then(|error| error.downcast().ok()),
            Some(CoordinatorError::Conflict)
        );
        assert_eq!(fixture.run_count(&fixture.local_store).await?, 0);
        fixture.poll(false).await?;
        let run = fixture
            .client
            .submit_approved(&fixture.launch, &preview)
            .await?;
        assert_eq!(fixture.run_count(&fixture.store).await?, 1);
        let events = fixture.client.events(run, 1).await?;
        let [
            RunEvent::Succeeded {
                outputs, attempt, ..
            },
        ] = events.as_slice()
        else {
            anyhow::bail!("Remote step did not complete")
        };
        assert_eq!(
            fixture.client.activity(run).await?,
            vec![(*attempt, "agents_md".into(), false)]
        );
        let artifacts = Artifacts::open(
            &fixture.root.join("artifacts"),
            Destination::from_launch(&fixture.launch)?.scope,
        )?;
        let file = artifacts
            .lookup(outputs.first().context("file output")?.id)
            .await?;
        assert_eq!(artifacts.read(&file, LIMIT).await?, b"first");
        assert_eq!(
            fixture
                .client
                .pending(run)
                .await?
                .first()
                .context("queued")?
                .node,
            "implement"
        );
        fixture.poll(false).await?;
        assert_eq!(fixture.client.status(run).await?, None);
        fixture.poll(true).await?;
        assert_eq!(
            fixture.client.status(run).await?,
            Some(workflow_core::RunStatus::Succeeded)
        );
        Ok(())
    }
    pub struct Fixture {
        _temporary: tempfile::TempDir,
        provider: ProviderSource,
        #[cfg(test)]
        root: PathBuf,
        pub launch: Launch,
        pub client: Coordinator,
        #[cfg(test)]
        local: Coordinator,
        #[cfg(test)]
        local_store: PathBuf,
        #[cfg(test)]
        store: PathBuf,
        workers: Vec<(Peer, WorkerOffer)>,
        server: tokio::task::JoinHandle<Result<()>>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    async fn openssl(root: &Path, args: &[&str]) -> Result<()> {
        let output = tokio::process::Command::new("openssl")
            .current_dir(root)
            .args(args)
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    async fn issue(root: &Path, name: &str) -> Result<PathBuf> {
        let dir = root.join(name);
        private_directory(&dir)?;
        openssl(
            &dir,
            &[
                "req",
                "-new",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-keyout",
                "key.pem",
                "-subj",
                "/CN=localhost",
                "-out",
                "request",
            ],
        )
        .await?;
        fs::copy(root.join("ca.pem"), dir.join("ca.pem"))?;
        fs::write(
            dir.join("extensions"),
            "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n",
        )?;
        openssl(
            &dir,
            &[
                "x509",
                "-req",
                "-in",
                "request",
                "-CA",
                "ca.pem",
                "-CAkey",
                "../ca.key",
                "-set_serial",
                &format!("0x{}", Uuid::new_v4().simple()),
                "-days",
                "1",
                "-extfile",
                "extensions",
                "-out",
                "identity.pem",
            ],
        )
        .await?;
        Ok(dir)
    }

    impl Fixture {
        pub async fn start() -> Result<Self> {
            let temporary = tempfile::tempdir()?;
            let root = temporary.path();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
            openssl(
                root,
                &[
                    "req",
                    "-x509",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:P-256",
                    "-nodes",
                    "-keyout",
                    "ca.key",
                    "-subj",
                    "/CN=Temporary",
                    "-days",
                    "1",
                    "-out",
                    "ca.pem",
                    "-addext",
                    "basicConstraints=critical,CA:TRUE",
                ],
            )
            .await?;
            let server_root = issue(root, "server").await?;
            let profile = Uuid::new_v4();
            let workspace = Uuid::new_v4();
            let scope = Scope { profile, workspace };
            let server = Uuid::new_v4();
            let destination = Destination { scope, server };
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?.to_string();
            let endpoint = Endpoint {
                destination,
                address: address.clone(),
                name: "localhost".into(),
            };
            let enroll = async |name: &str| -> Result<PathBuf> {
                let dir = issue(root, name).await?;
                fs::write(dir.join("endpoint.json"), serde_json::to_vec(&endpoint)?)?;
                fs::copy(server_root.join("identity.pem"), dir.join("server.pem"))?;
                Ok(dir)
            };
            let editor = enroll(&format!("{profile}-{workspace}-{server}")).await?;
            fs::copy(editor.join("identity.pem"), server_root.join("editor.pem"))?;
            let mut policy = Policy {
                address,
                destination,
                workers: Default::default(),
                concurrency: 1,
                resident: None,
            };
            let mut workers = Vec::new();
            let worker = Uuid::new_v4();
            let laptop = Uuid::new_v4();
            for id in [worker, laptop] {
                let dir = enroll(&id.to_string()).await?;
                fs::copy(
                    dir.join("identity.pem"),
                    server_root.join(format!("{id}.pem")),
                )?;
                let tools = vec!["context_file".to_owned()];
                policy.workers.insert(id, tools.clone());
                let offer = WorkerOffer {
                    scope,
                    worker: id,
                    tools,
                    cpu: 2,
                    ram_bytes: 128 * LIMIT,
                    storage_bytes: 16 * LIMIT,
                    gpu: Some("test".into()),
                    slots: 1,
                };
                workers.push((Peer::open(&dir)?, offer));
            }
            fs::write(
                server_root.join("server.json"),
                serde_json::to_vec(&policy)?,
            )?;
            let server_instance = Server::open(&server_root).await?;
            let handle = tokio::spawn(server_instance.listen(listener));
            let project = root.join("project");
            fs::create_dir(&project)?;
            fs::write(project.join("AGENTS.md"), "first")?;
            fs::write(project.join("second.txt"), "second")?;
            let launch = launch(&project, scope, server, worker, laptop)?;
            #[cfg(test)]
            let local_store = root.join("runs.sqlite");
            #[cfg(test)]
            Store::open(&local_store).await?;
            let client = Coordinator::remote(root, &launch)?;
            #[cfg(test)]
            let local = Coordinator::new(root, profile)?;
            Ok(Self {
                #[cfg(test)]
                root: server_root.clone(),
                _temporary: temporary,
                provider: ProviderSource::System,
                launch,
                client,
                #[cfg(test)]
                local,
                #[cfg(test)]
                local_store,
                #[cfg(test)]
                store: server_root.join("runs.sqlite"),
                workers,
                server: handle,
            })
        }
        #[cfg(test)]
        async fn snapshot_bytes(&self) -> Result<u64> {
            let mut total = 0;
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "snapshot")
                {
                    total += entry.metadata()?.len();
                }
            }
            Ok(total)
        }
        #[cfg(test)]
        async fn run_count(&self, path: &Path) -> Result<i64> {
            use sqlx::Connection;
            let mut database = sqlx::SqliteConnection::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new().filename(path),
            )
            .await?;
            Ok(sqlx::query_scalar("SELECT COUNT(*) FROM runs")
                .fetch_one(&mut database)
                .await?)
        }
        #[cfg(test)]
        async fn wait_for_runs(&self, count: i64) -> Result<()> {
            timeout(Duration::from_secs(4), async {
                while self.run_count(&self.store).await? != count {
                    sleep(Duration::from_millis(10)).await
                }
                Ok::<_, anyhow::Error>(())
            })
            .await?
        }
        pub async fn poll(&self, laptop: bool) -> Result<()> {
            let (peer, offer) = self
                .workers
                .get(usize::from(laptop))
                .context("missing worker")?;
            poll(peer, offer).await
        }
    }

    impl Fixture {
        #[cfg(feature = "test-support")]
        pub async fn enroll(
            &mut self,
            providers: &crate::journeys::Providers,
            launch: &Launch,
        ) -> Result<()> {
            let path = self._temporary.path().join("server/server.json");
            let mut policy: Policy = serde_json::from_slice(&fs::read(&path)?)?;
            ensure!(
                providers.scope == policy.destination.scope
                    && Destination::from_launch(launch)? == policy.destination
            );
            let mut revision = launch.revision.clone();
            revision.cwd = None;
            policy.concurrency = 3;
            policy.resident = Some(Resident {
                worker: revision
                    .nodes
                    .first()
                    .and_then(|node| node.worker)
                    .context("worker")?,
                project: providers.project().canonicalize()?,
                revision,
                package_digest: launch.package_digest.clone(),
                provider: Some(providers.provider),
            });
            self.provider = providers.source();
            fs::write(path, serde_json::to_vec(&policy)?)?;
            self.restart().await
        }

        pub async fn restart(&mut self) -> Result<()> {
            self.server.abort();
            ensure!(
                (&mut self.server)
                    .await
                    .is_err_and(|error| error.is_cancelled()),
                "Unexpected server exit"
            );
            let mut server = Server::open(&self._temporary.path().join("server")).await?;
            server.provider = self.provider.clone();
            let listener = TcpListener::bind(&server.policy.address).await?;
            self.server = tokio::spawn(server.listen(listener));
            self.client = Coordinator::remote(self._temporary.path(), &self.launch)?;
            Ok(())
        }

        #[cfg(feature = "test-support")]
        pub fn corrupt_artifact(&self, id: Uuid) -> Result<()> {
            use std::os::unix::fs::FileExt;
            let scope = Destination::from_launch(&self.launch)?.scope;
            let path = self
                ._temporary
                .path()
                .join("server/artifacts")
                .join(scope.profile.to_string())
                .join(scope.workspace.to_string())
                .join(id.to_string());
            let file = fs::File::options().read(true).write(true).open(path)?;
            let mut byte = [0];
            file.read_exact_at(&mut byte, 0)?;
            file.write_all_at(&[!byte[0]], 0)?;
            Ok(())
        }

        pub fn stale_client(&self) -> Result<Coordinator> {
            let mut client = self.client.clone();
            client.remote.as_mut().context("remote")?.certificate =
                CertificateDer::from_pem_file(self._temporary.path().join("server/editor.pem"))?;
            Ok(client)
        }

        pub async fn report_worker_failure(&self, reason: WorkerError) -> Result<()> {
            let (peer, offer) = self.workers.first().context("worker")?;
            let mut stream = peer.connect().await?;
            send(
                &mut stream,
                &serde_json::to_vec(&Message::Poll(offer.clone()))?,
            )
            .await?;
            receive::<Option<Lease>>(&mut stream)
                .await?
                .context("no attempt")?;
            send(
                &mut stream,
                &serde_json::to_vec(&Result::<Output, WorkerError>::Err(reason))?,
            )
            .await?;
            ensure!(receive::<bool>(&mut stream).await?, "No acknowledgment");
            Ok(())
        }
    }

    #[tokio::test]
    async fn broken_snapshot_does_not_starve_other_runs() -> Result<()> {
        let fixture = Fixture::start().await?;
        let launch = &fixture.launch;
        let client = &fixture.client;
        let bad = client
            .submit_approved(launch, &preflight(launch).await?)
            .await?;
        fs::remove_file(fixture.root.join(format!("{}.snapshot", launch.key)))?;
        let mut next = launch.clone();
        next.key = Uuid::new_v4();
        let good = client
            .submit_approved(&next, &preflight(&next).await?)
            .await?;
        fixture.poll(false).await?;
        assert_eq!(
            client.status(bad).await?,
            Some(workflow_core::RunStatus::Failed)
        );
        assert_eq!(
            client.failure(bad).await?,
            Some(("agents_md".into(), WorkerError::InputUnavailable))
        );
        assert!(matches!(
            client.events(good, 1).await?.as_slice(),
            [RunEvent::Succeeded { .. }]
        ));
        Ok(())
    }

    #[tokio::test]
    async fn stop_never_resubmits_after_failed_transfer() -> Result<()> {
        let fixture = Fixture::start().await?;
        let launch = &fixture.launch;
        let preview = preflight(launch).await?;
        let stream = fixture.client.prepare(launch, &preview, false).await?;
        drop(stream);
        assert!(
            fixture
                .client
                .cancel_launch(launch, &preview)
                .await?
                .is_none()
        );
        assert!(
            fixture
                .client
                .submit_approved(launch, &preview)
                .await
                .is_err()
        );
        assert_eq!(fixture.run_count(&fixture.store).await?, 0);
        assert_eq!(fixture.snapshot_bytes().await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn stale_enrollment_scope_capacity_and_denied_placement() -> Result<()> {
        let fixture = Fixture::start().await?;
        let mut request = fixture.launch.clone();
        request.key = Uuid::new_v4();
        request.revision.nodes.first_mut().context("first")?.worker = Some(Uuid::new_v4());
        let preview = preflight(&request).await?;
        assert_eq!(
            fixture
                .client
                .submit_approved(&request, &preview)
                .await
                .err()
                .and_then(|error| error.downcast().ok()),
            Some(CoordinatorError::Denied)
        );
        assert_eq!(fixture.snapshot_bytes().await?, 0);
        let (peer, offer) = fixture.workers.first().context("worker")?;
        let mut bun = request.revision.nodes.first().context("node")?.clone();
        bun.node_type = "bun".into();
        bun.worker = Some(offer.worker);
        let job = placement(offer.scope, &bun)?;
        let mut undersized = offer.clone();
        undersized.tools.push("bun".into());
        assert_eq!(select_worker(&job, &[undersized])?, None);
        let mut forged = offer.clone();
        forged.worker = Uuid::new_v4();
        assert!(poll(peer, &forged).await.is_err());
        let unregistered = issue(fixture._temporary.path(), "unregistered").await?;
        fs::copy(
            fixture.root.join("identity.pem"),
            unregistered.join("server.pem"),
        )?;
        fs::write(
            unregistered.join("endpoint.json"),
            serde_json::to_vec(peer.endpoint.as_ref())?,
        )?;
        assert!(Peer::open(&unregistered)?.connect().await.is_err());
        let mut stale = peer.clone();
        stale.certificate = CertificateDer::from_pem_file(fixture.root.join("editor.pem"))?;
        assert!(stale.connect().await.is_err());
        let mut wrong = peer.clone();
        Arc::make_mut(&mut wrong.endpoint).destination.scope.profile = Uuid::new_v4();
        assert!(wrong.connect().await.is_err());
        let launch = &fixture.launch;
        let preview = preflight(launch).await?;
        let run = fixture.client.submit_approved(launch, &preview).await?;
        for resource in ["slots", "cpu", "ram", "storage"] {
            let mut exhausted = offer.clone();
            match resource {
                "slots" => exhausted.slots = 0,
                "cpu" => exhausted.cpu = 0,
                "ram" => exhausted.ram_bytes = 0,
                _ => exhausted.storage_bytes = 0,
            }
            poll(peer, &exhausted).await?;
            assert_eq!(fixture.client.pending(run).await?.len(), 1);
        }
        let mut stream = peer.connect().await?;
        send(
            &mut stream,
            &serde_json::to_vec(&Message::Poll(offer.clone()))?,
        )
        .await?;
        let lease = receive::<Option<Lease>>(&mut stream)
            .await?
            .context("expected work")?;
        assert_eq!(
            fixture.client.activity(run).await?,
            vec![(lease.attempt.id, "agents_md".into(), true)]
        );
        let mut next = launch.clone();
        next.key = Uuid::new_v4();
        let run2 = fixture
            .client
            .submit_approved(&next, &preflight(&next).await?)
            .await?;
        fixture.poll(false).await?;
        assert_eq!(fixture.client.pending(run2).await?.len(), 1);
        assert_eq!(
            fixture.client.cancel_launch(launch, &preview).await?,
            Some(run)
        );
        let output = execute(offer, lease).await?;
        send(
            &mut stream,
            &serde_json::to_vec(&Result::<_, WorkerError>::Ok(output))?,
        )
        .await?;
        assert!(receive::<bool>(&mut stream).await.is_err());
        assert_eq!(
            fixture.client.events(run, 0).await?,
            vec![RunEvent::Start, RunEvent::Cancel]
        );
        Ok(())
    }
}
