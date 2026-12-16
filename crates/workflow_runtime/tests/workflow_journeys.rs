#![cfg(unix)]

use agent_harness::CancellationToken;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, time::Duration};
use uuid::Uuid;
use workflow_core::{
    Attempt, CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2, Node,
    RunEvent, RunStatus,
};
use workflow_runtime::{
    Coordinator, Launch,
    artifacts::Scope,
    journeys::{Providers, server_files},
    remote::{coordinator_ownership::Fixture, preflight},
    store::{Decision, Gate, Repair},
    worker::{Grant, Trust, media::MEDIA_LIMIT},
};

const PACKAGE: &str = include_str!("../../../extensions/workflow-builder/workflow.json");

fn template(domain: &str, scope: Scope) -> Result<Launch> {
    let package: Value = serde_json::from_str(PACKAGE)?;
    let template = package["templates"]
        .as_array()
        .context("templates")?
        .iter()
        .find(|entry| entry["id"] == domain)
        .context("template")?;
    let id = |kind: &str| Uuid::new_v5(&scope.workspace, kind.as_bytes()).to_string();
    let mut nodes = Vec::new();
    for kind in serde_json::from_value::<Vec<String>>(template["nodes"].clone())? {
        let preset = package["palette"]
            .as_array()
            .context("palette")?
            .iter()
            .find(|entry| entry["id"] == kind)
            .context("preset")?;
        let script = kind == "script";
        let configuration = if script {
            json!({"type":"harness_step","harness":"claude-code","prompt":"Write a video script"})
        } else {
            Value::Null
        };
        nodes.push(Node {
            id: id(&kind),
            node_type: if script {
                "harness_step".into()
            } else {
                kind.clone()
            },
            label: kind.clone(),
            version: 1,
            type_version: 1.0,
            parameters: json!({}),
            on_error: Default::default(),
            retry_on_fail: false,
            always_output_data: false,
            credential: None,
            x: 0.,
            y: 0.,
            configuration,
            ports: serde_json::from_value(preset["ports"].clone())?,
            worker: None,
            bindings: Default::default(),
            policy: if matches!(kind.as_str(), "publish" | "script" | "aws-deploy") {
                ExecutionPolicy::Approval
            } else {
                ExecutionPolicy::Automatic
            },
            source: None,
        });
    }
    let connections: &[(&str, &str)] = match domain {
        "youtube" => &[
            ("document", "script"),
            ("script", "comfyui"),
            ("script", "voiceover"),
            ("script", "music"),
            ("comfyui", "render"),
            ("voiceover", "render"),
            ("music", "render"),
            ("render", "publish"),
        ],
        "fullstack" => &[
            ("frontend", "dev-tests"),
            ("backend", "dev-tests"),
            ("floci-docker", "dev-tests"),
            ("dev-tests", "aws-deploy"),
        ],
        _ => anyhow::bail!("Unexpected domain"),
    };
    let edges = connections
        .iter()
        .map(|(source, target)| Edge {
            id: Uuid::new_v4().to_string(),
            from: Endpoint {
                node: id(source),
                port: "out".into(),
            },
            to: Endpoint {
                node: id(target),
                port: "in".into(),
            },
            kind: EdgeKind::Flow,
            branch: EdgeBranch::Always,
        })
        .collect();
    Ok(Launch {
        key: Uuid::new_v4(),
        package_digest: format!("{:x}", Sha256::digest(PACKAGE)),
        owner: CoordinatorRef::Local,
        revision: GraphV2 {
            version: 2,
            id: Uuid::new_v4(),
            name: domain.into(),
            description: String::new(),
            cwd: None,
            profile: scope.profile,
            workspace: Some(scope.workspace),
            coordinator: CoordinatorRef::Local,
            revision: 1,
            nodes,
            edges,
            source: None,
        },
    })
}

async fn gate(client: &Coordinator, run: Uuid) -> Result<Gate> {
    let state = client.supervision(run).await?;
    ensure!(
        state.waiting.len() == 1 && client.pending(run).await?.is_empty(),
        "expected one pending approval, got {state:?}"
    );
    state.waiting.into_iter().next().context("gate")
}

async fn decide(client: &Coordinator, run: Uuid, decision: Decision) -> Result<()> {
    client
        .decide(run, client.supervision(run).await?.sequence, decision)
        .await
}

