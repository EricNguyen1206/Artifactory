#![cfg(unix)]
#[path = "media/fixtures.rs"]
mod fixtures;
use agent_harness::CancellationToken;
use anyhow::{Context, Result, ensure};
use fixtures::{registration, scope, worker};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use uuid::Uuid;
use workflow_core::{
    Command, CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2,
    RunEvent,
};
use workflow_runtime::{
    Store,
    artifacts::Artifacts,
    store::{Decision, Repair},
    worker::{WorkerError, runtime_catalog},
};

const FEATURE: &str = r#"
async function frontend() { return "hello" }
async function backend() { return "world" }
async function integration() {
 if ((await frontend()) + " " + (await backend()) !== "hello world") throw Error();
 if (Bun.env.AWS_PROFILE || Bun.env.AWS_EC2_METADATA_DISABLED !== 'true' || Bun.env.AWS_ACCESS_KEY_ID !== 'test' || await Bun.file('/root/.aws/credentials').exists()) throw Error();
 const routes=await Bun.file('/proc/net/route').text();
 if(routes.trim().split('\n').length !== 1) throw Error();
 if(Bun.env.AWS_ENDPOINT_URL !== 'http://127.0.0.1:4566') throw Error();
 const result=await fetch(Bun.env.AWS_ENDPOINT_URL + '/', {redirect:'error'});
 if(!(await result.text()).includes("ListAllMyBucketsResult")) throw Error();
 const counters=(await Bun.file('/proc/net/dev').text()).trim().split('\n').slice(2);
 let externalPackets=0;
 for(const row of counters){
   const [iface,stats]=row.trim().split(':');
   if(iface!=='lo') externalPackets+=Number(stats.trim().split(/\s+/)[9]);
 }
 if(!counters.some(row=>row.includes("lo:")) || externalPackets!==0) throw Error();

}
"#;
fn commit(root: &Path) -> Result<()> {
    for args in [
        &["init", "-q"][..],
        &["add", "wu.feature.ts"],
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "feature",
            "--allow-empty",
        ],
    ] {
        ensure!(
            std::process::Command::new("/usr/bin/git")
                .env_clear()
                .current_dir(root)
                .args(args)
                .status()?
                .success()
        );
    }
    Ok(())
}

fn floci(borrowed: Option<&str>, operation: &str) -> Value {
    json!({"Floci":{"borrowed":borrowed,"operations":[operation]}})
}

