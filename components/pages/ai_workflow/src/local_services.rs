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

fn authorize(
    scope: Scope,
    grant: &Grant,
    selected: &ConnectionConfig,
    path: &Path,
) -> Result<(String, usize)> {
    ensure!(
        grant.scope == scope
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
    selected: ConnectionConfig,
    duration: Duration,
    cancel: CancellationToken,
) -> Result<()> {
    let (query, max_rows) = authorize(
        scope,
        grant,
        &selected,
        &connection::default_connections_path(),
    )?;
    let artifacts = client.artifacts(scope)?;
    let host = Box::pin(async move {
        let driver = db_client::drivers::connect(&selected)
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
        let check = |grant: &Grant| authorize(scope, grant, &selected, &path);
        check(&grant)?;
        grant.scope.profile = Uuid::new_v4();
        assert!(check(&grant).is_err());
        grant.scope = scope;
        let mut changed = selected.clone();
        changed.host = "elsewhere".into();
        save_connections(&path, &[changed])?;
        assert!(check(&grant).is_err());
        Ok(())
    }
}
