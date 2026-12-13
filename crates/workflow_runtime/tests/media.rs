#![cfg(unix)]
#[path = "media/fixtures.rs"]
mod fixtures;
use anyhow::Result;
use fixtures::{registration, scope, worker};
use workflow_runtime::worker::adapters;

#[test]
fn comfy_recovery_native_workers() -> Result<()> {
    for kind in ["comfyui", "voiceover", "music", "render", "publish"] {
        assert!(adapters::supports(kind), "missing {kind} worker");
    }
    Ok(())
}

use agent_harness::CancellationToken;
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;
use workflow_core::{
    Command, CoordinatorRef, Edge, EdgeBranch, EdgeKind, Endpoint, ExecutionPolicy, GraphV2,
    RunEvent,
};
use workflow_runtime::{
    Store,
    artifacts::Artifacts,
    store::Decision,
    worker::{WorkerError, runtime_catalog},
};

#[derive(Default)]
struct Traffic {
    submits: Vec<Value>,
    histories: Vec<String>,
    interrupts: Vec<Value>,
    uploads: Vec<Vec<u8>>,
    sockets: usize,
    missing: bool,
    pending: bool,
    lost: bool,
    scoped_only: bool,
    withhold: bool,
    reject_delete: bool,
    mismatch: bool,
    original: Uuid,
}

async fn server(picture: Vec<u8>) -> Result<(String, Arc<Mutex<Traffic>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let traffic = Arc::new(Mutex::new(Traffic {
        original: Uuid::new_v4(),
        ..Default::default()
    }));
    let state = traffic.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let state = state.clone();
            let picture = picture.clone();
            tokio::spawn(async move {
                if let Err(error) = serve(stream, state, picture).await {
                    eprintln!("{error}");
                }
            });
        }
    });
    Ok((address, traffic))
}
async fn serve(mut stream: TcpStream, state: Arc<Mutex<Traffic>>, picture: Vec<u8>) -> Result<()> {
    let mut prefix = [0; 7];
    if stream.peek(&mut prefix).await? == 7 && &prefix == b"GET /ws" {
        let mut socket = async_tungstenite::tokio::accept_async(stream).await?;
        let id = {
            let mut traffic = state.lock().expect("traffic");
            traffic.sockets += 1;
            traffic.original
        };
        socket
            .send(
                serde_json::to_string(
                    &json!({"type":"progress","data":{"prompt_id":id,"value":1,"max":2}}),
                )?
                .into(),
            )
            .await?;
        socket.close(None).await?;
        return Ok(());
    }
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }
    let headers = String::from_utf8(request)?;
    let path = headers.split_whitespace().nth(1).context("path")?;
    let mut body = vec![
        0;
        headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap_or("0")
            .parse()?
    ];
    stream.read_exact(&mut body).await?;
    if path == "/prompt" && state.lock().expect("traffic").withhold {
        state
            .lock()
            .expect("traffic")
            .submits
            .push(serde_json::from_slice(&body)?);
        return std::future::pending().await;
    }
    let bytes = {
        let mut traffic = state.lock().expect("traffic");
        let id = traffic.original.to_string();
        let response = match path {
            "/object_info" => {
                json!({"Loader":{"input":{"required":{"ckpt_name":[[if traffic.missing{"other"}else{"local.safetensors"}]],"text":["STRING"],"seed":["INT"],"image":[["source.png"]]}},"output":["IMAGE"]},"SaveImage":{"input":{"required":{"images":[if traffic.mismatch{"MODEL"}else{"IMAGE"}]}},"output_node":true}})
            }
            "/prompt" => {
                traffic.submits.push(serde_json::from_slice(&body)?);
                if traffic.scoped_only {
                    traffic.original = serde_json::from_value(
                        traffic.submits.last().context("submit")?["prompt_id"].clone(),
                    )?;
                    return Ok(());
                }
                if traffic.lost {
                    return Ok(());
                }
                json!({"prompt_id":id})
            }
            "/history" => json!({}),
            "/queue" if traffic.scoped_only => anyhow::bail!("shared queue unavailable"),
            "/queue" if headers.starts_with("GET") => {
                json!({"queue_running":[[0,id,{},{"client_id":traffic.submits.last().context("submit")?["client_id"]}]],"queue_pending":[]})
            }
            "/interrupt" => {
                traffic.interrupts.push(json!("global"));
                json!({})
            }
            "/queue" => {
                traffic.interrupts.push(serde_json::from_slice(&body)?);
                json!({})
            }
            "/youtube" => {
                traffic.uploads.push(body);
                json!({"id":"simulation"})
            }
            path if path.starts_with("/history/") => {
                traffic.histories.push(path.to_owned());
                if traffic.pending || path != format!("/history/{id}") {
                    json!({})
                } else {
                    json!({id:{"status":{"completed":true,"status_str":"success"},"outputs":{"2":{"images":[{"filename":"fixture.png","subfolder":"","type":"output"}]}}}})
                }
            }
            path if path.starts_with("/view?") && path.contains("fixture.png") => Value::Null,
            _ => anyhow::bail!("unexpected path {path}"),
        };
        if response.is_null() {
            picture
        } else {
            serde_json::to_vec(&response)?
        }
    };
    let status = if path == "/queue"
        && headers.starts_with("POST")
        && state.lock().expect("traffic").reject_delete
    {
        "503 Unavailable"
    } else {
        "200 OK"
    };
    stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
            .as_bytes(),
        )
        .await?;
    stream.write_all(&bytes).await?;
    Ok(())
}