struct Journey {
    providers: Providers,
    launch: Launch,
    root: tempfile::TempDir,
}
impl Journey {
    async fn start(domain: &str) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let mut launch = template(domain, scope)?;
        let providers = Providers::start(root.path(), domain, scope).await?;
        providers.configure(&mut launch.revision)?;
        Ok(Self {
            providers,
            launch,
            root,
        })
    }

    fn client(&self) -> &Coordinator {
        &self.providers.client
    }

    fn id(&self, kind: &str) -> String {
        Uuid::new_v5(&self.providers.scope.workspace, kind.as_bytes()).to_string()
    }

    async fn dispatch(&self, run: Uuid, attempt: Attempt) -> Result<()> {
        let node = self
            .launch
            .revision
            .nodes
            .iter()
            .find(|node| node.id == attempt.node)
            .context("node")?
            .clone();
        let script = node.node_type == "harness_step";
        let grant = Grant {
            id: Uuid::new_v4(),
            worker: self.client().local_worker_id(),
            scope: self.providers.scope,
            run,
            root: self.providers.project(),
            endpoint: if script {
                Some(self.providers.provider.endpoint)
            } else {
                serde_json::from_value(node.configuration["endpoint"].clone())?
            },
            credential: script.then_some(self.providers.provider.credential),
            quota: if workflow_runtime::worker::media::supports(&node.node_type) {
                MEDIA_LIMIT
            } else {
                1024 * 1024
            },
            trust: Trust::Trusted,
            node,
        };
        self.client()
            .dispatch_trusted(
                &grant,
                attempt.id,
                Duration::from_secs(45),
                CancellationToken::new(),
                None,
            )
            .await
            .with_context(|| format!("dispatch {}", grant.node.label))
    }

    async fn single(&self, run: Uuid, kind: &str) -> Result<Attempt> {
        let pending = self.client().pending(run).await?;
        ensure!(
            pending.len() == 1,
            "expected one pending {kind}, got {pending:?}"
        );
        let attempt = pending.into_iter().next().context("attempt")?;
        assert_eq!(attempt.node, self.id(kind));
        Ok(attempt)
    }

    async fn fan_out(&self) -> Result<Uuid> {
        let client = self.client();
        let run = client.submit(self.launch.clone()).await?;
        if self.launch.revision.name == "youtube" {
            self.dispatch(run, self.single(run, "document").await?)
                .await?;
            let brief = gate(client, run).await?;
            assert_eq!(brief.node, self.id("script"));
            decide(client, run, Decision::Approve(brief.intent)).await?;
            self.dispatch(run, self.single(run, "script").await?)
                .await?;
        }
        assert_eq!(client.pending(run).await?.len(), 3);
        Ok(run)
    }

    async fn join(&mut self, run: Uuid, kind: &str) -> Result<Attempt> {
        self.providers.client = Coordinator::new(
            &self.root.path().join("daemon"),
            self.providers.scope.profile,
        )?;
        assert_eq!(self.client().submit(self.launch.clone()).await?, run);
        let parallel = self.client().pending(run).await?;
        futures::future::try_join_all(
            parallel
                .into_iter()
                .map(|attempt| self.dispatch(run, attempt)),
        )
        .await?;
        let join = self.single(run, kind).await?;
        assert_eq!(join.flow_inputs.len(), 3);
        Ok(join)
    }

    async fn reject_after_restart(&mut self, run: Uuid, kind: &str) -> Result<Gate> {
        let approval = gate(self.client(), run).await?;
        assert_eq!(approval.node, self.id(kind));
        let events = self.client().events(run, 0).await?;
        self.providers.restart().await?;
        let client = self.client();
        assert_eq!(gate(client, run).await?, approval);
        assert_eq!(client.events(run, 0).await?, events);
        decide(client, run, Decision::Reject(approval.intent.attempt)).await?;
        assert_eq!(client.status(run).await?, Some(RunStatus::Rejected));
        assert!(client.pending(run).await?.is_empty());
        let external_writes = client
            .activity(run)
            .await?
            .iter()
            .filter(|(_, node, _)| node == &approval.node)
            .count();
        assert_eq!(external_writes, 0);
        Ok(approval)
    }

    async fn repair(&mut self, parent: Uuid, kind: &str) -> Result<Uuid> {
        self.launch.key = Uuid::new_v4();
        self.launch.revision.revision += 1;
        self.client()
            .submit_repair(
                self.launch.clone(),
                Repair {
                    parent,
                    node: Uuid::parse_str(&self.id(kind))?,
                },
            )
            .await
    }
}

