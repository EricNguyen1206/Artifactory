use super::{
    ArtifactRef, Effect, Execution, Job, Process, Service, Stdio, Worker, WorkerError,
    adapters::Target,
    bun::{IMAGE, docker, docker_path},
    scoped_file,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;
use workflow_core::scheduler::{Approval, WriteIntent, authorize};

const COMPOSE: &str = include_str!("../tests/fixtures/compose.yaml");
const LIMIT: u64 = 1024 * 1024;
const PROBE: &str = r#"
for (let attempt = 0; attempt < 24; attempt++) {
    try {
        const response = await fetch(Bun.env.AWS_ENDPOINT_URL + "/", {
            redirect: "error",
            signal: AbortSignal.timeout(500),
            headers: {Authorization: "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=test"}
        });
        if (response.ok && (await response.text()).includes("<ListAllMyBucketsResult ")) process.exit(0);
    } catch {}
    await Bun.sleep(200);
}
process.exit(1);
"#;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Floci {
    pub borrowed: Option<String>,
    pub operations: Vec<String>,
}

impl Floci {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.operations == ["S3.ListBuckets"],
            WorkerError::UnsupportedOperation
        );
        ensure!(
            self.borrowed.as_deref().is_none_or(container_id),
            WorkerError::Denied
        );
        Ok(())
    }
}

fn container_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub account: String,
    pub region: String,
    pub environment: String,
    pub changes: String,
    pub command: String,
}

