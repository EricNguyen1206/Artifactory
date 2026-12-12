use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use gpui::{App, AsyncWindowContext, WeakEntity};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use util::ResultExt;
use util::command::new_command;
use workspace::MultiWorkspace;
use wu_shell::move_to_applications::{InstallingZedModal, confirm_move, move_error};

const DONT_ASK_AGAIN_KEY: &str = "move_to_applications_dont_ask_again";
static PROMPTED_THIS_SESSION: AtomicBool = AtomicBool::new(false);

pub fn init(cx: &mut App) {
    let kvp = KeyValueStore::global(cx);
    if matches!(kvp.read_kvp(DONT_ASK_AGAIN_KEY), Ok(Some(value)) if value == "true") {
        return;
    }

    let Some(request) = MoveToApplicationsRequest::new(cx).log_err().flatten() else {
        return;
    };

    cx.observe_new(move |_workspace: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };

        if PROMPTED_THIS_SESSION.swap(true, Ordering::AcqRel) {
            return;
        }

        let request = request.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            request.prompt(workspace, cx).await.log_err();
        })
        .detach();
    })
    .detach();
}

#[derive(Clone)]
struct MoveToApplicationsRequest {
    app_path: PathBuf,
}

impl MoveToApplicationsRequest {
    fn new(cx: &App) -> Result<Option<Self>> {
        let app_path = match cx.app_path() {
            Ok(app_path) => app_path,
            Err(_) => return Ok(None),
        };

        if !should_offer_to_move(&app_path) {
            return Ok(None);
        }

        Ok(Some(Self { app_path }))
    }

    async fn prompt(
        self,
        workspace: WeakEntity<MultiWorkspace>,
        cx: &mut AsyncWindowContext,
    ) -> Result<()> {
        let response = confirm_move(cx).await?;
        match response {
            0 => {
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace
                            .toggle_modal(window, cx, |_window, cx| InstallingZedModal::new(cx));
                    })
                    .ok();
                let result = move_to_applications(&self.app_path, cx).await;
                if !matches!(result, Ok(true)) {
                    workspace
                        .update_in(cx, |workspace, _window, cx| {
                            if let Some(modal) = workspace.active_modal::<InstallingZedModal>(cx) {
                                modal.update(cx, |modal, cx| modal.finished(cx));
                            }
                        })
                        .ok();
                }
                if let Err(error) = result {
                    move_error(&error, cx).await.log_err();
                }
            }
            2 => {
                let kvp = cx.update(|_window, cx| KeyValueStore::global(cx))?;
                kvp.write_kvp(DONT_ASK_AGAIN_KEY.to_string(), "true".to_string())
                    .await?;
            }
            _ => {}
        }

        Ok(())
    }
}

fn should_offer_to_move(app_path: &Path) -> bool {
    app_path.starts_with(Path::new("/Volumes"))
        || app_path.to_string_lossy().contains("/AppTranslocation/")
}

/// Returns `Ok(false)` when the user cancelled a save prompt and the app keeps
/// running from its current location.
async fn move_to_applications(app_path: &Path, cx: &mut AsyncWindowContext) -> Result<bool> {
    let destination_path = install_destination(app_path).await?;
    restart_into(destination_path, cx).await
}

async fn install_destination(app_path: &Path) -> Result<PathBuf> {
    let app_name = app_path
        .file_name()
        .context("invalid app path: missing app bundle name")?;

    let system_destination = Path::new("/Applications").join(app_name);
    if system_destination.exists() {
        copy_app_bundle(app_path, &system_destination)
            .await
            .with_context(|| {
                format!(
                    "failed to replace existing app at {}",
                    system_destination.display()
                )
            })?;
        return Ok(system_destination);
    }

    if let Some(user_destination) = user_applications_directory().map(|path| path.join(app_name))
        && user_destination.exists()
    {
        copy_app_bundle(app_path, &user_destination)
            .await
            .with_context(|| {
                format!(
                    "failed to replace existing app at {}",
                    user_destination.display()
                )
            })?;
        return Ok(user_destination);
    }

    match copy_app_bundle(app_path, &system_destination).await {
        Ok(()) => Ok(system_destination),
        Err(system_error) => {
            let user_applications_directory = user_applications_directory()
                .context("could not determine a writable Applications directory")?;
            smol::fs::create_dir_all(&user_applications_directory)
                .await
                .with_context(|| {
                    format!("failed to create {}", user_applications_directory.display())
                })?;
            let user_destination = user_applications_directory.join(app_name);
            copy_app_bundle(app_path, &user_destination)
                .await
                .with_context(|| {
                    format!(
                        "failed to copy app to {} after system Applications copy failed: {system_error:#}",
                        user_destination.display()
                    )
                })?;
            Ok(user_destination)
        }
    }
}

async fn copy_app_bundle(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .context("invalid destination path: missing parent directory")?;
    smol::fs::create_dir_all(parent)
        .await
        .with_context(|| format!("failed to create {}", parent.display()))?;

    let mut source_with_contents: OsString = source.into();
    source_with_contents.push("/");
    let mut destination_with_contents: OsString = destination.into();
    destination_with_contents.push("/");

    let mut command = new_command("rsync");
    command
        .args(["-a", "--delete"])
        .arg(&source_with_contents)
        .arg(&destination_with_contents);
    let output = command
        .output()
        .await
        .with_context(|| format!("failed to run rsync for {}", source.display()))?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy app bundle: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(())
}

async fn restart_into(app_path: PathBuf, cx: &mut AsyncWindowContext) -> Result<bool> {
    let workspace_windows = cx
        .update(|_window, cx| {
            cx.windows()
                .into_iter()
                .filter_map(|window| window.downcast::<MultiWorkspace>())
                .collect::<Vec<_>>()
        })
        .context("collecting workspace windows before restarting")?;
    workspace::restart_and_restore_workspaces(&workspace_windows, Some(app_path), cx).await
}

fn user_applications_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Applications"))
}
