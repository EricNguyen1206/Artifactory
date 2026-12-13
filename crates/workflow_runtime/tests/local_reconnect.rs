#![cfg(unix)]
mod local_reconnect {
    use anyhow::Result;
    use std::{path::Path, process::Stdio};
    use tokio::process::{Child, Command};
    use uuid::Uuid;
    use workflow_core::{CoordinatorRef, RunEvent, WorkflowGraph};
    use workflow_runtime::{Coordinator, CoordinatorError, Launch, Store};
    const HELPER: &str = env!("CARGO_BIN_EXE_wu-workflow");

    fn private_root() -> Result<tempfile::TempDir> {
        use std::os::unix::fs::PermissionsExt;
        Ok(tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?)
    }

    fn start(root: &Path) -> Result<Child> {
        Ok(Command::new(HELPER)
            .arg("--serve")
            .arg(root)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()?)
    }

    fn launch(profile: Uuid) -> Result<Launch> {
        let mut revision = WorkflowGraph::template_agents_skill_loop().to_v2(profile)?;
        revision.nodes.truncate(2);
        revision.edges.truncate(1);
        Ok(Launch {
            key: Uuid::new_v4(),
            revision,
            owner: CoordinatorRef::Local,
            package_digest: "a".repeat(64),
        })
    }