impl Release {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.account.len() == 12 && self.account.bytes().all(|byte| byte.is_ascii_digit()),
            WorkerError::Denied
        );
        for value in [&self.region, &self.environment] {
            ensure!(
                !value.is_empty()
                    && value.len() <= 64
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                WorkerError::Denied
            );
        }
        for value in [
            &self.changes,
            &self.command,
            &self.region,
            &self.environment,
        ] {
            let compact = value.to_ascii_lowercase().replace(['-', '_', ' '], "");
            ensure!(
                !value.trim().is_empty()
                    && value.len() <= 256
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b" ./_-,".contains(&byte))
                    && ![
                        "accesskey",
                        "secret",
                        "password",
                        "token",
                        "apikey",
                        "authorization",
                        "bearer",
                        "akia",
                        "asiaaccess",
                        "privatekey",
                        "skproj",
                        "ghp"
                    ]
                    .iter()
                    .any(|marker| compact.contains(marker))
                    && !crate::contains_s3_credentials(value),
                WorkerError::Denied
            );
        }
        Ok(())
    }

    fn preview(&self, commit: &str) -> String {
        format!(
            "AWS simulation · {} · {} · {}\nCommand {}\nChanges {}\nCommit {}",
            self.account, self.region, self.environment, self.command, self.changes, commit
        )
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Revision {
    commit: String,
    digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct TestReport {
    revision: Revision,
    release: Release,
}

#[derive(Serialize)]
pub struct DeploymentReceipt {
    pub simulated: bool,
    pub command: String,
    pub environment: BTreeMap<String, String>,
    pub account: String,
    pub commit: String,
    pub digest: [u8; 32],
}

struct Project {
    directory: tempfile::TempDir,
    name: String,
}

impl Project {
    fn compose(&self) -> Process {
        let mut command = if cfg!(target_os = "macos") {
            docker(Path::new(
                "/Applications/Docker.app/Contents/Resources/cli-plugins/docker-compose",
            ))
        } else {
            let mut command = docker(Path::new("/usr/bin/docker"));
            command.arg("compose");
            command
        };
        command
            .current_dir(self.directory.path())
            .args(["-f", "compose.yaml", "-p", &self.name]);
        command
    }

    async fn down(&self) -> Result<()> {
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            self.compose()
                .args(["down", "--volumes", "--timeout", "2"])
                .status(),
        )
        .await??;
        ensure!(result.success(), WorkerError::EmulatorDown);
        Ok(())
    }
}

pub struct DevEnvironment {
    project: Option<Project>,
    container: String,
}

impl DevEnvironment {
    pub fn container(&self) -> &str {
        &self.container
    }

    pub async fn close(mut self) -> Result<()> {
        if let Some(project) = &self.project {
            project.down().await?;
            self.project = None;
        }
        Ok(())
    }

    async fn start(config: &Floci) -> Result<Self> {
        config.validate()?;
        let environment = if let Some(id) = &config.borrowed {
            Self {
                project: None,
                container: id.clone(),
            }
        } else {
            let project = Project {
                directory: tempfile::tempdir()?,
                name: format!("wu-{}", Uuid::new_v4()),
            };
            tokio::fs::write(project.directory.path().join("compose.yaml"), COMPOSE).await?;
            // If dispatch is canceled during creation, retain ownership until Compose settles.
            tokio::spawn(async move {
                let mut environment = Self {
                    project: Some(project),
                    container: String::new(),
                };
                let project = environment
                    .project
                    .as_ref()
                    .ok_or(WorkerError::EmulatorDown)?;
                let status = tokio::time::timeout(
                    Duration::from_secs(30),
                    project
                        .compose()
                        .args(["up", "-d", "--pull", "never"])
                        .status(),
                )
                .await??;
                ensure!(status.success(), WorkerError::EmulatorDown);
                let output = project
                    .compose()
                    .args(["ps", "-q", "floci"])
                    .stdout(Stdio::piped())
                    .output()
                    .await?;
                ensure!(output.status.success(), WorkerError::EmulatorDown);
                environment.container = String::from_utf8(output.stdout)?.trim().to_owned();
                Ok::<_, anyhow::Error>(environment)
            })
            .await??
        };
        ensure!(
            container_id(&environment.container),
            WorkerError::EmulatorDown
        );
        let output = docker(docker_path()?)
            .args([
                "container",
                "inspect",
                "--format",
                "{{.State.Running}} {{.HostConfig.NetworkMode}} {{.Config.Image}}",
                &environment.container,
            ])
            .stdout(Stdio::piped())
            .output()
            .await?;
        // Test code shares only Floci's isolated loopback namespace, including on borrowed stacks.
        let image = COMPOSE
            .lines()
            .find_map(|line| line.trim().strip_prefix("image: "))
            .ok_or(WorkerError::EmulatorDown)?;
        ensure!(
            output.status.success()
                && String::from_utf8(output.stdout)?.trim() == format!("true none {image}"),
            WorkerError::EmulatorDown
        );
        run_script(Some(&environment), PROBE.as_bytes()).await?;
        Ok(environment)
    }
}

impl Drop for DevEnvironment {
    fn drop(&mut self) {
        if let Some(project) = self.project.take() {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                eprintln!("Floci cleanup requires a runtime for {}", project.name);
                return;
            };
            handle.spawn(async move {
                if project.down().await.is_err() {
                    eprintln!("Floci cleanup unconfirmed for {}", project.name);
                }
            });
        }
    }
}

struct Sandbox(String);
impl Drop for Sandbox {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let name = std::mem::take(&mut self.0);
            tokio::spawn(async move {
                if let Ok(binary) = docker_path()
                    && !matches!(tokio::time::timeout(Duration::from_secs(5),docker(binary).args(["rm","-f",&name]).status()).await,Ok(Ok(status)) if status.success())
                {
                    eprintln!("Development container cleanup unconfirmed for {name}");
                }
            });
        }
    }
}

