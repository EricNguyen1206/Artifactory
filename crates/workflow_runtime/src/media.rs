use super::{
    ArtifactRef, CancellationToken, Effect, Execution, Job, Phase, Process, Stdio, Worker,
    WorkerError,
    adapters::{Target, http_client, receive, send},
};
use anyhow::{Result, ensure};
use async_tungstenite::{tokio::connect_async_with_config, tungstenite::protocol::WebSocketConfig};
use futures::StreamExt;
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

pub const MEDIA_LIMIT: u64 = 64 * 1024 * 1024;
const JSON_LIMIT: u64 = 16 * 1024 * 1024;
pub fn supports(kind: &str) -> bool {
    matches!(
        kind,
        "comfyui" | "voiceover" | "music" | "render" | "publish"
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub api: Value,
    pub digest: [u8; 32],
    pub prompt: (String, String),
    pub seed: (String, String),
    pub source: Option<(String, String)>,
    pub output: String,
    pub seed_value: u64,
    pub source_name: Option<String>,
    pub prompt_text: String,
}

impl Workflow {
    pub(super) fn validate(&self) -> Result<()> {
        let invalid = WorkerError::InvalidWorkflow;
        ensure!(
            self.digest == <[u8; 32]>::from(Sha256::digest(serde_json::to_vec(&self.api)?)),
            invalid
        );
        let nodes = self.api.as_object().ok_or(invalid)?;
        ensure!(
            nodes.contains_key(&self.output)
                && self.source.is_some() == self.source_name.is_some()
                && self.prompt != self.seed,
            invalid
        );
        if let Some(source) = &self.source {
            ensure!(
                source != &self.prompt
                    && source != &self.seed
                    && self.source_name.as_deref().is_some_and(safe_name),
                invalid
            );
        }
        for (id, field) in [&self.prompt, &self.seed].into_iter().chain(&self.source) {
            ensure!(
                self.api[id]["inputs"]
                    .get(field)
                    .is_some_and(|value| !value.is_array()),
                invalid
            );
        }
        for (id, node) in nodes {
            ensure!(!id.is_empty() && node["class_type"].is_string(), invalid);
            for input in node["inputs"].as_object().ok_or(invalid)?.values() {
                if let Some(link) = input.as_array() {
                    ensure!(
                        matches!(link.as_slice(), [Value::String(source), index] if nodes.contains_key(source) && index.is_u64()),
                        invalid
                    );
                }
            }
        }
        Ok(())
    }

    fn bind(&self, info: &Value, text: &str) -> Result<Value> {
        let invalid = WorkerError::InvalidWorkflow;
        let mut api = self.api.clone();
        api[&self.prompt.0]["inputs"][&self.prompt.1] = text.into();
        api[&self.seed.0]["inputs"][&self.seed.1] = self.seed_value.into();
        if let (Some((id, field)), Some(source)) = (&self.source, &self.source_name) {
            api[id]["inputs"][field] = source.clone().into();
        }
        for (id, node) in api.as_object().ok_or(invalid)? {
            let schema = &info[node["class_type"].as_str().ok_or(invalid)?];
            let required = schema["input"]["required"].as_object().ok_or(invalid)?;
            let inputs = node["inputs"].as_object().ok_or(invalid)?;
            ensure!(required.keys().all(|key| inputs.contains_key(key)), invalid);
            if id == &self.output {
                ensure!(schema["output_node"] == true, invalid);
            }
            for (name, value) in inputs {
                let spec = required
                    .get(name)
                    .or_else(|| schema["input"]["optional"].get(name))
                    .ok_or(invalid)?;
                if id == &self.prompt.0 && name == &self.prompt.1 {
                    ensure!(spec[0] == "STRING", invalid);
                }
                if id == &self.seed.0 && name == &self.seed.1 {
                    ensure!(spec[0] == "INT", invalid);
                }
                if let Some(link) = value.as_array() {
                    let source =
                        api[link.first().and_then(Value::as_str).ok_or(invalid)?]["class_type"]
                            .as_str()
                            .ok_or(invalid)?;
                    let index = link.get(1).and_then(Value::as_u64).ok_or(invalid)?;
                    let output = info[source]["output"]
                        .get(usize::try_from(index)?)
                        .and_then(Value::as_str)
                        .ok_or(invalid)?;
                    let input = spec[0].as_str().ok_or(invalid)?;
                    ensure!(
                        output.split(',').all(|kind| {
                            !kind.trim().is_empty()
                                && input
                                    .split(',')
                                    .any(|accepted| accepted.trim() == kind.trim())
                        }),
                        invalid
                    );
                } else if let Some(options) =
                    spec[0].as_array().or_else(|| spec[1]["options"].as_array())
                {
                    ensure!(options.contains(value), WorkerError::MissingModel);
                } else {
                    match spec[0].as_str() {
                        Some("STRING") => ensure!(value.is_string(), invalid),
                        Some("INT") => ensure!(value.is_u64() || value.is_i64(), invalid),
                        Some("FLOAT") => ensure!(value.is_number(), invalid),
                        Some("BOOLEAN") => ensure!(value.is_boolean(), invalid),
                        _ => return Err(invalid.into()),
                    }
                }
            }
        }
        Ok(api)
    }
}

fn safe_name(value: &str) -> bool {
    !value.is_empty() && !matches!(value, "." | "..") && !value.contains(['/', '\\', '\0'])
}

impl Worker {
    pub async fn render_media(
        &self,
        job: Job,
        cancel: CancellationToken,
    ) -> Result<Vec<ArtifactRef>> {
        ensure!(supports(&self.grant.node.node_type), WorkerError::Denied);
        self.invoke_adapter(job, cancel).await
    }

    pub(super) async fn run_media(
        &self,
        target: &Target,
        execution: &mut Execution<'_>,
    ) -> Result<Vec<ArtifactRef>> {
        let artifact = match target {
            Target::ComfyUI { url, workflow } => self.generate(url, workflow, execution).await?,
            Target::Render { executable } => self.render(executable, execution).await?,
            Target::YouTubeStub { url } => {
                let job = execution.job;
                let [(_, _, video)] = job.inputs.as_slice() else {
                    return Err(WorkerError::Denied.into());
                };
                ensure!(video.media_type == "video/mp4", WorkerError::Denied);
                let bytes = self.artifacts.read(video, self.grant.quota).await?;
                execution
                    .store
                    .ok_or(WorkerError::Denied)?
                    .authorize_video(job.run, &job.attempt, video.hash)
                    .await?;
                let client = http_client().await?;
                let request = client
                    .post(url)
                    .header("Content-Type", "video/mp4")
                    .body(bytes)
                    .build()?;
                let response = send(client, request, false, execution).await?;
                let reply: Value = serde_json::from_slice(&receive(response, 4096, None).await?)?;
                ensure!(reply["id"].is_string(), WorkerError::Uncertain);
                let receipt = format!("Simulated upload of {}", video.id);
                self.artifacts
                    .write(receipt.as_bytes(), "text/plain", 4096)
                    .await?
            }
            _ => return Err(WorkerError::Denied.into()),
        };
        execution.phase = Phase::Claimed;
        Ok(vec![artifact])
    }

    async fn render(
        &self,
        executable: &Path,
        execution: &mut Execution<'_>,
    ) -> Result<ArtifactRef> {
        execution.claim(Effect::Idempotent).await?;
        let directory = tempfile::tempdir()?;
        let mut flags = Vec::new();
        let mut budget = self.grant.quota;
        let mut image = false;
        let mut voice_duration = None;
        for (_, role, artifact) in &execution.job.inputs {
            let (name, format) = match artifact.media_type.as_str() {
                "image/png" => ("visual", "png_pipe"),
                "image/jpeg" => ("visual", "jpeg_pipe"),
                "image/webp" => ("visual", "webp_pipe"),
                "video/mp4" => ("visual", "mov"),
                "audio/wav" if role == "voiceover" => ("voice", "wav"),
                "audio/wav" if role == "music" => ("music", "wav"),
                _ => return Err(WorkerError::InputUnavailable.into()),
            };
            ensure!(
                !flags.iter().any(|(key, _)| *key == name),
                WorkerError::InputUnavailable
            );
            flags.push((name, format));
            image |= artifact.media_type.starts_with("image/");
            let bytes = self.artifacts.read(artifact, budget).await?;
            budget -= artifact.size;
            if name == "voice" {
                let voice = hound::WavReader::new(bytes.as_slice())
                    .map_err(|_| WorkerError::InputUnavailable)?;
                let rate = voice.spec().sample_rate;
                ensure!(
                    rate > 0 && voice.duration() > 0,
                    WorkerError::InputUnavailable
                );
                voice_duration = Some(f64::from(voice.duration()) / f64::from(rate));
            }
            tokio::fs::write(directory.path().join(name), bytes).await?;
        }
        let mut command = Process::new(executable);
        command
            .kill_on_drop(true)
            .env_clear()
            .current_dir(directory.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args(["-nostdin", "-xerror", "-loglevel", "error"]);
        if image {
            command.args(["-loop", "1", "-framerate", "24"]);
        }
        for name in ["visual", "voice", "music"] {
            let (_, format) = flags
                .iter()
                .find(|(key, _)| *key == name)
                .ok_or(WorkerError::InputUnavailable)?;
            command.args(["-protocol_whitelist", "file", "-f", format, "-i", name]);
        }
        if image {
            // Under load, FFmpeg can encode several seconds of a looping still before
            // -shortest observes the end of the narration.
            let duration = voice_duration.ok_or(WorkerError::InputUnavailable)?;
            command.arg("-t").arg(format!("{duration:.6}"));
        }
        let status = command
            .args([
                "-filter_complex",
                "[1:a][2:a]amix=inputs=2:duration=first:weights=1 0.2[a]",
                "-map",
                "0:v:0",
                "-map",
                "[a]",
                "-map_metadata",
                "-1",
                "-vf",
                "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
                "-movflags",
                "+faststart",
                "-fs",
                &self.grant.quota.to_string(),
                "preview.mp4",
            ])
            .status()
            .await
            .map_err(|_| WorkerError::Unavailable)?;
        ensure!(status.success(), WorkerError::Failed);
        let file = tokio::fs::File::open(directory.path().join("preview.mp4")).await?;
        let artifact = self
            .artifacts
            .write(file, "video/mp4", self.grant.quota)
            .await?;
        if let Some(store) = execution.store {
            store.record_render(artifact.id, artifact.hash).await?;
        }
        Ok(artifact)
    }
}

async fn json_response(response: reqwest::Response) -> Result<Value> {
    ensure!(response.status().is_success(), WorkerError::Unavailable);
    Ok(serde_json::from_slice(
        &receive(response, JSON_LIMIT, None).await?,
    )?)
}

async fn get(url: String) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(10), async {
        json_response(http_client().await?.get(url).send().await?).await
    })
    .await?
}