fn comfy(url: &str) -> Value {
    let api = json!({"1":{"class_type":"Loader","inputs":{"ckpt_name":"local.safetensors","text":"","seed":0,"image":""}},"2":{"class_type":"SaveImage","inputs":{"images":["1",0]}}});
    json!({"ComfyUI":{"url":url,"workflow":{"digest":<[u8;32]>::from(Sha256::digest(api.to_string())),"api":api,"prompt":["1","text"],"seed":["1","seed"],"source":["1","image"],"output":"2","seed_value":23,"source_name":"source.png","prompt_text":"fixture"}}})
}
#[tokio::test]
async fn comfy_recovery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (url, traffic) = server(b"\x89PNG\r\n\x1a\nfixture".to_vec()).await?;
    let scope = scope();
    let run = Uuid::new_v4();
    let (node, record) = registration(scope, "comfyui", comfy(&url));
    let (first, job) = worker(root.path(), scope, run, node.clone(), record.clone())?;
    traffic.lock().expect("traffic").missing = true;
    let error = first
        .render_media(job.clone(), CancellationToken::new())
        .await
        .expect_err("missing model");
    assert_eq!(error.downcast_ref(), Some(&WorkerError::MissingModel));
    assert!(traffic.lock().expect("traffic").submits.is_empty());
    {
        let mut traffic = traffic.lock().expect("traffic");
        traffic.missing = false;
        traffic.lost = true;
    }
    let outputs = first
        .render_media(job.clone(), CancellationToken::new())
        .await?;
    assert_eq!(outputs.first().context("picture")?.media_type, "image/png");
    drop(first);
    let (reconnected, fresh) = worker(root.path(), scope, run, node, record)?;
    let mut replay = serde_json::to_value(job)?;
    replay["grant"] = serde_json::to_value(fresh)?["grant"].clone();
    reconnected
        .render_media(serde_json::from_value(replay)?, CancellationToken::new())
        .await?;
    let traffic = traffic.lock().expect("traffic");
    assert_eq!(traffic.submits.len(), 1);
    let inputs = &traffic.submits.first().context("submit")?["prompt"]["1"]["inputs"];
    assert_eq!(inputs["text"], "fixture");
    assert_eq!(inputs["seed"], 23);
    assert_eq!(inputs["image"], "source.png");
    assert_eq!(
        traffic.histories.last(),
        Some(&format!("/history/{}", traffic.original))
    );
    assert!(traffic.interrupts.is_empty());
    assert!(traffic.sockets > 0);
    assert!(traffic.uploads.is_empty());
    drop(reconnected);
    Ok(())
}