async fn run_script(stack: Option<&DevEnvironment>, script: &[u8]) -> Result<()> {
    let network = stack
        .map(|stack| format!("container:{}", stack.container()))
        .unwrap_or_else(|| "none".to_owned());
    let mut sandbox = Sandbox(format!("wu-{}", Uuid::new_v4()));
    let mut process = docker(docker_path()?);
    process.args([
        "run",
        "--rm",
        "-i",
        "--name",
        &sandbox.0,
        "--pull=never",
        "--network",
        &network,
        "--log-driver=none",
        "--read-only",
        "--user=65534:65534",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--memory=256m",
        "--memory-swap=256m",
        "--cpus=1",
        "--pids-limit=64",
        "-w",
        "/tmp",
        "-e",
        "AWS_CONFIG_FILE=/dev/null",
        "-e",
        "AWS_SHARED_CREDENTIALS_FILE=/dev/null",
        "-e",
        "AWS_EC2_METADATA_DISABLED=true",
        "-e",
        "AWS_REGION=us-east-1",
        "-e",
        "AWS_ACCESS_KEY_ID=test",
        "-e",
        "AWS_SECRET_ACCESS_KEY=test",
        "-e",
        "AWS_ENDPOINT_URL=http://127.0.0.1:4566",
        "--entrypoint=/usr/bin/timeout",
        IMAGE,
        "--signal=KILL",
        "30",
        "/usr/local/bin/bun",
        "-",
    ]);
    let mut child = process.stdin(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take().ok_or(WorkerError::Failed)?;
    input.write_all(script).await?;
    drop(input);
    let status = child.wait().await?;
    sandbox.0.clear();
    ensure!(status.success(), WorkerError::Failed);
    Ok(())
}

impl Worker {
    fn target_for(&self, job: &Job) -> Result<&Target> {
        ensure!(
            job.grant == self.grant.id
                && job.run == self.grant.run
                && job.scope == self.grant.scope
                && job.attempt.node == self.grant.node.id
                && job.deadline > SystemTime::now(),
            WorkerError::Denied
        );
        self.authorize()?;
        let Service::External(registration) = &self.service else {
            return Err(WorkerError::Denied.into());
        };
        Ok(&registration.target)
    }

    pub async fn prepare_dev(&self, job: &Job) -> Result<DevEnvironment> {
        let Target::Floci(config) = self.target_for(job)? else {
            return Err(WorkerError::Denied.into());
        };
        DevEnvironment::start(config)
            .await
            .map_err(|_| WorkerError::EmulatorDown.into())
    }

    async fn feature(&self) -> Result<(Revision, Vec<u8>)> {
        let root = &self.grant.root;
        let mut bytes = Vec::new();
        scoped_file(root, Path::new("wu.feature.ts"))?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            !bytes.is_empty() && bytes.len() as u64 <= LIMIT,
            WorkerError::Quota
        );
        let output = Process::new("/usr/bin/git")
            .env_clear()
            .current_dir(root)
            .args(["rev-parse", "--verify", "HEAD"])
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        let commit = String::from_utf8(output.stdout)?.trim().to_owned();
        ensure!(
            output.status.success()
                && matches!(commit.len(), 40 | 64)
                && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
            WorkerError::InputUnavailable
        );
        let revision = Revision {
            commit,
            digest: Sha256::digest(&bytes).into(),
        };
        Ok((revision, bytes))
    }

    pub async fn deploy(&self, job: Job, approval: Approval) -> Result<DeploymentReceipt> {
        let Target::DeploymentStub { release, identity } = self.target_for(&job)? else {
            return Err(WorkerError::Denied.into());
        };
        let [(source, kind, artifact)] = job.inputs.as_slice() else {
            return Err(WorkerError::Denied.into());
        };
        let output = job
            .attempt
            .flow_inputs
            .get(source)
            .ok_or(WorkerError::Denied)?;
        ensure!(
            kind == "dev-tests"
                && job.attempt.inputs.is_empty()
                && job.attempt.flow_inputs.len() == 1
                && output.id == artifact.id,
            WorkerError::Denied
        );
        let report: TestReport =
            serde_json::from_slice(&self.artifacts.read(artifact, LIMIT).await?)?;
        let (revision, _) = self.feature().await?;
        ensure!(report.revision == revision, WorkerError::Retest);
        ensure!(report.release == *release, WorkerError::Denied);
        let endpoint = self.grant.endpoint.ok_or(WorkerError::Denied)?;
        authorize(
            &approval,
            &WriteIntent {
                profile: job.scope.profile,
                revision: output.revision,
                attempt: job.attempt.id,
                target: format!(
                    "{}\nAdapter {endpoint} · report {}",
                    release.preview(&revision.commit),
                    artifact.id
                ),
                digest: revision.digest,
            },
        )
        .map_err(|_| WorkerError::Denied)?;
        ensure!(identity == &release.account, WorkerError::WrongAccount);
        Ok(DeploymentReceipt {
            simulated: true,
            command: release.command.clone(),
            environment: BTreeMap::from([("AWS_REGION".to_owned(), release.region.clone())]),
            account: identity.clone(),
            commit: revision.commit,
            digest: revision.digest,
        })
    }

    pub(super) async fn run_fullstack(
        &self,
        execution: &mut Execution<'_>,
    ) -> Result<Vec<ArtifactRef>> {
        let kind = self.grant.node.node_type.as_str();
        let job = execution.job;
        let limit = LIMIT.min(self.grant.quota);
        let bytes = if kind == "aws-deploy" {
            let store = execution.store.ok_or(WorkerError::Denied)?;
            let approval = store.approval(job.run, job.attempt.id).await?;
            let receipt = self.deploy(job.clone(), approval).await?;
            execution.claim(Effect::Write).await?;
            serde_json::to_vec(&receipt)?
        } else {
            execution.claim(Effect::Idempotent).await?;
            match kind {
                "frontend" | "backend" => {
                    let (revision, mut source) = self.feature().await?;
                    source.extend_from_slice(format!("\n;await {kind}();").as_bytes());
                    run_script(None, &source).await?;
                    serde_json::to_vec(&revision)?
                }
                "floci-docker" => {
                    let Target::Floci(config) = self.target_for(job)? else {
                        return Err(WorkerError::Denied.into());
                    };
                    self.prepare_dev(job).await?.close().await?;
                    serde_json::to_vec(config)?
                }
                "dev-tests" => {
                    let Target::Integration(release) = self.target_for(job)? else {
                        return Err(WorkerError::Denied.into());
                    };
                    let store = execution.store.ok_or(WorkerError::Denied)?;
                    let (revision, mut source) = self.feature().await?;
                    let mut inputs = BTreeMap::new();
                    for (_, kind, artifact) in &job.inputs {
                        inputs.insert(kind.as_str(), self.artifacts.read(artifact, limit).await?);
                    }
                    ensure!(
                        job.attempt.inputs.is_empty() && job.inputs.len() == 3 && inputs.len() == 3,
                        WorkerError::Denied
                    );
                    for role in ["frontend", "backend"] {
                        let checked: Revision =
                            serde_json::from_slice(inputs.get(role).ok_or(WorkerError::Denied)?)?;
                        ensure!(revision == checked, WorkerError::Retest);
                    }
                    let config: Floci = serde_json::from_slice(
                        inputs.get("floci-docker").ok_or(WorkerError::Denied)?,
                    )?;
                    let stack = DevEnvironment::start(&config)
                        .await
                        .map_err(|_| WorkerError::EmulatorDown)?;
                    source.extend_from_slice(b"\n;await integration();");
                    let outcome = run_script(Some(&stack), &source).await;
                    stack.close().await?;
                    outcome?;
                    let bytes = serde_json::to_vec(&TestReport {
                        revision: revision.clone(),
                        release: release.clone(),
                    })?;
                    let report = self
                        .artifacts
                        .write(bytes.as_slice(), "text/plain", limit)
                        .await?;
                    store
                        .record_tests(
                            report.id,
                            &release.preview(&revision.commit),
                            revision.digest,
                        )
                        .await?;
                    return Ok(vec![report]);
                }
                _ => return Err(WorkerError::Denied.into()),
            }
        };
        Ok(vec![
            self.artifacts
                .write(bytes.as_slice(), "text/plain", limit)
                .await?,
        ])
    }
}
