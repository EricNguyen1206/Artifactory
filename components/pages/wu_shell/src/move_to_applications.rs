use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, EventEmitter, FocusHandle, Focusable,
    PromptButton, PromptLevel, Render, Window,
};
use i18n::t;
use ui::{
    ActiveTheme, Color, CommonAnimationExt, Icon, IconName, IconSize, IntoElement, LabelCommon,
    LabelSize, ParentElement, Styled, StyledExt, Typography, div, h_flex, v_flex,
};
use workspace::ModalView;

pub fn confirm_move(cx: &mut AsyncWindowContext) -> futures::channel::oneshot::Receiver<usize> {
    let detail = t!(
        "Wu is running from a temporary location. Move it to Applications to finish installing it."
    );
    cx.prompt(
        PromptLevel::Info,
        &t!("Move Wu to Applications?"),
        Some(detail.as_str()),
        &[
            PromptButton::ok(t!("Yes")),
            PromptButton::cancel(t!("No")),
            PromptButton::new(t!("Don't ask me again")),
        ],
    )
}

pub fn move_error(
    error: &anyhow::Error,
    cx: &mut AsyncWindowContext,
) -> futures::channel::oneshot::Receiver<usize> {
    cx.prompt(
        PromptLevel::Critical,
        &t!("Failed to move Wu to Applications"),
        Some(&error.to_string()),
        &[PromptButton::ok(t!("OK"))],
    )
}

pub struct InstallingZedModal {
    focus_handle: FocusHandle,
    finished: bool,
}

impl InstallingZedModal {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            finished: false,
        }
    }

    pub fn finished(&mut self, cx: &mut Context<Self>) {
        self.finished = true;
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for InstallingZedModal {}

impl ModalView for InstallingZedModal {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) -> workspace::DismissDecision {
        workspace::DismissDecision::Dismiss(self.finished)
    }

    fn fade_out_background(&self) -> bool {
        true
    }
}

impl Focusable for InstallingZedModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for InstallingZedModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();

        v_flex()
            .elevation_3(cx)
            .w_80()
            .overflow_hidden()
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.colors().border_variant)
                    .child(Typography::new(t!("Installing Wu…"))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(theme.colors().editor_background)
                    .child(
                        Icon::new(IconName::ArrowCircle)
                            .size(IconSize::Medium)
                            .color(Color::Accent)
                            .with_rotate_animation(3),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(Typography::new(t!("Moving Wu to Applications")))
                            .child(
                                Typography::new(t!(
                                    "Wu will reopen when installation is complete."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                    ),
            )
    }
}
