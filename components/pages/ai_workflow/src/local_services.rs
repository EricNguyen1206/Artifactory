use agent_harness::CancellationToken;
use anyhow::{Result, ensure};
use db_client::connection::{self, ConnectionConfig};
use std::{path::Path, time::Duration};
use uuid::Uuid;
use workflow_core::NodeKind;
use workflow_runtime::{
    Coordinator,
    artifacts::Scope,
    worker::{Grant, WorkerError},
};

pub struct ConnectionApproval {
    scope: Scope,
    selected: ConnectionConfig,
}

pub fn approve_connection(
    scope: Scope,
    selected: ConnectionConfig,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> gpui::Task<Option<ConnectionApproval>> {
    let detail = format!(
        "Connection {} ({})\nProfile {}\nWorkspace {}",
        selected.name, selected.id, scope.profile, scope.workspace
    );
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        "Allow this saved connection for one workflow query?",
        Some(&detail),
        &["Cancel", "Allow"],
        cx,
    );
    window.spawn(cx, async move |_| {
        matches!(answer.await, Ok(1)).then_some(ConnectionApproval { scope, selected })
    })
}

fn present_diff(diff: String, window: &mut gpui::Window, cx: &mut gpui::App) -> gpui::Task<bool> {
    let answer = window.prompt(
        gpui::PromptLevel::Info,
        "Review proposed workspace changes",
        Some(&diff),
        &["Cancel", "Approve"],
        cx,
    );
    window.spawn(cx, async move |_| matches!(answer.await, Ok(1)))
}

/// Return only the verified artifact the user approved. The checkout stays unchanged.
pub fn review_diff(
    client: Coordinator,
    scope: Scope,
    artifact_id: Uuid,
    limit: u64,
    window: &gpui::Window,
    cx: &gpui::App,
) -> gpui::Task<Result<Option<workflow_runtime::artifacts::ArtifactRef>>> {
    let load = gpui_tokio::Tokio::spawn_result(cx, async move {
        let artifacts = client.artifacts(scope)?;
        let artifact = artifacts.lookup(artifact_id).await?;
        ensure!(artifact.media_type == "text/x-diff", WorkerError::Denied);
        let text = String::from_utf8(artifacts.read(&artifact, limit).await?)
            .map_err(|_| WorkerError::Failed)?;
        ensure!(
            !text.is_empty() && !text.contains('\0'),
            WorkerError::Denied
        );
        Ok((artifact, text))
    });
    window.spawn(cx, async move |cx| {
        let (artifact, diff) = load.await?;
        let approved = cx
            .update(|window, cx| present_diff(diff, window, cx))?
            .await;
        Ok(approved.then_some(artifact))
    })
}

fn authorize(
    scope: Scope,
    grant: &Grant,
    approval: &ConnectionApproval,
    path: &Path,
) -> Result<(String, usize)> {
    let selected = &approval.selected;
    ensure!(
        approval.scope == scope
            && grant.scope == scope
            && grant.endpoint == Some(selected.id)
            && grant.credential.is_none_or(|id| id == selected.id),
        WorkerError::Denied
    );
    let NodeKind::DbQuery {
        connection_name,
        query,
        max_rows,
    } = serde_json::from_value(grant.node.configuration.clone())
        .map_err(|_| WorkerError::Denied)?
    else {
        return Err(WorkerError::Denied.into());
    };
    // Only the exact saved connection and SQL reviewed in Wu can reach the driver.
    ensure!(
        connection_name == selected.name && max_rows > 0 && !query.contains("{{"),
        WorkerError::Denied
    );
    let saved = connection::load_connections(path).map_err(|_| WorkerError::WaitingForHost)?;
    ensure!(
        saved.iter().find(|entry| entry.id == selected.id) == Some(selected),
        WorkerError::Denied
    );
    Ok((query, max_rows))
}

