#[cfg(unix)]
#[path = "../tests/media/fixtures.rs"]
mod fixtures;

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    use agent_harness::CancellationToken;
    use anyhow::{Context, ensure};
    use fixtures::{registration, scope, worker};
    use serde_json::Value;
    use std::time::{Duration, SystemTime};
    use uuid::Uuid;
    let path=std::env::args_os().nth(1).context(
        "ComfyUI smoke unavailable. Pass a trusted target file containing the image and video workflows",
    )?;
    let targets: [Value; 2] = serde_json::from_slice(&std::fs::read(path)?)?;
    let root = tempfile::tempdir()?;
    let scope = scope();
    for (target, expected) in targets.into_iter().zip(["image/", "video/mp4"]) {
        ensure!(target.get("ComfyUI").is_some());
        let (node, record) = registration(scope, "comfyui", target);
        let (worker, job) = worker(root.path(), scope, Uuid::new_v4(), node, record)?;
        let mut job = serde_json::to_value(job)?;
        job["deadline"] = serde_json::to_value(SystemTime::now() + Duration::from_secs(1800))?;
        let outputs = worker
            .render_media(serde_json::from_value(job)?, CancellationToken::new())
            .await?;
        let artifact = outputs.first().context("missing ComfyUI output")?;
        ensure!(
            artifact.media_type.starts_with(expected),
            "Unexpected ComfyUI media type"
        );
        println!("{} {} bytes", artifact.media_type, artifact.size);
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("ComfyUI smoke unavailable on this platform")
}