fn tool(name: &str) -> Result<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").context("PATH")?)
        .map(|path| path.join(name))
        .find(|path| path.is_file())
        .context("Install FFmpeg and ffprobe")
}
fn generate(root: &Path, source: &str, name: &str) -> Result<Vec<u8>> {
    let result = std::process::Command::new(tool("ffmpeg")?)
        .current_dir(root)
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            source,
            "-t",
            "1",
            name,
        ])
        .status()?;
    ensure!(result.success());
    Ok(std::fs::read(root.join(name))?)
}

#[tokio::test]
async fn comfy_recovery_parallel_render_and_preview() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let picture = generate(root, "testsrc=size=320x180:rate=1", "fixture.png")?;
    generate(root, "sine=frequency=220", "voiceover.wav")?;
    generate(root, "sine=frequency=550", "music.wav")?;
    let (url, traffic) = server(picture).await?;
    let scope = scope();
    let store = Store::open(&root.join("database")).await?;
    std::fs::write(root.join("brief.txt"), "A short film about the sea")?;
    let (mut brief, _) = registration(scope, "document", Value::Null);
    brief.configuration = json!({"type":"document","path":"brief.txt"});
    let (mut script, tool_record) =
        registration(scope, "cli", json!({"Cli":{"executable":"/bin/cat"}}));
    script.policy = ExecutionPolicy::Approval;
    let mut entries = vec![
        (brief, Value::Null),
        (script, tool_record),
        registration(scope, "comfyui", comfy(&url)),
        registration(
            scope,
            "render",
            json!({"Render":{"executable":tool("ffmpeg")?}}),
        ),
        registration(
            scope,
            "publish",
            json!({"YouTubeStub":{"url":format!("{url}/youtube")}}),
        ),
    ];
    for kind in ["voiceover", "music"] {
        let (mut node, _) = registration(scope, kind, Value::Null);
        node.configuration = json!({"type":kind,"path":format!("{kind}.wav")});
        entries.push((node, Value::Null));
    }
    let graph = GraphV2 {
        version: 2,
        id: Uuid::new_v4(),
        name: "YouTube".into(),
        description: String::new(),
        cwd: None,
        profile: scope.profile,
        workspace: Some(scope.workspace),
        coordinator: CoordinatorRef::Local,
        revision: 1,
        nodes: entries.iter().map(|(node, _)| node.clone()).collect(),
        edges: [
            ("document", "cli"),
            ("cli", "comfyui"),
            ("cli", "voiceover"),
            ("cli", "music"),
            ("comfyui", "render"),
            ("voiceover", "render"),
            ("music", "render"),
            ("render", "publish"),
        ]
        .into_iter()
        .map(|(from, to)| Edge {
            id: Uuid::new_v4().to_string(),
            from: Endpoint {
                node: from.into(),
                port: "out".into(),
            },
            to: Endpoint {
                node: to.into(),
                port: "in".into(),
            },
            branch: EdgeBranch::Always,
            kind: EdgeKind::Flow,
        })
        .collect(),
    };
    let plan = workflow_core::validate(&graph, &runtime_catalog()?)?;
    for approve in [false, true] {
        let run = store
            .submit(
                Uuid::new_v4(),
                plan.clone(),
                CoordinatorRef::Local,
                "package",
                3,
            )
            .await?;
        let dispatch = |attempt: workflow_core::Attempt| async {
            let (node, record) = entries
                .iter()
                .find(|(node, _)| node.id == attempt.node)
                .context("node")?
                .clone();
            let (worker, _) = worker(root, scope, run, node, record)?;
            worker
                .dispatch(
                    &store,
                    &Command::Dispatch(attempt),
                    Duration::from_secs(15),
                    CancellationToken::new(),
                )
                .await
        };
        dispatch(store.pending(run).await?.pop().context("brief")?).await?;
        assert!(store.pending(run).await?.is_empty());
        let script = store.supervision(run).await?;
        store
            .control(
                run,
                script.sequence,
                Decision::Approve(
                    script
                        .waiting
                        .first()
                        .context("review script brief")?
                        .intent
                        .clone(),
                ),
            )
            .await?;
        dispatch(store.pending(run).await?.pop().context("script")?).await?;
        let parallel = store.pending(run).await?;
        assert_eq!(parallel.len(), 3);
        futures::future::try_join_all(parallel.into_iter().map(dispatch)).await?;
        {
            let traffic = traffic.lock().expect("traffic");
            assert!(
                traffic.submits.last().context("script prompt")?["prompt"]["1"]["inputs"]["text"]
                    .as_str()
                    .context("text")?
                    .contains("A short film about the sea")
            );
        }
        dispatch(store.pending(run).await?.pop().context("render")?).await?;
        let gate = store.supervision(run).await?;
        let intent = gate
            .waiting
            .first()
            .context("publish approval")?
            .intent
            .clone();
        let id = store
            .events(run, 0)
            .await?
            .into_iter()
            .rev()
            .find_map(|(_, event)| match event {
                RunEvent::Succeeded { outputs, .. } => outputs.first().map(|output| output.id),
                _ => None,
            })
            .context("video")?;
        let artifacts = Artifacts::open(&root.join("cache"), scope)?;
        let video = artifacts.lookup(id).await?;
        assert_eq!(
            gate.waiting.first().context("review")?.preview,
            Some(video.id)
        );
        assert!(gate.prompts.is_empty());
        assert_eq!(intent.digest, video.hash);
        assert_eq!(video.media_type, "video/mp4");
        let bytes = artifacts.read(&video, 1024 * 1024).await?;
        std::fs::write(root.join("preview.mp4"), &bytes)?;
        let probe = std::process::Command::new(tool("ffprobe")?)
            .current_dir(root)
            .args([
                "-v",
                "error",
                "-show_streams",
                "-show_format",
                "-of",
                "json",
                "preview.mp4",
            ])
            .output()?;
        ensure!(probe.status.success());
        let info: Value = serde_json::from_slice(&probe.stdout)?;
        assert_eq!(info["streams"][0]["codec_name"], "h264");
        assert_eq!(info["streams"][1]["codec_name"], "aac");
        assert!(
            (info["format"]["duration"]
                .as_str()
                .context("duration")?
                .parse::<f64>()?
                - 1.)
                .abs()
                < 0.1,
            "format={} video={} audio={}",
            info["format"]["duration"],
            info["streams"][0]["duration"],
            info["streams"][1]["duration"]
        );
        assert!(
            std::process::Command::new(tool("ffmpeg")?)
                .current_dir(root)
                .args([
                    "-v",
                    "error",
                    "-xerror",
                    "-i",
                    "preview.mp4",
                    "-f",
                    "null",
                    "-"
                ])
                .status()?
                .success()
        );
        if let Some(path) = std::env::var_os("WU_MEDIA_FIXTURE") {
            std::fs::write(path, &bytes)?;
        }
        assert!(traffic.lock().expect("traffic").uploads.is_empty());
        if approve {
            let mut stale = intent.clone();
            stale.digest = [0; 32];
            assert!(
                store
                    .control(run, gate.sequence, Decision::Approve(stale))
                    .await
                    .is_err()
            );
            store
                .control(run, gate.sequence, Decision::Approve(intent))
                .await?;
            dispatch(store.pending(run).await?.pop().context("approved upload")?).await?;
            assert_eq!(traffic.lock().expect("traffic").uploads, vec![bytes]);
        } else {
            store
                .control(run, gate.sequence, Decision::Reject(intent.attempt))
                .await?;
            assert!(store.pending(run).await?.is_empty());
            assert!(traffic.lock().expect("traffic").uploads.is_empty());
        }
    }
    Ok(())
}