#[tokio::test]
async fn floci_boundary_emulator_down_blocks_tests_and_unsupported_service_fails_closed()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let scope = scope();
    for (operation, expected) in [
        ("S3.ListBuckets", WorkerError::EmulatorDown),
        ("unsupported", WorkerError::UnsupportedOperation),
    ] {
        let (node, record) = registration(
            scope,
            "floci-docker",
            floci(Some(&"f".repeat(64)), operation),
        );
        let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
        let error = worker
            .invoke_adapter(job, CancellationToken::new())
            .await
            .expect_err("no fallback");
        assert_eq!(error.downcast_ref(), Some(&expected));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker with the pinned Floci and Bun images"]
async fn floci_boundary_borrowed_stack_survives() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let scope = scope();
    let (node, record) = registration(scope, "floci-docker", floci(None, "S3.ListBuckets"));
    let (owner, job) = worker(directory.path(), scope, Uuid::new_v4(), node, record)?;
    let stack = owner.prepare_dev(&job).await?;
    let (node, record) = registration(
        scope,
        "floci-docker",
        floci(Some(stack.container()), "S3.ListBuckets"),
    );
    let (guest, job) = worker(directory.path(), scope, Uuid::new_v4(), node, record)?;
    guest.prepare_dev(&job).await?.close().await?;
    guest.prepare_dev(&job).await?.close().await?;
    stack.close().await?;
    assert!(guest.prepare_dev(&job).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker with the pinned Floci and Bun images"]
async fn floci_boundary_changed_commit_denied_wrong_account_denied_and_approved_stub() -> Result<()>
{
    fullstack(false).await
}

#[tokio::test]
#[ignore = "requires Docker with the pinned Floci and Bun images"]
async fn floci_boundary_stopped_after_setup_blocks_integration_and_approval() -> Result<()> {
    fullstack(true).await
}

async fn fullstack(stop_before_tests: bool) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    std::fs::write(root.join("wu.feature.ts"), FEATURE)?;
    commit(root)?;
    let scope = scope();
    let store = Store::open(&root.join("store")).await?;
    let release = json!({"account":"123456789012","region":"us-east-1","environment":"staging","command":"./ship --dry-run","changes":"replace web"});
    let stack = if stop_before_tests {
        let (node, record) = registration(scope, "floci-docker", floci(None, "S3.ListBuckets"));
        let (owner, job) = worker(root, scope, Uuid::new_v4(), node, record)?;
        Some(owner.prepare_dev(&job).await?)
    } else {
        None
    };
    let borrowed = stack.as_ref().map(|stack| stack.container());
    let mut entries = vec![
        registration(scope, "floci-docker", floci(borrowed, "S3.ListBuckets")),
        registration(scope, "dev-tests", json!({"Integration":release})),
        registration(
            scope,
            "aws-deploy",
            json!({"DeploymentStub":{"release":release,"identity":"123456789012"}}),
        ),
    ];
    for (node, _) in &mut entries {
        if node.node_type == "aws-deploy" {
            node.policy = ExecutionPolicy::Approval
        }
    }
    for kind in ["frontend", "backend"] {
        let (mut node, _) = registration(scope, kind, Value::Null);
        node.configuration = json!({"type":kind});
        entries.push((node, Value::Null));
    }
    let id = |kind: &str| Uuid::new_v5(&scope.workspace, kind.as_bytes());
    for (node, _) in &mut entries {
        node.id = id(&node.node_type).to_string();
    }
    let mut graph = GraphV2 {
        version: 2,
        id: Uuid::new_v4(),
        name: "Fullstack".into(),
        description: String::new(),
        cwd: None,
        profile: scope.profile,
        workspace: Some(scope.workspace),
        coordinator: CoordinatorRef::Local,
        revision: 1,
        nodes: entries.iter().map(|(node, _)| node.clone()).collect(),
        edges: [
            ("frontend", "dev-tests"),
            ("backend", "dev-tests"),
            ("floci-docker", "dev-tests"),
            ("dev-tests", "aws-deploy"),
        ]
        .into_iter()
        .map(|(from, to)| Edge {
            id: Uuid::new_v4().to_string(),
            from: Endpoint {
                node: id(from).to_string(),
                port: "out".into(),
            },
            to: Endpoint {
                node: id(to).to_string(),
                port: "in".into(),
            },
            branch: EdgeBranch::Always,
            kind: EdgeKind::Flow,
        })
        .collect(),
    };
    let plan = workflow_core::validate(&graph, &runtime_catalog()?)?;
    let run = store
        .submit(Uuid::new_v4(), plan, CoordinatorRef::Local, "package", 3)
        .await?;
    let dispatch = async |run: Uuid, attempt: workflow_core::Attempt, wrong: bool| {
        let (node, mut record) = entries
            .iter()
            .find(|(node, _)| node.id == attempt.node)
            .context("node")?
            .clone();
        if wrong {
            record["target"]["DeploymentStub"]["identity"] = json!("999999999999");
        }
        let (worker, _) = worker(root, scope, run, node, record)?;
        worker
            .dispatch(
                &store,
                &Command::Dispatch(attempt),
                Duration::from_secs(30),
                CancellationToken::new(),
            )
            .await
    };
    let parallel = store.pending(run).await?;
    assert_eq!(parallel.len(), 3);
    futures::future::try_join_all(
        parallel
            .into_iter()
            .map(|attempt| dispatch(run, attempt, false)),
    )
    .await?;
    let tests = store.pending(run).await?.pop().context("tests")?;
    if let Some(stack) = stack {
        stack.close().await?;
        assert_eq!(
            dispatch(run, tests, false)
                .await
                .expect_err("emulator down")
                .downcast_ref(),
            Some(&WorkerError::EmulatorDown)
        );
        assert!(store.supervision(run).await?.waiting.is_empty());
        assert!(store.pending(run).await?.is_empty());
        return Ok(());
    }
    dispatch(run, tests, false).await?;
    let gate = store.supervision(run).await?;
    let rejected = gate.waiting.first().context("review")?.intent.clone();
    store
        .control(run, gate.sequence, Decision::Reject(rejected.attempt))
        .await?;
    assert!(store.pending(run).await?.is_empty());
    graph.revision += 1;
    let plan = workflow_core::validate(&graph, &runtime_catalog()?)?;
    let run = store
        .submit_repair(
            Uuid::new_v4(),
            plan,
            "package",
            Repair {
                parent: run,
                node: id("dev-tests"),
            },
        )
        .await?;
    let mut pending = store.pending(run).await?;
    assert_eq!(pending.len(), 1);
    dispatch(run, pending.pop().context("retest")?, false).await?;
    let gate = store.supervision(run).await?;
    let intent = gate.waiting.first().context("review")?.intent.clone();
    assert_ne!(rejected.attempt, intent.attempt);
    assert!(
        store
            .control(run, gate.sequence, Decision::Approve(rejected))
            .await
            .is_err()
    );
    for expected in [
        "123456789012",
        "us-east-1",
        "staging",
        "./ship --dry-run",
        "replace web",
    ] {
        assert!(intent.target.contains(expected));
    }
    assert_eq!(intent.digest, <[u8; 32]>::from(Sha256::digest(FEATURE)));
    let mut changed = intent.clone();
    changed.digest = [0; 32];
    assert!(
        store
            .control(run, gate.sequence, Decision::Approve(changed))
            .await
            .is_err()
    );
    store
        .control(run, gate.sequence, Decision::Approve(intent))
        .await?;
    let attempt = store.pending(run).await?.pop().context("deploy")?;
    assert_eq!(
        dispatch(run, attempt.clone(), true)
            .await
            .expect_err("wrong identity")
            .downcast_ref(),
        Some(&WorkerError::WrongAccount)
    );
    std::fs::write(root.join("wu.feature.ts"), "changed")?;
    assert_eq!(
        dispatch(run, attempt.clone(), false)
            .await
            .expect_err("changed revision")
            .downcast_ref(),
        Some(&WorkerError::Retest)
    );
    std::fs::write(root.join("wu.feature.ts"), FEATURE)?;
    commit(root)?;
    assert_eq!(
        dispatch(run, attempt.clone(), false)
            .await
            .expect_err("changed revision")
            .downcast_ref(),
        Some(&WorkerError::Retest)
    );
    ensure!(
        std::process::Command::new("/usr/bin/git")
            .env_clear()
            .current_dir(root)
            .args(["checkout", "-q", "HEAD^"])
            .status()?
            .success()
    );
    dispatch(run, attempt, false).await?;
    let events = store.events(run, 0).await?;
    let Some((_, RunEvent::Succeeded { outputs, .. })) = events.last() else {
        anyhow::bail!("receipt")
    };
    let artifacts = Artifacts::open(&root.join("cache"), scope)?;
    let receipt = artifacts
        .lookup(outputs.first().context("output")?.id)
        .await?;
    let value: Value = serde_json::from_slice(&artifacts.read(&receipt, 4096).await?)?;
    assert_eq!(value["command"], "./ship --dry-run");
    assert_eq!(value["environment"], json!({"AWS_REGION":"us-east-1"}));
    assert_eq!(value["simulated"], true);
    Ok(())
}

#[test]
fn floci_boundary_credentials_never_enter_preview() -> Result<()> {
    for field in ["command", "changes", "environment", "region", "account"] {
        for value in [
            format!("ASIA{}", "0".repeat(16)),
            format!("AKIA{}", "0".repeat(16)),
            format!("asia{}", "0".repeat(16)),
            "a1B2".repeat(10),
        ] {
            let mut fields = json!({"account":"123456789012","region":"us-east-1","environment":"asia-pacific","command":"./ship --dry-run","changes":"replace web"});
            fields[field] = json!(value);
            let release: workflow_runtime::worker::aws::Release = serde_json::from_value(fields)?;
            assert_eq!(
                release.validate().expect_err(field).downcast_ref(),
                Some(&WorkerError::Denied)
            );
        }
    }
    for command in [
        "./ship --token=fixture",
        "./ship --secret fixture",
        "./ship --access-key fixture",
    ] {
        let release: workflow_runtime::worker::aws::Release = serde_json::from_value(
            json!({"account":"123456789012","region":"us-east-1","environment":"staging","command":command,"changes":"replace web"}),
        )?;
        assert_eq!(
            release
                .validate()
                .expect_err("unsafe command")
                .downcast_ref(),
            Some(&WorkerError::Denied)
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker with the pinned Floci and Bun images"]
async fn floci_boundary_aborted_owner_cleans_only_its_stack() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let scope = scope();
    let (node, record) = registration(scope, "floci-docker", floci(None, "S3.ListBuckets"));
    let (owner, job) = worker(directory.path(), scope, Uuid::new_v4(), node, record)?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let stack = owner.prepare_dev(&job).await?;
        sender.send(stack.container().to_owned()).expect("receiver");
        std::future::pending::<()>().await;
        stack.close().await
    });
    let id = receiver.await?;
    handle.abort();
    assert!(handle.await.expect_err("canceled").is_cancelled());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let output = tokio::process::Command::new("docker")
                .env("DOCKER_CONFIG", "/var/empty")
                .env("DOCKER_HOST", "unix:///var/run/docker.sock")
                .args(["ps", "-aq", "--filter", &format!("id={id}")])
                .output()
                .await?;
            ensure!(output.status.success());
            if output.stdout.is_empty() {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    Ok(())
}