// Older ComfyUI servers ignore client-assigned prompt IDs. A lost POST can only
// be attributed by the unique client_id that survives in both queue and history.
async fn recover(url: &str, client: Uuid) -> Result<Option<Uuid>> {
    if let Ok(history) = get(format!("{url}/history/{client}")).await
        && history.get(client.to_string()).is_some()
    {
        return Ok(Some(client));
    }
    let queue = get(format!("{url}/queue")).await?;
    let lookup = |item: &Value| {
        if item[3]["client_id"] == client.to_string() {
            item[1].as_str().and_then(|id| Uuid::parse_str(id).ok())
        } else {
            None
        }
    };
    for key in ["queue_pending", "queue_running"] {
        if let Some(id) = queue[key]
            .as_array()
            .and_then(|entries| entries.iter().find_map(lookup))
        {
            return Ok(Some(id));
        }
    }
    let history = get(format!("{url}/history")).await?;
    Ok(history
        .as_object()
        .and_then(|entries| entries.values().find_map(|value| lookup(&value["prompt"]))))
}

struct Pending<'a> {
    url: &'a str,
    client: Uuid,
    run: Uuid,
    store: Option<&'a crate::Store>,
    tracked: crate::store::ComfyPrompt,
    armed: bool,
}

impl Pending<'_> {
    async fn record(&self) -> Result<()> {
        if let Some(store) = self.store {
            store
                .track_prompt(self.run, self.client, Some(&self.tracked))
                .await?;
        }
        Ok(())
    }

    async fn finish(&mut self) -> Result<()> {
        self.armed = false;
        if let Some(store) = self.store {
            store.track_prompt(self.run, self.client, None).await?;
        }
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let url = self.url.to_owned();
        let store = self.store.cloned();
        let client = self.client;
        let run = self.run;
        let mut prompt = self.tracked.clone();
        // Older /interrupt handlers ignore the ID and stop somebody else's job.
        tokio::spawn(async move {
            let limit = Duration::from_secs(5);
            if prompt.awaiting_id {
                let Ok(Ok(Some(id))) = tokio::time::timeout(limit, recover(&url, client)).await
                else {
                    eprintln!(
                        "ComfyUI cancellation could not resolve the prompt for client {client}"
                    );
                    return;
                };
                prompt.id = id;
                prompt.awaiting_id = false;
            }
            let delete = async {
                let response = http_client()
                    .await?
                    .post(format!("{url}/queue"))
                    .header("Content-Type", "application/json")
                    .body(serde_json::to_vec(&json!({"delete":[prompt.id]}))?)
                    .send()
                    .await?;
                ensure!(response.status().is_success(), WorkerError::Uncertain);
                Ok::<_, anyhow::Error>(())
            };
            let record = async {
                if let Some(store) = store {
                    store.track_prompt(run, client, Some(&prompt)).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let (deletion, recording) = tokio::join!(
                tokio::time::timeout(limit, delete),
                tokio::time::timeout(limit, record)
            );
            if !matches!(deletion, Ok(Ok(()))) {
                eprintln!(
                    "ComfyUI queue deletion unconfirmed for prompt {}",
                    prompt.id
                );
            }
            if !matches!(recording, Ok(Ok(()))) {
                eprintln!(
                    "ComfyUI cancellation supervision update failed for prompt {}",
                    prompt.id
                );
            }
        });
    }
}

impl Worker {
    async fn generate(
        &self,
        url: &str,
        workflow: &Workflow,
        execution: &mut Execution<'_>,
    ) -> Result<ArtifactRef> {
        let url = url.trim_end_matches('/');
        let job = execution.job;
        let endpoint = self.grant.endpoint.ok_or(WorkerError::Denied)?;
        let client = Uuid::new_v5(
            &job.run,
            &serde_json::to_vec(&(&job.attempt.node, &job.attempt.iteration, endpoint))?,
        );
        let reservation = format!("comfy-{client}.json");
        let receipt = format!("comfy-{client}.id");
        let http = http_client().await?;
        let (saved, reserved) = match self.artifacts.file(&receipt, OFlags::RDONLY) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(17).read_to_end(&mut bytes).await?;
                (Uuid::from_slice(&bytes).ok(), true)
            }
            Err(error) if error.downcast_ref() == Some(&rustix::io::Errno::NOENT) => {
                match self.artifacts.file(&reservation, OFlags::RDONLY) {
                    Ok(_) => (None, true),
                    Err(error) if error.downcast_ref() == Some(&rustix::io::Errno::NOENT) => {
                        (None, false)
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        let mut websocket = url::Url::parse(&format!("{url}/ws?clientId={client}"))?;
        websocket
            .set_scheme(if websocket.scheme() == "https" {
                "wss"
            } else {
                "ws"
            })
            .map_err(|_| WorkerError::Denied)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        let mut socket = tokio::time::timeout(
            Duration::from_secs(2),
            connect_async_with_config(websocket.as_str(), Some(config)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|(socket, _)| socket);
        let mut pending = Pending {
            url,
            client,
            run: job.run,
            store: execution.store,
            armed: false,
            tracked: crate::store::ComfyPrompt {
                endpoint,
                id: saved.unwrap_or(client),
                awaiting_id: saved.is_none(),
                progress: None,
            },
        };
        let mut accepted = saved;
        if reserved {
            execution.claim(Effect::Idempotent).await?;
            pending.armed = true;
            pending.record().await?;
        } else {
            let prompt = match job.inputs.as_slice() {
                [] => workflow.prompt_text.clone(),
                [(_, _, script)] if script.media_type.starts_with("text/") => {
                    String::from_utf8(self.artifacts.read(script, self.grant.quota).await?)?
                }
                _ => return Err(WorkerError::InputUnavailable.into()),
            };
            ensure!(!prompt.trim().is_empty(), WorkerError::InputUnavailable);
            let api = workflow.bind(&get(format!("{url}/object_info")).await?, &prompt)?;
            let body =
                serde_json::to_vec(&json!({"prompt":api,"client_id":client,"prompt_id":client}))?;
            execution.claim(Effect::Idempotent).await?;
            // A durable exclusive reservation fences both concurrent workers and
            // a crash between the HTTP write and recording the server's ID.
            match self
                .artifacts
                .file(&reservation, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)
            {
                Ok(mut file) => {
                    let record = json!({"endpoint":endpoint,"digest":workflow.digest,"seed":workflow.seed_value,"client_id":client});
                    file.write_all(&serde_json::to_vec(&record)?).await?;
                    file.flush().await?;
                    file.sync_all().await?;
                    pending.record().await?;
                    pending.armed = true;
                    let submit = async {
                        let response = http
                            .post(format!("{url}/prompt"))
                            .header("Content-Type", "application/json")
                            .body(body)
                            .send()
                            .await?;
                        ensure!(
                            !response.status().is_client_error(),
                            WorkerError::InvalidWorkflow
                        );
                        json_response(response).await
                    };
                    match tokio::time::timeout(Duration::from_secs(10), submit).await {
                        Ok(Ok(result)) => {
                            accepted = result["prompt_id"]
                                .as_str()
                                .and_then(|id| Uuid::parse_str(id).ok())
                        }
                        Ok(Err(error))
                            if error.downcast_ref() == Some(&WorkerError::InvalidWorkflow) =>
                        {
                            pending.finish().await?;
                            return Err(error);
                        }
                        _ => {}
                    }
                }
                Err(error) if error.downcast_ref() == Some(&rustix::io::Errno::EXIST) => {
                    pending.record().await?;
                    pending.armed = true;
                }
                Err(error) => return Err(error),
            }
        }
        if saved.is_none() {
            let id = match accepted {
                Some(id) => id,
                None => recover(url, client)
                    .await
                    .map_err(|_| WorkerError::Uncertain)?
                    .ok_or(WorkerError::Uncertain)?,
            };
            pending.tracked.id = id;
            pending.tracked.awaiting_id = false;
            self.artifacts.publish_receipt(&receipt, id).await?;
        }
        pending.armed = true;
        pending.record().await?;
        let id = pending.tracked.id;
        let history_url = format!("{url}/history/{id}");
        let result = loop {
            if let Ok(history) = get(history_url.clone()).await
                && let Some(entry) = history.get(id.to_string())
            {
                pending.finish().await?;
                ensure!(entry["status"]["completed"] == true, WorkerError::Failed);
                break entry["outputs"][&workflow.output].clone();
            }
            let interval = tokio::time::sleep(Duration::from_millis(500));
            tokio::pin!(interval);
            while let Some(stream) = socket.as_mut() {
                let message = tokio::select! {
                    _=&mut interval=>break,
                    event=stream.next()=>event,
                };
                let Some(Ok(message)) =
                    message.filter(|reply| reply.as_ref().is_ok_and(|message| !message.is_close()))
                else {
                    socket = None;
                    break;
                };
                if !message.is_text() {
                    continue;
                }
                let Ok(event) = serde_json::from_slice::<Value>(&message.into_data()) else {
                    continue;
                };
                let data = &event["data"];
                if data["prompt_id"] != id.to_string() {
                    continue;
                }
                match event["type"].as_str() {
                    Some("execution_success" | "execution_error" | "execution_interrupted") => {
                        break;
                    }
                    Some("progress") => {
                        if let (Some(value), Some(max)) =
                            (data["value"].as_u64(), data["max"].as_u64())
                        {
                            pending.tracked.progress = Some((value, max));
                            pending.record().await?;
                        }
                    }
                    _ => {}
                }
            }
            if socket.is_none() {
                interval.await;
            }
        };
        let file = ["images", "videos", "gifs"]
            .iter()
            .find_map(|key| result[*key].get(0))
            .ok_or(WorkerError::Failed)?;
        let name = file["filename"]
            .as_str()
            .filter(|name| safe_name(name))
            .ok_or(WorkerError::Denied)?;
        let folder = file["subfolder"].as_str().ok_or(WorkerError::Denied)?;
        ensure!(
            file["type"] == "output" && (folder.is_empty() || folder.split('/').all(safe_name)),
            WorkerError::Denied
        );
        let mut view = url::Url::parse(&format!("{url}/view"))?;
        view.query_pairs_mut()
            .append_pair("filename", name)
            .append_pair("subfolder", folder)
            .append_pair("type", "output");
        let response = http.get(view).send().await?;
        ensure!(response.status().is_success(), WorkerError::Failed);
        let bytes = receive(response, self.grant.quota, None).await?;
        let kind = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            "image/webp"
        } else if bytes.get(4..8) == Some(b"ftyp") {
            "video/mp4"
        } else {
            return Err(WorkerError::Failed.into());
        };
        self.artifacts
            .write(bytes.as_slice(), kind, self.grant.quota)
            .await
    }
}
