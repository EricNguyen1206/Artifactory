mod floci;
mod media;

use crate::{
    Coordinator, Launch, artifacts::Scope, providers::ProviderRef,
    remote::coordinator_ownership::Fixture,
};
use agent_harness::HarnessId;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;
use workflow_core::{GraphV2, migrated_ports};

pub struct Providers {
    pub provider: ProviderRef,
    pub client: Coordinator,
    pub scope: Scope,
    server: tokio::task::JoinHandle<Result<()>>,
    traffic: Option<Arc<Mutex<media::Traffic>>>,
    records: Vec<Value>,
    root: PathBuf,
    executable: PathBuf,
}

impl Drop for Providers {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Providers {
    pub async fn start(root: &Path, domain: &str, scope: Scope) -> Result<Self> {
        let project = root.join("project");
        fs::create_dir(&project)?;
        let executable = root.join("script");
        fs::write(
            &executable,
            r#"#!/bin/sh
echo '{"type":"result","subtype":"success","result":"A lighthouse near the sea","session_id":"fake"}'
"#,
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let provider = ProviderRef {
            profile: scope.profile,
            endpoint: Uuid::new_v4(),
            credential: Uuid::new_v4(),
            harness: HarnessId::ClaudeCode,
        };
        let mut records = Vec::new();
        let mut register = |kind: &str, target: Value| {
            let reference =
                json!({"type":kind,"scope":scope,"endpoint":Uuid::new_v4(),"credential":null});
            records.push(json!({"reference":reference,"target":target}));
        };
        let traffic = match domain {
            "youtube" => {
                fs::write(project.join("brief"), "The sea")?;
                let picture =
                    media::generate(&project, "testsrc=size=320x180:rate=1", "fixture.png").await?;
                media::generate(&project, "sine=frequency=220", "voiceover.wav").await?;
                media::generate(&project, "sine=frequency=550", "music.wav").await?;
                let (url, traffic) = media::server(picture).await?;
                register("comfyui", media::comfy(&url));
                register(
                    "render",
                    json!({"Render":{"executable":media::tool("ffmpeg")?}}),
                );
                register(
                    "publish",
                    json!({"YouTubeStub":{"url":format!("{url}/youtube")}}),
                );
                Some(traffic)
            }
            "fullstack" => {
                let release = json!({"account":"123456789012","region":"us-east-1","environment":"staging","command":"./ship --dry-run","changes":"replace web"});
                register(
                    "floci-docker",
                    json!({"Floci":{"borrowed":null,"operations":["S3.ListBuckets"]}}),
                );
                register("dev-tests", json!({"Integration":release}));
                register(
                    "aws-deploy",
                    json!({"DeploymentStub":{"release":release,"identity":"123456789012"}}),
                );
                None
            }
            _ => anyhow::bail!("Unknown template"),
        };
        if domain == "fullstack" {
            fs::write(project.join("wu.feature.ts"), floci::FEATURE)?;
            floci::commit(&project, "wu.feature.ts").await?;
        } else {
            floci::commit(&project, "brief").await?;
        }
        let path = root.join("daemon");
        let client = Coordinator::new(&path, scope.profile)?;
        let server = Self::spawn(path, provider, executable.clone(), records.clone());
        Ok(Self {
            provider,
            client,
            scope,
            server,
            traffic,
            records,
            root: root.to_owned(),
            executable,
        })
    }

    fn spawn(
        path: PathBuf,
        provider: ProviderRef,
        executable: PathBuf,
        records: Vec<Value>,
    ) -> tokio::task::JoinHandle<Result<()>> {
        tokio::spawn(async move {
            crate::coordinator::serve_with_fixtures(&path, provider, executable, records).await
        })
    }

    pub(crate) fn source(&self) -> crate::providers::ProviderSource {
        crate::providers::ProviderSource::Disposable(
            self.provider,
            self.executable.clone(),
            Arc::new(self.records.clone()),
        )
    }

    pub fn wrap_renderer(&mut self, script: &str) -> Result<PathBuf> {
        let renderer = self.root.join("renderer");
        fs::write(&renderer, format!("#!/bin/sh\nset -e\n{script}\n"))?;
        fs::set_permissions(&renderer, fs::Permissions::from_mode(0o700))?;
        std::os::unix::fs::symlink(media::tool("ffmpeg")?, self.root.join("ffmpeg"))?;
        let record = self
            .records
            .iter_mut()
            .find(|record| record["reference"]["type"] == "render")
            .context("render")?;
        record["target"]["Render"]["executable"] = json!(renderer);
        Ok(renderer)
    }

    pub fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    pub async fn restart(&mut self) -> Result<()> {
        self.server.abort();
        ensure!(
            (&mut self.server)
                .await
                .is_err_and(|error| error.is_cancelled()),
            "Unexpected daemon exit"
        );
        let path = self.root.join("daemon");
        self.client = Coordinator::new(&path, self.scope.profile)?;
        self.server = Self::spawn(
            path,
            self.provider,
            self.executable.clone(),
            self.records.clone(),
        );
        Ok(())
    }

    pub fn configure(&self, graph: &mut GraphV2) -> Result<()> {
        ensure!(
            graph.profile == self.scope.profile && graph.workspace == Some(self.scope.workspace)
        );
        for node in &mut graph.nodes {
            let kind = node.node_type.as_str();
            node.configuration = match kind {
                "document" => json!({"type":kind,"path":"brief"}),
                "music" | "voiceover" => json!({"type":kind,"path":format!("{kind}.wav")}),
                "frontend" | "backend" => json!({"type":kind}),
                "script" | "harness_step" => continue,
                _ => self
                    .records
                    .iter()
                    .find(|record| record["reference"]["type"] == kind)
                    .context("unregistered adapter")?["reference"]
                    .clone(),
            };
        }
        Ok(())
    }

    pub fn media_calls(&self) -> Result<(Vec<Value>, Vec<Vec<u8>>)> {
        let traffic = self
            .traffic
            .as_ref()
            .context("no media server")?
            .lock()
            .map_err(|_| anyhow::anyhow!("traffic poisoned"))?;
        Ok((traffic.submits.clone(), traffic.uploads.clone()))
    }
}

/// Exercise the same dependencies and gates on the file-only transport. These
/// outputs cannot attest to domain work or authorize a privileged adapter.
pub fn server_files(server: &Fixture, mut launch: Launch) -> Result<Launch> {
    let enrolled = &server.launch.revision;
    launch.owner = enrolled.coordinator.clone();
    let graph = &mut launch.revision;
    graph.coordinator = launch.owner.clone();
    ensure!(
        graph.profile == enrolled.profile && graph.workspace == enrolled.workspace,
        "fixture scope mismatch"
    );
    graph.cwd = enrolled.cwd.clone();
    let root = Path::new(graph.cwd.as_deref().context("fixture root")?);
    for node in &mut graph.nodes {
        let path = format!("{}.txt", Uuid::parse_str(&node.id)?);
        fs::write(root.join(&path), format!("fixture for {}", node.label))?;
        node.node_type = "context_file".into();
        node.configuration = json!({"type":"context_file","path":path});
        node.ports = migrated_ports("context_file");
        node.worker = enrolled.nodes.first().context("worker")?.worker;
    }
    Ok(launch)
}