#[tokio::test]
async fn comfy_recovery_cancel_only_own_prompt() -> Result<()> {
    cancel_prompt(false, None).await
}

#[tokio::test]
async fn comfy_recovery_cancel_withheld_response() -> Result<()> {
    cancel_prompt(true, None).await
}

enum WriteFault {
    Locked,
    Rejected,
}

#[tokio::test]
async fn comfy_recovery_cancel_with_locked_supervision() -> Result<()> {
    cancel_prompt(false, Some(WriteFault::Locked)).await
}

#[tokio::test]
async fn comfy_recovery_cancel_with_rejected_supervision() -> Result<()> {
    cancel_prompt(false, Some(WriteFault::Rejected)).await
}

async fn cancel_prompt(withhold: bool, fault: Option<WriteFault>) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (url, traffic) = server(Vec::new()).await?;
    traffic.lock().expect("traffic").pending = true;
    traffic.lock().expect("traffic").withhold = withhold;
    traffic.lock().expect("traffic").reject_delete = matches!(fault, Some(WriteFault::Rejected));
    let scope = scope();
    let (node, record) = registration(scope, "comfyui", comfy(&url));
    let graph = GraphV2 {
        version: 2,
        id: Uuid::new_v4(),
        name: "Shared".into(),
        description: String::new(),
        cwd: None,
        profile: scope.profile,
        workspace: Some(scope.workspace),
        coordinator: CoordinatorRef::Local,
        revision: 1,
        nodes: vec![node.clone()],
        edges: vec![],
    };
    let store = Store::open(&root.path().join("db")).await?;
    let run = store
        .submit(
            Uuid::new_v4(),
            workflow_core::validate(&graph, &runtime_catalog()?)?,
            CoordinatorRef::Local,
            "package",
            1,
        )
        .await?;
    let endpoint: Uuid = serde_json::from_value(node.configuration["endpoint"].clone())?;
    let (worker, _) = worker(root.path(), scope, run, node, record)?;
    let command = Command::Dispatch(store.pending(run).await?.pop().context("job")?);
    let cancel = CancellationToken::new();
    let (result, observed) = tokio::join!(
        worker.dispatch(&store, &command, Duration::from_secs(10), cancel.clone()),
        tokio::time::timeout(Duration::from_secs(5), async {
            if withhold {
                while traffic.lock().expect("traffic").submits.is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let state = store.supervision(run).await.expect("pending client");
                let prompt = state
                    .prompts
                    .first()
                    .expect("reservation visible before response");
                assert_eq!(prompt.endpoint, endpoint);
                assert_eq!(
                    json!(prompt.id),
                    traffic
                        .lock()
                        .expect("traffic")
                        .submits
                        .first()
                        .expect("submit")["client_id"]
                );
            } else {
                while !store
                    .supervision(run)
                    .await
                    .expect("supervision")
                    .prompts
                    .iter()
                    .any(|prompt| prompt.progress == Some((1, 2)))
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            use sqlx::Connection;
            let mut connection = sqlx::SqliteConnection::connect_with(
                &sqlx::sqlite::SqliteConnectOptions::new().filename(root.path().join("db")),
            )
            .await?;
            match fault {
                Some(WriteFault::Locked) => {
                    sqlx::query("BEGIN IMMEDIATE")
                        .execute(&mut connection)
                        .await?;
                }
                Some(WriteFault::Rejected) => {
                    sqlx::query("CREATE TRIGGER reject_prompt BEFORE INSERT ON comfy_prompts BEGIN SELECT RAISE(FAIL, 'unavailable'); END").execute(&mut connection).await?;
                }
                None => {}
            }
            cancel.cancel();
            while traffic.lock().expect("traffic").interrupts.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if matches!(fault, Some(WriteFault::Locked)) {
                sqlx::query("ROLLBACK").execute(&mut connection).await?;
            }
            if withhold {
                while store
                    .supervision(run)
                    .await?
                    .prompts
                    .iter()
                    .any(|prompt| prompt.awaiting_id)
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
    );
    observed??;
    let outstanding = store.supervision(run).await?.prompts;
    assert_eq!(
        outstanding.first().context("outstanding prompt")?.id,
        traffic.lock().expect("traffic").original
    );
    assert_eq!(
        result.expect_err("canceled").downcast_ref(),
        Some(&WorkerError::Canceled)
    );
    let traffic = traffic.lock().expect("traffic");
    assert_eq!(traffic.interrupts, [json!({"delete":[traffic.original]})]);
    assert!(traffic.uploads.is_empty());
    Ok(())
}

#[tokio::test]
async fn comfy_recovery_invalid_import_blocks_submit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (url, traffic) = server(Vec::new()).await?;
    let scope = scope();
    for (key, value) in [
        ("digest", json!(vec![0; 32])),
        ("output", json!("4")),
        ("prompt", json!(["1", "nonexistent"])),
        ("seed", json!(["2", "images"])),
        ("source_name", json!("../fixture.png")),
    ] {
        let mut target = comfy(&url);
        target["ComfyUI"]["workflow"][key] = value;
        let (node, record) = registration(scope, "comfyui", target);
        let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
        assert!(
            worker
                .render_media(job, CancellationToken::new())
                .await
                .is_err(),
            "{key}"
        );
    }
    assert!(traffic.lock().expect("traffic").submits.is_empty());
    Ok(())
}

#[tokio::test]
async fn comfy_recovery_client_id_history_after_lost_post() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mp4 = generate(root.path(), "testsrc=size=160x90:rate=24", "clip.mp4")?;
    let (url, traffic) = server(mp4.clone()).await?;
    traffic.lock().expect("traffic").scoped_only = true;
    let scope = scope();
    let (node, record) = registration(scope, "comfyui", comfy(&url));
    let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
    let output = worker.render_media(job, CancellationToken::new()).await?;
    let clip = output.first().context("video clip")?;
    assert_eq!(clip.media_type, "video/mp4");
    assert_eq!(
        Artifacts::open(&root.path().join("cache"), scope)?
            .read(clip, 1024 * 1024)
            .await?,
        mp4
    );
    assert_eq!(traffic.lock().expect("traffic").submits.len(), 1);
    Ok(())
}

#[tokio::test]
async fn comfy_recovery_incompatible_sockets_never_submit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (url, traffic) = server(b"\x89PNG\r\n\x1a\n".to_vec()).await?;
    traffic.lock().expect("traffic").mismatch = true;
    let scope = scope();
    for value in [json!(["1", 0]), json!("not a model")] {
        let mut target = comfy(&url);
        let workflow = &mut target["ComfyUI"]["workflow"];
        workflow["api"]["2"]["inputs"]["images"] = value;
        workflow["digest"] = json!(<[u8; 32]>::from(Sha256::digest(
            workflow["api"].to_string()
        )));
        let (node, record) = registration(scope, "comfyui", target);
        let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
        let error = worker
            .render_media(job, CancellationToken::new())
            .await
            .expect_err("incompatible socket");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::InvalidWorkflow));
    }
    assert!(traffic.lock().expect("traffic").submits.is_empty());
    Ok(())
}

#[tokio::test]
async fn comfy_recovery_truncated_receipt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (url, traffic) = server(b"\x89PNG\r\n\x1a\n".to_vec()).await?;
    let scope = scope();
    let (node, record) = registration(scope, "comfyui", comfy(&url));
    let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
    worker
        .render_media(job.clone(), CancellationToken::new())
        .await?;
    let client = traffic
        .lock()
        .expect("traffic")
        .submits
        .first()
        .context("submit")?["client_id"]
        .as_str()
        .context("client")?
        .to_owned();
    let receipt = root
        .path()
        .join("cache")
        .join(scope.profile.to_string())
        .join(scope.workspace.to_string())
        .join(format!("comfy-{client}.id"));
    std::fs::write(&receipt, b"short")?;
    traffic.lock().expect("traffic").missing = true;
    worker.render_media(job, CancellationToken::new()).await?;
    assert_eq!(
        std::fs::read(receipt)?,
        traffic.lock().expect("traffic").original.as_bytes()
    );
    assert_eq!(traffic.lock().expect("traffic").submits.len(), 1);
    Ok(())
}