/// Run on Wu's Tokio executor with the profile, workspace and saved connection selected by the user.
pub async fn dispatch_saved_query(
    client: &Coordinator,
    scope: Scope,
    grant: &Grant,
    attempt: Uuid,
    approval: ConnectionApproval,
    duration: Duration,
    cancel: CancellationToken,
) -> Result<()> {
    let (query, max_rows) = authorize(
        scope,
        grant,
        &approval,
        &connection::default_connections_path(),
    )?;
    let artifacts = client.artifacts(scope)?;
    let host = Box::pin(async move {
        let driver = db_client::drivers::connect(&approval.selected)
            .await
            .map_err(|_| WorkerError::Failed)?;
        let execution = driver.execute(&query, max_rows).await;
        driver
            .disconnect()
            .await
            .map_err(|_| WorkerError::Uncertain)?;
        let execution = execution.map_err(|_| WorkerError::Uncertain)?;
        let output = db_client::export::format_as_json(&execution.result)
            .map_err(|_| WorkerError::Uncertain)?;
        artifacts
            .write(output.as_bytes(), "application/json", grant.quota)
            .await
    });
    client
        .dispatch_trusted(grant, attempt, duration, cancel, Some(host))
        .await
}

#[cfg(test)]
mod worker_scope {
    use super::*;
    use db_client::connection::{DatabaseKind, save_connections};
    use uuid::Uuid;
    use workflow_core::WorkflowGraph;

    #[gpui::test]
    async fn review_diff_requires_explicit_approval(cx: &mut gpui::TestAppContext) {
        let window = cx.add_empty_window();
        for answer in ["Cancel", "Approve"] {
            let task =
                window.update(|window, cx| present_diff("+proposed change".into(), window, cx));
            window.run_until_parked();
            let (_, detail) = window.pending_prompt().expect("visible diff");
            assert!(detail.contains("+proposed change"));
            window.simulate_prompt_answer(answer);
            assert_eq!(task.await, answer == "Approve");
        }
    }

    #[gpui::test]
    async fn saved_connection_approval_shows_scope_and_requires_consent(
        cx: &mut gpui::TestAppContext,
    ) {
        let window = cx.add_empty_window();
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let selected = ConnectionConfig::new("saved", DatabaseKind::Postgres);
        for answer in ["Cancel", "Allow"] {
            let task =
                window.update(|window, cx| approve_connection(scope, selected.clone(), window, cx));
            window.run_until_parked();
            let (_, detail) = window.pending_prompt().expect("connection approval");
            for id in [selected.id, scope.profile, scope.workspace] {
                assert!(detail.contains(&id.to_string()));
            }
            window.simulate_prompt_answer(answer);
            assert_eq!(task.await.is_some(), answer == "Allow");
        }
    }

    #[test]
    fn query_requires_the_approved_profile_and_exact_saved_connection() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("connections.json");
        let scope = Scope {
            profile: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
        };
        let selected = ConnectionConfig::new("saved", DatabaseKind::Postgres);
        let mut node = WorkflowGraph::template_agents_skill_loop()
            .to_v2(scope.profile)?
            .nodes
            .remove(0);
        node.node_type = "db_query".into();
        node.configuration = serde_json::json!({"type":"db_query","connection_name":"saved","query":"SELECT 1","max_rows":1});
        let mut grant = Grant {
            trust: workflow_runtime::worker::Trust::Trusted,
            scope,
            root: root.path().to_owned(),
            node,
            run: Uuid::new_v4(),
            worker: Uuid::new_v4(),
            endpoint: Some(selected.id),
            credential: None,
            quota: 4096,
            id: Uuid::new_v4(),
        };
        save_connections(&path, std::slice::from_ref(&selected))?;
        let approval = ConnectionApproval {
            scope,
            selected: selected.clone(),
        };
        let check = |grant: &Grant| authorize(scope, grant, &approval, &path);
        check(&grant)?;
        grant.scope.profile = Uuid::new_v4();
        assert!(check(&grant).is_err());
        assert!(authorize(grant.scope, &grant, &approval, &path).is_err());
        grant.scope = scope;
        let mut changed = selected.clone();
        changed.host = "elsewhere".into();
        save_connections(&path, &[changed])?;
        assert!(check(&grant).is_err());
        Ok(())
    }
}
