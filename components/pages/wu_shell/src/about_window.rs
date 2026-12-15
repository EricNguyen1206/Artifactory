use gpui::{
    App, AppContext as _, ClipboardItem, Context, FocusHandle, Focusable, Image, ImageFormat, Size,
    TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions, img, point, px,
};
use i18n::t;
use release_channel::{AppCommitSha, AppVersion, ReleaseChannel};
use std::sync::Arc;
use ui::{Navigable, NavigableEntry, TintColor, prelude::*};
use util::ResultExt;

pub struct AboutDetails {
    pub message: SharedString,
    pub commit: Option<SharedString>,
    pub full_version: SharedString,
}

impl AboutDetails {
    pub fn new(version: &str, cx: &App) -> Self {
        let release_channel = ReleaseChannel::global(cx);
        let release_channel_name = release_channel.display_name();
        let full_version: SharedString = AppVersion::global(cx).to_string().into();

        let debug = if cfg!(debug_assertions) {
            "(debug)"
        } else {
            ""
        };
        let message: SharedString = format!("{release_channel_name} {version} {debug}").into();
        let commit = AppCommitSha::try_global(cx)
            .map(|sha| sha.full())
            .filter(|commit| !commit.is_empty())
            .map(SharedString::from);

        Self {
            message,
            commit,
            full_version,
        }
    }

    pub fn clipboard_text(&self) -> String {
        match self.commit.as_ref() {
            Some(commit) => {
                format!(
                    "{}\nCommit: {}\nVersion: {}",
                    self.message, commit, self.full_version
                )
            }
            None => format!("{}\nVersion: {}", self.message, self.full_version),
        }
    }
}

pub fn open_about_window(version: &str, icon: &[u8], cx: &mut App) {
    open_about_with_status(version, icon, None, cx);
}

pub fn open_about_with_status(
    version: &str,
    icon: &[u8],
    status: Option<SharedString>,
    cx: &mut App,
) {
    struct AboutWindow {
        focus_handle: FocusHandle,
        ok_entry: NavigableEntry,
        copy_entry: NavigableEntry,
        app_icon: Arc<Image>,
        details: AboutDetails,
        status: Option<SharedString>,
    }

    impl AboutWindow {
        fn new(
            version: &str,
            icon: &[u8],
            status: Option<SharedString>,
            cx: &mut Context<Self>,
        ) -> Self {
            Self {
                focus_handle: cx.focus_handle(),
                ok_entry: NavigableEntry::focusable(cx),
                copy_entry: NavigableEntry::focusable(cx),
                app_icon: Arc::new(Image::from_bytes(ImageFormat::Png, icon.to_vec())),
                details: AboutDetails::new(version, cx),
                status,
            }
        }

        fn copy_details(&self, window: &mut Window, cx: &mut Context<Self>) {
            let content = self.details.clipboard_text();
            cx.write_to_clipboard(ClipboardItem::new_string(content));
            window.remove_window();
        }
    }

    impl Render for AboutWindow {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let ok_is_focused = self.ok_entry.focus_handle.contains_focused(window, cx);
            let copy_is_focused = self.copy_entry.focus_handle.contains_focused(window, cx);

            Navigable::new(
                v_flex()
                    .id("about-window")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|_, _: &menu::Cancel, window, _cx| {
                        window.remove_window();
                    }))
                    .min_w_0()
                    .size_full()
                    .bg(cx.theme().colors().editor_background)
                    .text_color(cx.theme().colors().text)
                    .p_4()
                    .when(cfg!(target_os = "macos"), |this| this.pt_10())
                    .gap_4()
                    .text_center()
                    .justify_between()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(img(self.app_icon.clone()).size_16().flex_none())
                            .child(Headline::new(self.details.message.clone()))
                            .when_some(self.status.clone(), |this, status| {
                                this.child(Typography::new(status).size(LabelSize::Small))
                            })
                            .when_some(self.details.commit.clone(), |this, commit| {
                                this.child(
                                    Typography::new(t!("Commit"))
                                        .color(Color::Muted)
                                        .size(LabelSize::XSmall),
                                )
                                .child(Typography::new(commit).size(LabelSize::Small))
                            })
                            .child(
                                Typography::new(t!("Version"))
                                    .color(Color::Muted)
                                    .size(LabelSize::XSmall),
                            )
                            .child(
                                Typography::new(self.details.full_version.clone())
                                    .size(LabelSize::Small),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .track_focus(&self.ok_entry.focus_handle)
                                    .on_action(cx.listener(|_, _: &menu::Confirm, window, _cx| {
                                        window.remove_window();
                                    }))
                                    .child(
                                        Button::new("ok", t!("OK"))
                                            .full_width()
                                            .style(ButtonStyle::OutlinedGhost)
                                            .toggle_state(ok_is_focused)
                                            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                                            .on_click(cx.listener(|_, _, window, _cx| {
                                                window.remove_window();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .track_focus(&self.copy_entry.focus_handle)
                                    .on_action(cx.listener(
                                        |this, _: &menu::Confirm, window, cx| {
                                            this.copy_details(window, cx);
                                        },
                                    ))
                                    .child(
                                        Button::new("copy", t!("Copy"))
                                            .full_width()
                                            .style(ButtonStyle::Tinted(TintColor::Accent))
                                            .toggle_state(copy_is_focused)
                                            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                                            .on_click(cx.listener(|this, _event, window, cx| {
                                                this.copy_details(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            )
            .entry(self.ok_entry.clone())
            .entry(self.copy_entry.clone())
        }
    }

    impl Focusable for AboutWindow {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.ok_entry.focus_handle.clone()
        }
    }

    // Don't open about window twice
    if let Some(existing) = cx
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<AboutWindow>())
    {
        existing
            .update(cx, |about_window, window, cx| {
                window.activate_window();
                about_window.ok_entry.focus_handle.focus(window, cx);
            })
            .log_err();
        return;
    }

    let window_size = Size {
        width: px(440.),
        height: px(if status.is_some() { 350. } else { 300. }),
    };

    cx.open_window(
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(t!("About Wu")),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(12.))),
            }),
            window_bounds: Some(WindowBounds::centered(window_size, cx)),
            is_resizable: false,
            is_minimizable: false,
            kind: WindowKind::Floating,
            app_id: Some(ReleaseChannel::global(cx).app_id().to_owned()),
            ..Default::default()
        },
        |window, cx| {
            let about_window = cx.new(|cx| AboutWindow::new(version, icon, status, cx));
            let focus_handle = about_window.read(cx).ok_entry.focus_handle.clone();
            window.activate_window();
            focus_handle.focus(window, cx);
            about_window
        },
    )
    .log_err();
}
