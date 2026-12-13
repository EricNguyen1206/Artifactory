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
    async fn builder_canvas_stop_fences_dispatch_and_checks_profile() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let run = client.submit(launch(profile)?).await?;
        assert!(
            Coordinator::new(root.path(), Uuid::new_v4())?
                .cancel(run)
                .await
                .is_err()
        );
        assert_eq!(client.pending(run).await?.len(), 1);
        assert_eq!(client.status(run).await?, None);
        client.cancel(run).await?;
        client.cancel(run).await?;
        assert!(client.pending(run).await?.is_empty());
        assert_eq!(
            client.status(run).await?,
            Some(workflow_core::RunStatus::Canceled)
        );
        assert_eq!(
            client.events(run, 0).await?,
            vec![RunEvent::Start, RunEvent::Cancel]
        );
        child.kill().await?;
        Ok(())
    }

    async fn raw_submit(
        root: &Path,
        profile: Uuid,
        request: &Launch,
    ) -> Result<tokio::net::UnixStream> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        let mut stream = UnixStream::connect(root.join("ipc")).await?;
        stream.write_u16(1).await?;
        stream
            .write_all(&std::fs::read(root.join("token"))?)
            .await?;
        stream.write_all(profile.as_bytes()).await?;
        assert_eq!(stream.read_u8().await?, 0);
        let payload = serde_json::to_vec(&serde_json::json!({"Submit":request}))?;
        stream.write_u32(u32::try_from(payload.len())?).await?;
        stream.write_all(&payload).await?;
        Ok(stream)
    }

    #[tokio::test]
    async fn allowed_configuration_and_credential_boundaries() -> Result<()> {
        use tokio::io::AsyncReadExt;
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let mut good = launch(profile)?;
        let skill = good.revision.nodes.last_mut().expect("fixture");
        skill.configuration["max_tokens"] = serde_json::json!(1024);
        skill.configuration["secret_ref"] =
            serde_json::json!({"profile":profile,"id":Uuid::new_v4()});
        client.submit(good).await?;
        for (name, value) in [
            ("headers", serde_json::json!({"X-Auth":"Basic example"})),
            ("unknown", serde_json::json!("arbitrary")),
            ("max_tokens", serde_json::json!("invalid")),
            (
                "secret_ref",
                serde_json::json!({"profile":Uuid::new_v4(),"id":Uuid::new_v4()}),
            ),
            ("prompt", serde_json::json!({"value":"object"})),
            ("type", serde_json::json!("db_query")),
        ] {
            let mut request = launch(profile)?;
            request
                .revision
                .nodes
                .last_mut()
                .expect("fixture")
                .configuration[name] = value;
            assert!(client.submit(request.clone()).await.is_err(), "{name}");
            assert!(client.pinned_owner(request.key).await.is_err());
            let mut stream = raw_submit(root.path(), profile, &request).await?;
            let mut bytes = vec![0; usize::try_from(stream.read_u32().await?)?];
            stream.read_exact(&mut bytes).await?;
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes)?,
                serde_json::json!({"Err":"Denied"})
            );
        }
        let store = Store::open(&root.path().join("runs.sqlite")).await?;
        assert_eq!(store.expire_leases().await?.len(), 1);
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn cold_launch_survives_client_close() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = private_root()?;
        let helper = root.path().join("helper");
        std::os::unix::fs::symlink(HELPER, root.path().join("binary"))?;
        std::fs::write(
            &helper,
            r#"#!/bin/sh
binary="$(dirname "$0")/binary"
if [ "$1" = "--protocol-version" ]; then exec "$binary" "$@"; fi
"$binary" "$@" &
child=$!
while [ -d "$2" ] && [ ! -e "$2/stop" ]; do sleep 0.05; done
kill "$child"
wait "$child"
if [ -d "$2" ]; then touch "$2/stopped"; fi
"#,
        )?;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700))?;
        let profile = Uuid::new_v4();
        let client = Coordinator::launch(root.path(), profile, &helper).await?;
        let run = client.submit(launch(profile)?).await?;
        drop(client);
        let second = Coordinator::new(root.path(), profile)?;
        assert_eq!(second.events(run, 0).await?, [RunEvent::Start]);
        std::fs::write(root.path().join("stop"), "")?;
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !root.path().join("stopped").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(())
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
        use tokio::io::AsyncReadExt;
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let mut request = launch(profile)?;
        request
            .revision
            .nodes
            .last_mut()
            .expect("fixture")
            .configuration["secret_ref"] =
            serde_json::json!({"profile":profile,"id":Uuid::new_v4()});
        let first = client.submit(request.clone()).await?;
        request.key = Uuid::new_v4();
        let mut stream = raw_submit(root.path(), profile, &request).await?;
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
    async fn invalid_bindings_never_pin_or_connect() -> Result<()> {
        use workflow_core::Binding;
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let client = Coordinator::new(root.path(), profile)?;
        let listener = std::os::unix::net::UnixListener::bind(root.path().join("ipc"))?;
        listener.set_nonblocking(true)?;
        for (binding, expected) in [
            (
                Binding::Static(serde_json::json!({"password":"example"})),
                CoordinatorError::Denied,
            ),
            (
                Binding::Static(serde_json::json!([{"headers":{"X-Auth":"Basic example"}}])),
                CoordinatorError::Denied,
            ),
            (Binding::Task, CoordinatorError::Invalid),
        ] {
            let mut request = launch(profile)?;
            request
                .revision
                .nodes
                .first_mut()
                .expect("fixture")
                .bindings
                .insert("in".into(), binding);
            let key = request.key;
            let failure = client.submit(request).await.expect_err("invalid binding");
            assert!(!root.path().join(key.to_string()).try_exists()?);
            assert_eq!(
                listener.accept().expect_err("no IPC").kind(),
                std::io::ErrorKind::WouldBlock
            );
            assert_eq!(failure.downcast_ref(), Some(&expected));
        }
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
    #[tokio::test]
    async fn bun_isolation_native_graph_starts_without_bun() -> Result<()> {
        let root = private_root()?;
        let profile = Uuid::new_v4();
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), profile)?;
        let request = launch(profile)?;
        let run = client.submit(request.clone()).await?;
        assert_eq!(client.pending(run).await?.len(), 1);
        let mut request = request;
        request.key = Uuid::new_v4();
        let node = request.revision.nodes.last_mut().expect("agent");
        node.node_type = "bun".into();
        node.configuration = serde_json::json!({"type":"bun","shape":"action"});
        let mut modified = request.clone();
        modified
            .revision
            .nodes
            .last_mut()
            .expect("bun")
            .configuration["module"] = "../unsafe.ts".into();
        assert!(client.submit(modified).await.is_err());
        let run = client.submit(request).await?;
        assert_eq!(client.pending(run).await?.len(), 1);
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires local Docker and the pinned Bun image"]
    async fn bun_isolation_real_normalized_output_matches_schema() -> Result<()> {
        use agent_harness::CancellationToken;
        use workflow_runtime::{
            artifacts::Scope,
            worker::{Grant, Trust, WorkerError},
        };
        let root = private_root()?;
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), scope.profile)?;
        let mut request = launch(scope.profile)?;
        request.revision.workspace = Some(scope.workspace);
        let file = request.revision.nodes.first().expect("file").clone();
        let normalize = request.revision.nodes.last_mut().expect("agent");
        normalize.node_type = "bun".into();
        normalize.configuration = serde_json::json!({"type":"bun","shape":"action"});
        let normalize = normalize.clone();
        let run = client.submit(request).await?;
        let project = tempfile::tempdir()?;
        std::fs::write(project.path().join("AGENTS.md"), "  hello  \n world  ")?;
        let mut grant = Grant {
            trust: Trust::Trusted,
            id: Uuid::new_v4(),
            worker: client.local_worker_id(),
            root: project.path().to_owned(),
            run,
            scope,
            node: file,
            endpoint: None,
            credential: None,
            quota: 4096,
        };
        let duration = std::time::Duration::from_secs(20);
        let attempt = client.pending(run).await?.first().expect("file").id;
        client
            .dispatch_trusted(&grant, attempt, duration, CancellationToken::new(), None)
            .await?;
        grant.node = normalize;
        grant.id = Uuid::new_v4();
        let attempt = client.pending(run).await?.first().expect("bun").id;
        let denied = client
            .dispatch_trusted(&grant, attempt, duration, CancellationToken::new(), None)
            .await
            .expect_err("isolation required");
        assert_eq!(denied.downcast_ref(), Some(&WorkerError::Denied));
        grant.trust = Trust::RequiresIsolation;
        client
            .dispatch_trusted(&grant, attempt, duration, CancellationToken::new(), None)
            .await?;
        let events = client.events(run, 0).await?;
        let Some(RunEvent::Succeeded { outputs, .. }) = events.last() else {
            anyhow::bail!("missing success")
        };
        let [output] = outputs.as_slice() else {
            anyhow::bail!("expected one output")
        };
        assert_eq!(output.port, "output");
        let artifacts = client.artifacts(scope)?;
        let artifact = artifacts.lookup(output.id).await?;
        assert_eq!(artifact.media_type, "text/plain");
        assert_eq!(artifacts.read(&artifact, 4096).await?, b"hello world");
        child.kill().await?;
        Ok(())
    }

    #[tokio::test]
    async fn worker_scope_daemon_dispatch_and_saved_host() -> Result<()> {
        use agent_harness::CancellationToken;
        use std::time::Duration;
        use workflow_runtime::{
            artifacts::Scope,
            worker::{Grant, WorkerError},
        };
        let root = private_root()?;
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let mut child = start(root.path())?;
        let client = Coordinator::new(root.path(), scope.profile)?;
        let mut launch = launch(scope.profile)?;
        launch.revision.workspace = Some(scope.workspace);
        let file = launch.revision.nodes.first().expect("file").clone();
        let mut unsupported = launch.clone();
        unsupported.key = Uuid::new_v4();
        unsupported.revision.edges.clear();
        let mut agent = unsupported.revision.nodes.pop().expect("agent");
        agent.configuration["harness"] = serde_json::to_value(agent_harness::HarnessId::Codex)?;
        unsupported.revision.nodes = vec![agent.clone()];
        let db = launch.revision.nodes.last_mut().expect("agent");
        db.configuration = serde_json::json!({"type":"db_query","connection_name":"selected","query":"SELECT 1","max_rows":1});
        db.node_type = "db_query".into();
        let db = db.clone();
        let mut canceled = launch.clone();
        canceled.key = Uuid::new_v4();
        canceled.revision.nodes = vec![db.clone()];
        canceled.revision.edges.clear();
        let run = client.submit(launch).await?;
        let project = tempfile::tempdir()?;
        std::fs::write(project.path().join("AGENTS.md"), "local data")?;
        let mut grant = Grant {
            trust: workflow_runtime::worker::Trust::Trusted,
            id: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            root: project.path().to_owned(),
            run,
            scope,
            node: file,
            endpoint: None,
            credential: None,
            quota: 4096,
        };
        let attempt = client.pending(run).await?.first().expect("ready").id;
        let duration = Duration::from_secs(5);
        let cancel = CancellationToken::new();
        let mismatched = client
            .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
            .await
            .expect_err("unknown worker");
        assert_eq!(mismatched.downcast_ref(), Some(&WorkerError::Denied));
        grant.worker = client.local_worker_id();
        let unsupported_run = client.submit(unsupported).await?;
        let pending = client.pending(unsupported_run).await?;
        let unsupported_grant = Grant {
            id: Uuid::new_v4(),
            run: unsupported_run,
            endpoint: Some(Uuid::new_v4()),
            credential: Some(Uuid::new_v4()),
            node: agent,
            ..grant.clone()
        };
        let error = client
            .dispatch_trusted(
                &unsupported_grant,
                pending.first().expect("agent").id,
                duration,
                cancel.clone(),
                None,
            )
            .await
            .expect_err("unsupported provider");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert_eq!(client.pending(unsupported_run).await?, pending);
        grant.trust = workflow_runtime::worker::Trust::RequiresIsolation;
        let error = client
            .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
            .await
            .expect_err("untrusted");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::Denied));
        assert_eq!(client.pending(run).await?.len(), 1);
        grant.trust = workflow_runtime::worker::Trust::Trusted;
        let sibling = Coordinator::new(root.path(), Uuid::new_v4())?;
        assert!(sibling.pending(run).await.is_err());
        assert!(
            sibling
                .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
                .await
                .is_err()
        );
        client
            .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
            .await?;
        assert!(
            client
                .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
                .await
                .is_err()
        );
        grant.id = Uuid::new_v4();
        grant.node = db;
        grant.endpoint = Some(Uuid::new_v4());
        let attempt = client.pending(run).await?.first().expect("query").id;
        let error = client
            .dispatch_trusted(&grant, attempt, duration, cancel.clone(), None)
            .await
            .expect_err("waiting");
        assert_eq!(error.downcast_ref(), Some(&WorkerError::WaitingForHost));
        let artifacts = client.artifacts(scope)?;
        let host = Box::pin(async { artifacts.write(&b"[1]"[..], "application/json", 4096).await });
        client
            .dispatch_trusted(&grant, attempt, duration, cancel, Some(host))
            .await?;
        let events = client.events(run, 0).await?;
        assert_eq!(events.len(), 3);
        let Some(RunEvent::Succeeded { outputs, .. }) = events.last() else {
            anyhow::bail!("no success")
        };
        let output = artifacts
            .lookup(outputs.first().expect("artifact").id)
            .await?;
        assert_eq!(artifacts.read(&output, 4096).await?, b"[1]");

        grant.run = client.submit(canceled).await?;
        grant.id = Uuid::new_v4();
        let attempt = client.pending(grant.run).await?.first().expect("query").id;
        let cancel = CancellationToken::new();
        let host = Box::pin(async {
            cancel.cancel();
            std::future::pending().await
        });
        let result = client
            .dispatch_trusted(&grant, attempt, duration, cancel.clone(), Some(host))
            .await;
        assert_eq!(
            result.expect_err("revoked").downcast_ref(),
            Some(&WorkerError::Canceled)
        );
        assert!(client.pending(grant.run).await?.is_empty());
        assert_eq!(client.events(grant.run, 0).await?, vec![RunEvent::Start]);
        child.kill().await?;
        Ok(())
    }
}
