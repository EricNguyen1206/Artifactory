use gpui::{
    App, AppContext as _, ClipboardItem, Context, FocusHandle, Focusable, Image, ImageFormat, Size,
    TitlebarOptions, Window, WindowBounds, WindowKind, WindowOptions, img, point, px,
};
use i18n::t;
use release_channel::{AppCommitSha, AppVersion, ReleaseChannel};
use std::sync::Arc;
use ui::{Navigable, NavigableEntry, TintColor, prelude::*};
use util::ResultExt;

type Scope = (u64, u64, u64);
type CopyControl = fn(String, &mut App);

pub struct AboutFields {
    pub headline: String,
    pub version: String,
    pub commit: Option<String>,
}

pub trait AboutSnapshot: Send {
    fn mount(&self, current: Scope, mixed: bool) -> anyhow::Result<AboutFields>;
    fn finish(self: Box<Self>) -> anyhow::Result<()>;
}

fn finish_snapshot(snapshot: Box<dyn AboutSnapshot>, cx: &impl gpui::AppContext) {
    cx.background_spawn(async move {
        snapshot.finish().log_err();
    })
    .detach();
}

#[derive(Clone, Copy)]
pub struct AboutPilot {
    pub load: fn(Scope, AboutFields) -> anyhow::Result<Box<dyn AboutSnapshot>>,
    pub copy: Option<CopyControl>,
}

impl gpui::Global for AboutPilot {}

pub fn copy_to_clipboard(content: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(content));
}

pub fn open_about_window(version: &str, icon: &[u8], cx: &mut App) {
    struct AboutWindow {
        focus_handle: FocusHandle,
        ok_entry: NavigableEntry,
        copy_entry: NavigableEntry,
        app_icon: Arc<Image>,
        message: SharedString,
        commit: Option<SharedString>,
        full_version: SharedString,
        mounted: Option<(AboutFields, CopyControl)>,
        fallback: Option<SharedString>,
    }

    impl AboutWindow {
        fn new(
            version: &str,
            icon: &[u8],
            owner: Option<gpui::AnyWindowHandle>,
            cx: &mut Context<Self>,
        ) -> Self {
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

            let mut about = Self {
                mounted: None,
                fallback: None,
                focus_handle: cx.focus_handle(),
                ok_entry: NavigableEntry::focusable(cx),
                copy_entry: NavigableEntry::focusable(cx),
                app_icon: Arc::new(Image::from_bytes(ImageFormat::Png, icon.to_vec())),
                message,
                commit,
                full_version,
            };
            if let Some(pilot) = cx.try_global::<AboutPilot>().copied() {
                if pilot.copy.is_none() {
                    about.fallback = Some("Copy control unavailable. Using Rust About.".into());
                    return about;
                }
                let fields = AboutFields {
                    headline: about.message.to_string(),
                    version: about.full_version.to_string(),
                    commit: about.commit.as_ref().map(ToString::to_string),
                };
                let workspace = owner.map_or(0, |handle| handle.window_id().as_u64());
                let scope = (workspace, cx.entity_id().as_u64(), 1);
                let task = cx.background_spawn(async move { (pilot.load)(scope, fields) });
                cx.spawn(async move |this, cx| {
                    let mut result = task.await.log_err();
                    this.update(cx, |about, cx| {
                        let copy = cx.try_global::<AboutPilot>().and_then(|pilot| pilot.copy);
                        let current = (workspace, cx.entity_id().as_u64(), 1);
                        let owner_live = owner.is_none_or(|handle| cx.windows().contains(&handle));
                        let fields = result.as_ref().and_then(|snapshot| {
                            snapshot
                                .mount(current, owner_live && copy.is_some())
                                .log_err()
                        });
                        if let (Some(fields), Some(copy)) = (fields, copy) {
                            about.mounted = Some((fields, copy));
                            if let Some(snapshot) = result.take() {
                                cx.on_release(move |_, cx| {
                                    finish_snapshot(snapshot, cx);
                                })
                                .detach();
                            }
                        } else {
                            about.fallback =
                                Some("Experimental UI unavailable. Using Rust About.".into());
                        }
                        cx.notify();
                    })
                    .log_err();
                    if let Some(snapshot) = result {
                        finish_snapshot(snapshot, cx);
                    }
                })
                .detach();
            }
            about
        }

        fn copy_details(&self, window: &mut Window, cx: &mut Context<Self>) {
            let content = match self.commit.as_ref() {
                Some(commit) => {
                    format!(
                        "{}\nCommit: {}\nVersion: {}",
                        self.message, commit, self.full_version
                    )
                }
                None => format!("{}\nVersion: {}", self.message, self.full_version),
            };
            let copy = self
                .mounted
                .as_ref()
                .map_or(copy_to_clipboard as CopyControl, |(_, copy)| *copy);
            copy(content, cx);
            window.remove_window();
        }
    }

    impl Render for AboutWindow {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let ok_is_focused = self.ok_entry.focus_handle.contains_focused(window, cx);
            let copy_is_focused = self.copy_entry.focus_handle.contains_focused(window, cx);

            let (headline, commit, version) = match &self.mounted {
                Some((fields, _)) => (
                    SharedString::from(fields.headline.clone()),
                    fields.commit.clone().map(SharedString::from),
                    SharedString::from(fields.version.clone()),
                ),
                None => (
                    self.message.clone(),
                    self.commit.clone(),
                    self.full_version.clone(),
                ),
            };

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
                            .child(Headline::new(headline))
                            .when_some(self.fallback.clone(), |this, message| {
                                this.child(
                                    Typography::new(message)
                                        .color(Color::Warning)
                                        .size(LabelSize::Small),
                                )
                            })
                            .when_some(commit, |this, commit| {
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
                            .child(Typography::new(version).size(LabelSize::Small)),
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

    let owner = cx.active_window();
    let window_size = Size {
        width: px(440.),
        height: px(if cx.has_global::<AboutPilot>() {
            340.
        } else {
            300.
        }),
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
            let about_window = cx.new(|cx| AboutWindow::new(version, icon, owner, cx));
            let focus_handle = about_window.read(cx).ok_entry.focus_handle.clone();
            window.activate_window();
            focus_handle.focus(window, cx);
            about_window
        },
    )
    .log_err();
}
