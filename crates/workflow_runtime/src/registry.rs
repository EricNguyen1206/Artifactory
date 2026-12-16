use crate::worker::WorkerError;
use anyhow::Result;
use uuid::Uuid;

#[cfg(target_os = "macos")]
pub(crate) async fn store(service: String, endpoint: Uuid, bytes: Vec<u8>) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        security_framework::passwords::set_generic_password(&service, &endpoint.to_string(), &bytes)
            .map_err(|_| WorkerError::Denied.into())
    })
    .await?
}

#[cfg(target_os = "macos")]
pub(crate) async fn load(service: String, endpoint: Uuid) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        security_framework::passwords::get_generic_password(&service, &endpoint.to_string())
            .map_err(|_| WorkerError::Denied.into())
    })
    .await?
}

#[cfg(target_os = "linux")]
async fn unlocked_collection() -> Result<oo7::dbus::Collection> {
    use oo7::dbus::Service;
    // A headless daemon must never prompt, create a keyring or downgrade to plaintext.
    let connection = Service::encrypted()
        .await
        .map_err(|_| WorkerError::Denied)?;
    let collection = connection
        .with_alias(Service::DEFAULT_COLLECTION)
        .await
        .map_err(|_| WorkerError::Denied)?
        .ok_or(WorkerError::Denied)?;
    anyhow::ensure!(
        !collection
            .is_locked()
            .await
            .map_err(|_| WorkerError::Denied)?,
        WorkerError::Denied
    );
    Ok(collection)
}

#[cfg(target_os = "linux")]
pub(crate) async fn store(service: String, endpoint: Uuid, bytes: Vec<u8>) -> Result<()> {
    let attributes = [("service", service), ("endpoint", endpoint.to_string())];
    unlocked_collection()
        .await?
        .create_item("Wu Workflow", &attributes, bytes, false, None)
        .await
        .map_err(|_| WorkerError::Denied)?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) async fn load(service: String, endpoint: Uuid) -> Result<Vec<u8>> {
    let attributes = [("service", service), ("endpoint", endpoint.to_string())];
    let items = unlocked_collection()
        .await?
        .search_items(&attributes)
        .await
        .map_err(|_| WorkerError::Denied)?;
    let [item] = items.as_slice() else {
        return Err(WorkerError::Denied.into());
    };
    let secret = item.secret().await.map_err(|_| WorkerError::Denied)?;
    Ok(secret.to_vec())
}

#[cfg(target_os = "macos")]
pub(crate) async fn delete(service: String, endpoint: Uuid) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        security_framework::passwords::delete_generic_password(&service, &endpoint.to_string())
            .map_err(|_| WorkerError::Denied.into())
    })
    .await?
}

#[cfg(target_os = "linux")]
pub(crate) async fn delete(service: String, endpoint: Uuid) -> Result<()> {
    let attributes = [("service", service), ("endpoint", endpoint.to_string())];
    let items = unlocked_collection()
        .await?
        .search_items(&attributes)
        .await
        .map_err(|_| WorkerError::Denied)?;
    for item in items {
        item.delete(None).await.map_err(|_| WorkerError::Denied)?;
    }
    Ok(())
}
