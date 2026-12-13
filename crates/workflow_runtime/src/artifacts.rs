use anyhow::{Result, ensure};
use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    os::unix::fs::DirBuilderExt,
    path::{Component, Path},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    pub profile: Uuid,
    pub workspace: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRef {
    pub scope: Scope,
    pub id: Uuid,
    pub hash: [u8; 32],
    pub size: u64,
    pub media_type: String,
}

pub struct Artifacts {
    directory: File,
    scope: Scope,
}

const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(crate) fn scoped_file(root: &Path, path: &Path) -> Result<tokio::fs::File> {
    let mut directory = open(root, DIRECTORY, Mode::empty())?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            anyhow::bail!("Expected workspace-relative path")
        };
        if parts.peek().is_none() {
            let file = File::from(openat(
                &directory,
                name,
                OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )?);
            ensure!(file.metadata()?.is_file(), "Expected a regular file");
            return Ok(tokio::fs::File::from_std(file));
        }
        directory = openat(&directory, name, DIRECTORY, Mode::empty())?;
    }
    anyhow::bail!("Missing input path")
}

impl Artifacts {
    pub fn open(root: &Path, scope: Scope) -> Result<Self> {
        ensure!(
            !scope.profile.is_nil() && !scope.workspace.is_nil(),
            "Missing artifact scope"
        );
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let mut directory = open(root, DIRECTORY, Mode::empty())?;
        for id in [scope.profile, scope.workspace] {
            let name = id.to_string();
            match mkdirat(&directory, &name, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            directory = openat(&directory, &name, DIRECTORY, Mode::empty())?;
        }
        Ok(Self {
            directory: directory.into(),
            scope,
        })
    }

    pub(super) fn file(&self, name: &str, flags: OFlags) -> Result<tokio::fs::File> {
        let file = File::from(openat(
            &self.directory,
            name,
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )?);
        ensure!(file.metadata()?.is_file(), "Invalid artifact");
        Ok(tokio::fs::File::from_std(file))
    }

    pub(super) async fn publish_receipt(&self, name: &str, prompt: Uuid) -> Result<()> {
        let id = Uuid::new_v4();
        let temporary = id.to_string();
        let mut file = self.file(&temporary, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL)?;
        let mut cleanup = Incomplete {
            store: self,
            id,
            complete: false,
        };
        file.write_all(prompt.as_bytes()).await?;
        file.flush().await?;
        file.sync_all().await?;
        rustix::fs::renameat(&self.directory, temporary.as_str(), &self.directory, name)?;
        cleanup.complete = true;
        Ok(())
    }

    pub async fn write(
        &self,
        mut source: impl AsyncRead + Unpin,
        media_type: &'static str,
        limit: u64,
    ) -> Result<ArtifactRef> {
        let id = Uuid::new_v4();
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        let mut output = self.file(&id.to_string(), flags)?;
        let mut cleanup = Incomplete {
            store: self,
            id,
            complete: false,
        };
        let mut hash = Sha256::new();
        let mut size = 0u64;
        let mut buffer = vec![0; 65536];
        loop {
            let count = source.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            size = size
                .checked_add(count as u64)
                .filter(|size| *size <= limit)
                .ok_or(super::worker::WorkerError::Quota)?;
            let chunk = &buffer[..count];
            hash.update(chunk);
            output.write_all(chunk).await?;
        }
        output.flush().await?;
        output.sync_all().await?;
        let artifact = ArtifactRef {
            scope: self.scope,
            id,
            hash: hash.finalize().into(),
            size,
            media_type: media_type.into(),
        };
        let mut metadata = self.file(&format!("{id}.json"), flags)?;
        metadata.write_all(&serde_json::to_vec(&artifact)?).await?;
        metadata.flush().await?;
        metadata.sync_all().await?;
        cleanup.complete = true;
        Ok(artifact)
    }

    pub async fn lookup(&self, id: Uuid) -> Result<ArtifactRef> {
        let mut metadata = Vec::new();
        self.file(&format!("{id}.json"), OFlags::RDONLY)?
            .take(4096)
            .read_to_end(&mut metadata)
            .await?;
        let artifact: ArtifactRef = serde_json::from_slice(&metadata)?;
        ensure!(
            artifact.scope == self.scope && artifact.id == id,
            "Wrong artifact scope"
        );
        Ok(artifact)
    }

    pub async fn read(&self, artifact: &ArtifactRef, limit: u64) -> Result<Vec<u8>> {
        ensure!(artifact.scope == self.scope, "Wrong artifact scope");
        ensure!(artifact.size <= limit, super::worker::WorkerError::Quota);
        let mut bytes = Vec::new();
        self.file(&artifact.id.to_string(), OFlags::RDONLY)?
            .take(artifact.size.saturating_add(1))
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() as u64 == artifact.size
                && <[u8; 32]>::from(Sha256::digest(&bytes)) == artifact.hash,
            "Artifact integrity check failed"
        );
        Ok(bytes)
    }
}

// A cancelled future can leave a partial file even without an I/O error.
struct Incomplete<'a> {
    store: &'a Artifacts,
    id: Uuid,
    complete: bool,
}

impl Drop for Incomplete<'_> {
    fn drop(&mut self) {
        if !self.complete {
            for name in [self.id.to_string(), format!("{}.json", self.id)] {
                if let Err(error) =
                    rustix::fs::unlinkat(&self.store.directory, name, rustix::fs::AtFlags::empty())
                    && error != rustix::io::Errno::NOENT
                {
                    eprintln!("Workflow artifact cleanup failed: {error}");
                }
            }
        }
    }
}
