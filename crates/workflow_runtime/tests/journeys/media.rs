use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;
#[derive(Default)]
pub(super) struct Traffic {
    pub(super) submits: Vec<Value>,
    pub(super) histories: Vec<String>,
    pub(super) interrupts: Vec<Value>,
    pub(super) uploads: Vec<Vec<u8>>,
    pub(super) sockets: usize,
    pub(super) missing: bool,
    pub(super) pending: bool,
    pub(super) lost: bool,
    pub(super) scoped_only: bool,
    pub(super) withhold: bool,
    pub(super) reject_delete: bool,
    pub(super) mismatch: bool,
    pub(super) original: Uuid,
}

pub(super) async fn server(picture: Vec<u8>) -> Result<(String, Arc<Mutex<Traffic>>)> {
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

pub(super) fn comfy(url: &str) -> Value {
    let api = json!({"1":{"class_type":"Loader","inputs":{"ckpt_name":"local.safetensors","text":"","seed":0,"image":""}},"2":{"class_type":"SaveImage","inputs":{"images":["1",0]}}});
    json!({"ComfyUI":{"url":url,"workflow":{"digest":<[u8;32]>::from(Sha256::digest(api.to_string())),"api":api,"prompt":["1","text"],"seed":["1","seed"],"source":["1","image"],"output":"2","seed_value":23,"source_name":"source.png","prompt_text":"fixture"}}})
}
pub(super) fn tool(name: &str) -> Result<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").context("PATH")?)
        .map(|path| path.join(name))
        .find(|path| path.is_file())
        .context("Install FFmpeg and ffprobe")
}
pub(super) async fn generate(root: &Path, source: &str, name: &str) -> Result<Vec<u8>> {
    let result = tokio::process::Command::new(tool("ffmpeg")?)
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
        .status()
        .await?;
    ensure!(result.success());
    Ok(std::fs::read(root.join(name))?)
}