#[tokio::test]
async fn workflow_journeys_youtube_repair_reuses_audio() -> Result<()> {
    let mut journey = Journey::start("youtube").await?;
    let parent = journey.fan_out().await?;
    let render = journey.join(parent, "render").await?;
    journey.dispatch(parent, render.clone()).await?;
    let original = journey.reject_after_restart(parent, "publish").await?;
    assert!(journey.providers.media_calls()?.1.is_empty());
    for kind in ["voiceover", "music"] {
        fs::remove_file(journey.providers.project().join(format!("{kind}.wav")))?;
    }
    let repaired = journey.repair(parent, "comfyui").await?;
    journey
        .dispatch(repaired, journey.single(repaired, "comfyui").await?)
        .await?;
    let retry = journey.single(repaired, "render").await?;
    for kind in ["voiceover", "music", "comfyui"] {
        let id = journey.id(kind);
        let before = render.flow_inputs.get(&id).context("original input")?;
        let after = retry.flow_inputs.get(&id).context("repaired input")?;
        assert_eq!(before.id == after.id, kind != "comfyui");
    }
    journey.dispatch(repaired, retry).await?;
    let client = journey.client();
    let approval = gate(client, repaired).await?;
    let video = approval.preview.context("video preview")?;
    assert_ne!(Some(video), original.preview);
    let artifacts = client.artifacts(journey.providers.scope)?;
    let artifact = artifacts.lookup(video).await?;
    let bytes = artifacts.read(&artifact, MEDIA_LIMIT).await?;
    assert_eq!(artifact.media_type, "video/mp4");
    assert_eq!(
        approval.intent.digest,
        <[u8; 32]>::from(Sha256::digest(&bytes))
    );
    assert_eq!(client.activity(repaired).await?.len(), 2);
    assert!(
        decide(client, repaired, Decision::Approve(original.intent))
            .await
            .is_err()
    );
    decide(client, repaired, Decision::Approve(approval.intent)).await?;
    journey
        .dispatch(repaired, journey.single(repaired, "publish").await?)
        .await?;
    assert_eq!(client.status(repaired).await?, Some(RunStatus::Succeeded));
    let (submits, uploads) = journey.providers.media_calls()?;
    assert_eq!(submits.len(), 2);
    for submission in submits {
        ensure!(
            submission["prompt"]["1"]["inputs"]["text"]
                .as_str()
                .context("ComfyUI prompt")?
                .contains("A lighthouse near the sea"),
            "Missing script output"
        );
    }
    assert_eq!(uploads, vec![bytes]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker with pinned Floci and Bun images"]
async fn workflow_journeys_fullstack_rejection_skips_deploy() -> Result<()> {
    let mut journey = Journey::start("fullstack").await?;
    let run = journey.fan_out().await?;
    let tests = journey.join(run, "dev-tests").await?;
    journey.dispatch(run, tests).await?;
    let review = journey.reject_after_restart(run, "aws-deploy").await?;
    let bundle = fs::read(journey.providers.project().join("wu.feature.ts"))?;
    assert_eq!(
        review.intent.digest,
        <[u8; 32]>::from(Sha256::digest(bundle))
    );
    let repair = journey.repair(run, "backend").await?;
    for kind in ["backend", "dev-tests"] {
        journey
            .dispatch(repair, journey.single(repair, kind).await?)
            .await?;
    }
    let fresh = journey.reject_after_restart(repair, "aws-deploy").await?;
    assert_ne!(fresh.intent.attempt, review.intent.attempt);
    assert_eq!(fresh.intent.digest, review.intent.digest);
    Ok(())
}

#[tokio::test]
async fn workflow_journeys_cancel_children() -> Result<()> {
    let journey = Journey::start("fullstack").await?;
    let run = journey.fan_out().await?;
    let client = journey.client();
    let children = client.pending(run).await?;
    client.cancel(run).await?;
    assert_eq!(client.status(run).await?, Some(RunStatus::Canceled));
    assert!(client.pending(run).await?.is_empty());
    for child in children {
        assert!(matches!(
            journey
                .dispatch(run, child)
                .await
                .expect_err("late child")
                .downcast_ref(),
            Some(workflow_runtime::worker::WorkerError::Stale)
        ));
    }
    assert!(client.activity(run).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn workflow_journeys_server_restart_replays_once_pending_approval_survives() -> Result<()> {
    for domain in ["youtube", "fullstack"] {
        let mut server = Fixture::start().await?;
        let graph = &server.launch.revision;
        let scope = Scope {
            profile: graph.profile,
            workspace: graph.workspace.context("workspace")?,
        };
        let launch = server_files(&server, template(domain, scope)?)?;
        let preview = preflight(&launch).await?;
        let run = server.client.submit_approved(&launch, &preview).await?;
        if domain == "youtube" {
            server.poll(false).await?;
            let gate = gate(&server.client, run).await?;
            decide(&server.client, run, Decision::Approve(gate.intent)).await?;
            server.poll(false).await?;
        }
        let cursor = server.client.events(run, 0).await?.len();
        assert_eq!(server.client.pending(run).await?.len(), 3);
        for _ in 0..4 {
            server.poll(false).await?;
        }
        let pending = gate(&server.client, run).await?;
        assert_eq!(
            pending.node,
            launch.revision.nodes.last().context("final gate")?.id
        );
        let events = server.client.events(run, 0).await?;
        server.restart().await?;
        let client = &server.client;
        assert_eq!(client.submit_approved(&launch, &preview).await?, run);
        assert_eq!(gate(client, run).await?, pending);
        let tail = client.events(run, u64::try_from(cursor)?).await?;
        assert_eq!(tail.len(), 4);
        assert_eq!(events.get(cursor..), Some(tail.as_slice()));
        let activity = client.activity(run).await?;
        let mut completed = std::collections::HashSet::new();
        for event in tail {
            let RunEvent::Succeeded {
                attempt, outputs, ..
            } = event
            else {
                anyhow::bail!("Expected worker output")
            };

            let (_, node, _) = activity
                .iter()
                .find(|(id, _, _)| *id == attempt)
                .context("activity")?;
            assert!(completed.insert(node), "repeated node after replay");
            let step = launch
                .revision
                .nodes
                .iter()
                .find(|step| step.id == *node)
                .context("step")?;
            let (_, bytes) = client
                .preview(scope, run, outputs.first().context("file")?.id)
                .await?;
            assert_eq!(bytes, format!("fixture for {}", step.label).as_bytes());
        }
        decide(client, run, Decision::Reject(pending.intent.attempt)).await?;
        server.poll(false).await?;
        assert_eq!(client.status(run).await?, Some(RunStatus::Rejected));
        assert_eq!(
            client.activity(run).await?.len(),
            launch.revision.nodes.len() - 1
        );
    }
    Ok(())
}

#[tokio::test]
async fn workflow_journeys_resident_requires_enrollment_and_pins_endpoints() -> Result<()> {
    resident_youtube(false).await
}

#[tokio::test]
async fn workflow_journeys_resident_cancels_leased_renderer() -> Result<()> {
    resident_youtube(true).await
}

async fn resident_youtube(cancel: bool) -> Result<()> {
    let mut server = Fixture::start().await?;
    let graph = &server.launch.revision;
    let scope = Scope {
        profile: graph.profile,
        workspace: graph.workspace.context("workspace")?,
    };
    let root = tempfile::tempdir()?;
    let mut providers = Providers::start(root.path(), "youtube", scope).await?;
    let renderer = providers.wrap_renderer(if cancel {
        r#"echo $$ > "$0.pid"
exec /bin/sleep 20"#
    } else {
        // An MP4 free box adds two MiB without making the encoder run longer.
        r#""${0%/*}/ffmpeg" "$@"
printf '\000\040\000\010free' >> preview.mp4
dd if=/dev/zero bs=1048576 count=2 >> preview.mp4"#
    })?;
    let mut launch = template("youtube", scope)?;
    providers.configure(&mut launch.revision)?;
    launch.owner = server.launch.owner.clone();
    launch.revision.coordinator = launch.owner.clone();
    launch.revision.cwd = server.launch.revision.cwd.clone();
    let worker = Uuid::new_v4();
    for node in &mut launch.revision.nodes {
        node.worker = Some(worker);
    }
    let preview = preflight(&launch).await?;
    assert_eq!(preview.files().count(), 0);
    assert_eq!(
        server
            .client
            .submit_approved(&launch, &preview)
            .await
            .expect_err("unapproved enrollment")
            .downcast::<workflow_runtime::CoordinatorError>()?,
        workflow_runtime::CoordinatorError::Denied
    );
    server.enroll(&providers, &launch).await?;
    let mut changed = launch.clone();
    changed.key = Uuid::new_v4();
    changed
        .revision
        .nodes
        .iter_mut()
        .find(|node| node.node_type == "comfyui")
        .context("adapter")?
        .configuration["endpoint"] = json!(Uuid::new_v4());
    assert_eq!(
        server
            .client
            .submit_approved(&changed, &preflight(&changed).await?)
            .await
            .expect_err("unapproved enrollment")
            .downcast::<workflow_runtime::CoordinatorError>()?,
        workflow_runtime::CoordinatorError::Denied
    );
    let mut newer = launch.clone();
    newer.key = Uuid::new_v4();
    newer.revision.revision += 1;
    assert_eq!(
        server
            .client
            .submit_approved(&newer, &preflight(&newer).await?)
            .await
            .expect_err("unapproved enrollment")
            .downcast::<workflow_runtime::CoordinatorError>()?,
        workflow_runtime::CoordinatorError::Denied
    );
    let run = server.client.submit_approved(&launch, &preview).await?;
    tokio::time::timeout(Duration::from_secs(8), server.poll(false)).await??;
    let script = wait_for_review(&server.client, run).await?;
    decide(&server.client, run, Decision::Approve(script.intent)).await?;
    if cancel {
        let pid_path = renderer.with_extension("pid");
        let process = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(pid) = fs::read_to_string(&pid_path)
                    && let Ok(pid) = pid.trim().parse::<i32>()
                {
                    return rustix::process::Pid::from_raw(pid).context("pid");
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await??;
        let render = launch
            .revision
            .nodes
            .iter()
            .find(|node| node.node_type == "render")
            .context("render")?;
        assert!(
            server
                .client
                .activity(run)
                .await?
                .iter()
                .any(|(_, node, leased)| *leased && *node == render.id)
        );
        server.client.cancel(run).await?;
        assert_eq!(server.client.status(run).await?, Some(RunStatus::Canceled));
        tokio::time::timeout(Duration::from_secs(3), async {
            while rustix::process::test_kill_process(process).is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .context("leased renderer survived cancel")?;
        assert_eq!(
            rustix::process::test_kill_process(process),
            Err(rustix::io::Errno::SRCH)
        );
        assert!(providers.media_calls()?.1.is_empty());
        return Ok(());
    }
    let review = wait_for_review(&server.client, run).await?;
    let video = review.preview.context("rendered video")?;
    server.restart().await?;
    assert_eq!(server.client.submit_approved(&launch, &preview).await?, run);
    assert_eq!(gate(&server.client, run).await?, review);
    decide(&server.client, run, Decision::Reject(review.intent.attempt)).await?;
    assert_eq!(server.client.status(run).await?, Some(RunStatus::Rejected));
    let (media, bytes) = server.client.preview(scope, run, video).await?;
    assert_eq!(media, "video/mp4");
    assert!(bytes.len() > 2 * 1024 * 1024);
    assert_eq!(
        review.intent.digest,
        <[u8; 32]>::from(Sha256::digest(bytes))
    );
    server.corrupt_artifact(video)?;
    assert_eq!(
        server
            .client
            .preview(scope, run, video)
            .await
            .expect_err("tampered video")
            .downcast::<workflow_runtime::CoordinatorError>()?,
        workflow_runtime::CoordinatorError::Invalid
    );
    let (prompts, uploads) = providers.media_calls()?;
    assert_eq!(prompts.len(), 1);
    assert!(uploads.is_empty());
    Ok(())
}

async fn wait_for_review(client: &Coordinator, run: Uuid) -> Result<Gate> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(review) = client.supervision(run).await?.waiting.into_iter().next() {
                return Ok::<_, anyhow::Error>(review);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}
