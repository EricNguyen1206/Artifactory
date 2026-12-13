use super::{ArtifactRef, CancellationToken, Job, Node, Worker, WorkerError};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{os::unix::fs::PermissionsExt, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command as Process};
use uuid::Uuid;
use workflow_core::Catalog;

pub(super) const IMAGE: &str =
    "oven/bun@sha256:6111acec4c5a703f2069d6e681967c047920ff2883e7e5a5e64f4ac95ddeb27f";
// Bun v1 pins its implementation in the helper. Never resolve code from a mutable installation.
const MODULE: &[u8] = include_bytes!("../../../extensions/workflow-builder/normalize.ts");
const MAX_TEXT: u64 = 1024 * 1024;

pub fn runtime_catalog() -> Result<Catalog> {
    let mut catalog = Catalog::default();
    catalog.register("bun", 1, workflow_core::migrated_ports("bun"))?;
    Ok(catalog)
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
        .args([
            "run",
            "--name",
            &container.name,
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
            &format!(
                "type=bind,source={},target=/input,readonly",
                input.display()
            ),
            "--entrypoint=/usr/bin/timeout",
            IMAGE,
            "--signal=KILL",
            "30",
            "/usr/local/bin/bun",
            "/input/normalize.ts",
        ])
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