    #[tokio::test]
    async fn launch_twice_with_same_key_returns_one_run() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let request = launch(profile)?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(request.clone()).await?;
        assert_eq!(client.submit(request.clone()).await?, run);
        assert_eq!(client.events(run, 0).await?, [RunEvent::Start]);
        let connected = Coordinator::launch(root.path(), profile, Path::new(HELPER)).await?;
        assert_eq!(connected.events(run, 0).await?, [RunEvent::Start]);
        let mut duplicate = start(root.path())?;
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), duplicate.wait())
                .await??
                .success()
        );
        assert!(child.try_wait()?.is_none());
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn lost_acknowledgment_reuses_the_committed_run() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let mut request = launch(profile)?;
        request
            .revision
            .nodes
            .first_mut()
            .expect("fixture")
            .configuration["secret_ref"] =
            serde_json::json!({"profile":profile,"id":Uuid::new_v4()});
        let first = client.submit(request.clone()).await?;
        let mut stream = UnixStream::connect(root.path().join("ipc")).await?;
        stream.write_u16(1).await?;
        stream
            .write_all(&std::fs::read(root.path().join("token"))?)
            .await?;
        stream.write_all(profile.as_bytes()).await?;
        assert_eq!(stream.read_u8().await?, 0);
        request.key = Uuid::new_v4();
        let payload = serde_json::to_vec(&serde_json::json!({"Submit":request}))?;
        stream.write_u32(u32::try_from(payload.len())?).await?;
        stream.write_all(&payload).await?;
        assert!(stream.read_u32().await? > 0);
        drop(stream);
        let store = Store::open(&root.path().join("runs.sqlite")).await?;
        let pending = store.expire_leases().await?;
        assert_eq!(pending.len(), 2);
        let run = client.submit(request).await?;
        assert_ne!(first, run);
        assert_eq!(store.expire_leases().await?, pending);
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn replay_larger_than_one_frame_keeps_the_cursor() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(launch(profile)?).await?;
        let database = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(root.path().join("runs.sqlite")),
        )
        .await?;
        let mut expected = Vec::new();
        for sequence in 2..=6 {
            let event = RunEvent::Turn {
                attempt: Uuid::new_v4(),
                edge: "x".repeat(1024 * 1024),
            };
            sqlx::query("INSERT INTO events(run,sequence,event,commands) VALUES(?,?,?,'[]')")
                .bind(run)
                .bind(sequence)
                .bind(sqlx::types::Json(&event))
                .execute(&database)
                .await?;
            expected.push(event);
        }
        let replay = client.events(run, 1).await?;
        assert!(replay == expected);
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn conflicting_digest_is_rejected() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let client = Coordinator::new(root.path(), profile)?;
        let mut request = launch(profile)?;
        assert!(client.submit(request.clone()).await.is_err());
        assert_eq!(
            client.pinned_owner(request.key).await?,
            CoordinatorRef::Local
        );
        request.package_digest = "b".repeat(64);
        assert_eq!(
            client
                .submit(request)
                .await
                .expect_err("changed digest")
                .downcast_ref(),
            Some(&CoordinatorError::Conflict)
        );
        Ok(())
    }

    #[tokio::test]
    async fn events_after_reconnect_are_ordered() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let request = launch(profile)?;
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(request.clone()).await?;
        drop(client);
        let store = Store::open(&root.path().join("runs.sqlite")).await?;
        store.apply(run, 1, RunEvent::Pause).await?;
        assert!(store.expire_leases().await?.is_empty());
        child.kill().await?;
        let mut restarted = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        assert_eq!(client.submit(request).await?, run);
        assert!(store.expire_leases().await?.is_empty());
        store.apply(run, 2, RunEvent::Resume).await?;
        assert_eq!(store.expire_leases().await?.len(), 1);
        assert_eq!(
            client.events(run, 1).await?,
            [RunEvent::Pause, RunEvent::Resume]
        );
        assert!(client.events(run, 3).await?.is_empty());
        restarted.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn unauthenticated_clients_denied() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(launch(profile)?).await?;
        let other = Coordinator::new(root.path(), Uuid::new_v4())?;
        assert!(other.events(run, 0).await.is_err());
        assert!(other.submit(launch(profile)?).await.is_err());
        std::fs::write(root.path().join("token"), Uuid::new_v4().as_bytes())?;
        assert_eq!(
            client
                .events(run, 0)
                .await
                .expect_err("invalid token")
                .downcast_ref(),
            Some(&CoordinatorError::Denied)
        );
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn secrets_and_wrong_profile_references_do_not_reach_disk() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let client = Coordinator::new(root.path(), profile)?;
        for value in [
            serde_json::json!({"nested":[{"apiKey":"example"}]}),
            serde_json::json!({"auth":"example"}),
            serde_json::json!({"prompt":"Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}),
            serde_json::json!({"secret_ref":{"profile":profile,"id":Uuid::new_v4(),"value":"example"}}),
            serde_json::json!({"secret_ref":{"profile":Uuid::new_v4(),"id":Uuid::new_v4()}}),
        ] {
            let mut request = launch(profile)?;
            request
                .revision
                .nodes
                .first_mut()
                .expect("fixture")
                .configuration = value;
            assert_eq!(
                client
                    .submit(request.clone())
                    .await
                    .expect_err("credentials")
                    .downcast_ref(),
                Some(&CoordinatorError::Denied)
            );
            assert!(client.pinned_owner(request.key).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn oversized_or_incompatible_frames_cannot_mutate_store() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(launch(profile)?).await?;
        let token = std::fs::read(root.path().join("token"))?;
        for version in [2, 1] {
            let mut stream = UnixStream::connect(root.path().join("ipc")).await?;
            stream.write_u16(version).await?;
            stream.write_all(&token).await?;
            stream.write_all(profile.as_bytes()).await?;
            if version == 2 {
                assert_eq!(stream.read_u8().await?, 1);
            } else {
                assert_eq!(stream.read_u8().await?, 0);
                stream.write_u32(u32::MAX).await?;
                assert!(stream.read_u8().await.is_err());
            }
        }
        assert_eq!(client.events(run, 0).await?, [RunEvent::Start]);
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn missing_and_incompatible_helpers_are_reported() -> Result<()> {
        let root = private_root()?;
        for helper in ["/nonexistent/workflow", "/bin/echo"] {
            assert!(
                Coordinator::launch(root.path(), Uuid::new_v4(), Path::new(helper))
                    .await
                    .is_err()
            );
        }
        Ok(())
    }
}
