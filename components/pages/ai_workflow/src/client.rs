use anyhow::{Context, Result};
use uuid::Uuid;
pub use workflow_runtime::{Coordinator, CoordinatorError, Launch};

/// Call from Wu's Tokio executor. Keep the returned client scoped to the active profile.
pub async fn connect_local(profile: Uuid) -> Result<Coordinator> {
    let helper = std::env::current_exe()
        .context("Cannot locate Wu executable")?
        .with_file_name("wu-workflow");
    let state = paths::state_dir();
    tokio::fs::create_dir_all(state)
        .await
        .context("Cannot create workflow state directory")?;
    Coordinator::launch(&state.join("workflows"), profile, &helper).await
}
