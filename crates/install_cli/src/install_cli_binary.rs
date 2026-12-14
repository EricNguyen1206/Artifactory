use super::register_wu_scheme;
use anyhow::Result;
use gpui::{AsyncApp, AsyncWindowContext, Context, SharedString, Window, actions};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use util::ResultExt;
use workspace::Workspace;
use workspace::notifications::{DetachAndPromptErr, NotificationId};

actions!(
    cli,
    [
        /// Installs the Wu CLI tool to the system PATH.
        InstallCliBinary,
    ]
);

pub trait CliInstallUi {
    fn show_warning(cx: &mut AsyncWindowContext);
    fn show_failure(id: NotificationId, workspace: &mut Workspace, cx: &mut Context<Workspace>);
    fn show_success(
        id: NotificationId,
        path: &Path,
        workspace: &mut Workspace,
        cx: &mut Context<Workspace>,
    );
    fn error_title() -> SharedString;
}

/// Attempts to install the CLI symlink. Returns the installed path on success,
/// or `None` if the user dismissed the macOS administrator authentication
/// prompt. Returns an error if the install could not be completed, most
/// commonly because the user is not an admin.
async fn install_script(cx: &AsyncApp) -> Result<Option<PathBuf>> {
    let cli_path = cx.update(|cx| cx.path_for_auxiliary_executable("cli"))?;
    let link_path = Path::new("/usr/local/bin/wu");
    let bin_dir_path = link_path.parent().unwrap();

    // Don't re-create symlink if it points to the same CLI binary.
    if smol::fs::read_link(link_path).await.ok().as_ref() == Some(&cli_path) {
        return Ok(Some(link_path.into()));
    }

    // If the symlink is not there or is outdated, first try replacing it
    // without escalating.
    smol::fs::remove_file(link_path).await.log_err();
    if smol::fs::unix::symlink(&cli_path, link_path)
        .await
        .log_err()
        .is_some()
    {
        return Ok(Some(link_path.into()));
    }

    // The symlink could not be created without escalating, so use osascript
    // with admin privileges to create it.
    let output = smol::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            &format!(
                "do shell script \" \
                    mkdir -p \'{}\' && \
                    ln -sf \'{}\' \'{}\' \
                \" with administrator privileges",
                bin_dir_path.to_string_lossy(),
                cli_path.to_string_lossy(),
                link_path.to_string_lossy(),
            ),
        ])
        .output()
        .await?;

    if output.status.success() {
        return Ok(Some(link_path.into()));
    }

    install_failure(&output.stderr)
}

fn install_failure(stderr: &[u8]) -> Result<Option<PathBuf>> {
    // osascript reports "User canceled." (error -128) when the administrator
    // prompt is dismissed. Treat that as a cancellation rather than a failure
    // so we don't show an error the user already chose to avoid.
    let stderr = String::from_utf8_lossy(stderr);
    if stderr.contains("User canceled") || stderr.contains("-128") {
        return Ok(None);
    }

    // The privileged write failed, most commonly because the user is not an
    // admin.
    anyhow::bail!("error running osascript: {}", stderr.trim());
}

pub fn install_cli_binary<Ui: CliInstallUi + 'static>(
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.spawn_in(window, async move |workspace, cx| {
        if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            Ui::show_warning(cx);
            return Ok(());
        }
        let path = match install_script(cx.deref()).await {
            Ok(Some(path)) => path,
            // The user dismissed the administrator prompt; nothing to do.
            Ok(None) => return Ok(()),
            Err(error) => {
                log::error!("failed to install wu CLI: {error:#}");
                workspace.update(cx, |workspace, cx| {
                    struct CliInstallFailed;

                    Ui::show_failure(NotificationId::unique::<CliInstallFailed>(), workspace, cx);
                })?;
                return Ok(());
            }
        };

        workspace.update_in(cx, |workspace, _, cx| {
            struct InstalledZedCli;

            Ui::show_success(
                NotificationId::unique::<InstalledZedCli>(),
                &path,
                workspace,
                cx,
            )
        })?;
        register_wu_scheme(cx).await.log_err();
        Ok(())
    })
    .detach_and_prompt_err(&Ui::error_title(), window, cx, |_, _, _| None);
}

#[test]
fn cancelled_install_is_distinct_from_a_permission_failure() -> Result<()> {
    assert_eq!(install_failure(b"User canceled.")?, None);
    assert_eq!(install_failure(b"execution error: (-128)")?, None);
    let error = install_failure(b"Permission denied\n").expect_err("failed install");
    let message = "error running osascript: Permission denied";
    assert_eq!(error.to_string(), message);
    Ok(())
}
