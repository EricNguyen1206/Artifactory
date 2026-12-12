use gpui::{AppContext as _, AsyncWindowContext, Context, PromptButton, PromptLevel, SharedString};
use i18n::t;
use install_cli::CliInstallUi;
use release_channel::ReleaseChannel;
use std::path::Path;
use workspace::{
    Toast, Workspace,
    notifications::{NotificationId, simple_message_notification::MessageNotification},
};

const CANT_INSTALL_DOCS_URL: &str =
    "https://github.com/dstrml/wu/blob/main/docs/INSTALL.md#command-line";

pub struct CliInstallation;

impl CliInstallUi for CliInstallation {
    fn show_warning(cx: &mut AsyncWindowContext) {
        let prompt = cx.prompt(
            PromptLevel::Warning,
            &t!("CLI should already be installed"),
            Some(&t!(
                "If you installed Wu from our official release add ~/.local/bin to your PATH.\n\nIf you installed Wu from a different source like your package manager, then you may need to create an alias/symlink manually.\n\nDepending on your package manager, the CLI might be named zeditor, zedit, zed-editor or something else."
            )),
            &[PromptButton::ok(t!("OK"))],
        );
        cx.background_spawn(prompt).detach();
    }

    fn show_failure(id: NotificationId, workspace: &mut Workspace, cx: &mut Context<Workspace>) {
        workspace.show_notification(id, cx, |cx| {
            cx.new(|cx| {
                MessageNotification::new(t!("You can add `wu` to your PATH manually."), cx)
                    .with_title(t!("Couldn't install the Wu CLI"))
                    .more_info_message(t!("Show me how"))
                    .more_info_url(CANT_INSTALL_DOCS_URL)
            })
        });
    }

    fn show_success(
        id: NotificationId,
        path: &Path,
        workspace: &mut Workspace,
        cx: &mut Context<Workspace>,
    ) {
        workspace.show_toast(
            Toast::new(
                id,
                t!(
                    "Installed `wu` to {path}. You can launch {app} from your terminal.",
                    path = path.to_string_lossy(),
                    app = ReleaseChannel::global(cx).display_name()
                )
                .to_string(),
            ),
            cx,
        )
    }

    fn error_title() -> SharedString {
        t!("Cannot install the Wu CLI")
    }
}
