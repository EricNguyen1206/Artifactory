use gpui::{
    Action, App, AppContext as _, Context, DismissEvent, Element, ParentElement, SharedString,
    Window, image_cache, retain_all,
};
use i18n::t;
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use release_channel::ReleaseChannel;
use std::sync::Arc;
use ui::prelude::*;
use util::markdown::MarkdownString;
use workspace::{
    Toast, Workspace,
    notifications::{
        NotificationId, show_app_notification, simple_message_notification::MessageNotification,
    },
};

pub fn show_keymap_file_json_error(
    notification_id: NotificationId,
    error: &anyhow::Error,
    cx: &mut App,
) {
    let message = t!(
        "JSON parse error in keymap file. Bindings not reloaded.\n\n{error}",
        error = error
    );
    show_app_notification(notification_id, cx, move |cx| {
        cx.new(|cx| {
            MessageNotification::new(message.clone(), cx)
                .primary_message(t!("Open Keymap File"))
                .primary_icon(IconName::Settings)
                .primary_on_click(|window, cx| {
                    window.dispatch_action(wu_actions::OpenKeymapFile.boxed_clone(), cx);
                    cx.emit(DismissEvent);
                })
        })
    });
}

pub fn show_keymap_file_load_error(
    notification_id: NotificationId,
    error_message: MarkdownString,
    cx: &mut App,
) {
    show_markdown_app_notification(
        notification_id,
        error_message,
        t!("Open Keymap File"),
        |window, cx| {
            window.dispatch_action(wu_actions::OpenKeymapFile.boxed_clone(), cx);
            cx.emit(DismissEvent);
        },
        cx,
    )
}

fn show_markdown_app_notification<F>(
    notification_id: NotificationId,
    message: MarkdownString,
    primary_button_message: SharedString,
    primary_button_on_click: F,
    cx: &mut App,
) where
    F: 'static + Send + Sync + Fn(&mut Window, &mut Context<MessageNotification>),
{
    let markdown = cx.new(|cx| Markdown::new(message.0.into(), None, None, cx));
    let primary_button_on_click = Arc::new(primary_button_on_click);

    show_app_notification(notification_id, cx, move |cx| {
        let markdown = markdown.clone();
        let primary_button_message = primary_button_message.clone();
        let primary_button_on_click = primary_button_on_click.clone();

        cx.new(move |cx| {
            MessageNotification::new_from_builder(cx, move |window, cx| {
                image_cache(retain_all("notification-cache"))
                    .child(div().text_ui(cx).child(MarkdownElement::new(
                        markdown.clone(),
                        MarkdownStyle::themed(MarkdownFont::Editor, window, cx),
                    )))
                    .into_any()
            })
            .primary_message(primary_button_message)
            .primary_icon(IconName::Settings)
            .primary_on_click_arc(primary_button_on_click)
        })
    })
}

pub fn scheme_registered(
    id: NotificationId,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    workspace.show_toast(
        Toast::new(
            id,
            t!(
                "wu:// links will now open in {app_name}.",
                app_name = ReleaseChannel::global(cx).display_name()
            )
            .to_string(),
        ),
        cx,
    )
}

pub fn open_log_error(
    id: NotificationId,
    path: &std::path::Path,
    error: &anyhow::Error,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    workspace.show_notification(id, cx, |cx| {
        cx.new(|cx| {
            MessageNotification::new(
                t!(
                    "Unable to access/open log file at path {path}: {error}",
                    path = path.display(),
                    error = format!("{error:#}")
                ),
                cx,
            )
        })
    });
}

pub fn no_open_folders(id: NotificationId, workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    workspace.show_notification(id, cx, |cx| {
        cx.new(|cx| MessageNotification::new(t!("This project has no folders open."), cx))
    });
}

pub fn settings_error(id: NotificationId, error: anyhow::Error, cx: &mut App) {
    show_app_notification(id, cx, move |cx| {
        cx.new(|cx| {
            MessageNotification::new(t!("Invalid user settings file\n{error}", error = error), cx)
                .primary_message(t!("Open Settings File"))
                .primary_icon(IconName::Settings)
                .primary_on_click(|window, cx| {
                    window.dispatch_action(wu_actions::OpenSettingsFile.boxed_clone(), cx);
                    cx.emit(DismissEvent);
                })
        })
    });
}

pub fn config_error(
    id: NotificationId,
    message: SharedString,
    on_click: fn(&mut Window, &mut App),
    cx: &mut App,
) {
    show_app_notification(id, cx, move |cx| {
        cx.new(|cx| {
            MessageNotification::new(message.clone(), cx)
                .primary_message(t!("Open File"))
                .primary_icon(IconName::Settings)
                .primary_on_click(move |window, cx| {
                    on_click(window, cx);
                    cx.emit(DismissEvent);
                })
        })
    });
}

pub fn workspace_restore_error(error_count: usize) -> Toast {
    let message = if error_count == 1 {
        t!("Failed to restore 1 workspace. Check logs for details.").to_string()
    } else {
        t!(
            "Failed to restore {count} workspaces. Check logs for details.",
            count = error_count
        )
        .to_string()
    };

    Toast::new(NotificationId::unique::<()>(), message)
}
