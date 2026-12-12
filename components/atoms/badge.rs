use gpui::FontWeight;

use crate::prelude::*;

/// A small, pill-shaped badge that displays a numeric count.
///
/// The count is capped at 99 and displayed as "99+" beyond that.
#[derive(IntoElement, RegisterComponent)]
pub struct Badge {
    count: usize,
}

impl Badge {
    pub fn new(count: usize) -> Self {
        Self { count }
    }
}

fn badge_text(count: usize) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = badge_text(self.count);

        let bg = cx
            .theme()
            .colors()
            .editor_background
            .blend(cx.theme().status().error.opacity(0.4));

        h_flex()
            .absolute()
            .top_0()
            .right_0()
            .p_px()
            .h_3p5()
            .min_w_3p5()
            .rounded_full()
            .justify_center()
            .text_center()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(bg)
            .shadow_sm()
            .child(
                Typography::new(label)
                    .size(LabelSize::Custom(rems_from_px(9_f32)))
                    .weight(FontWeight::MEDIUM),
            )
    }
}

impl Component for Badge {
    fn id() -> component::ComponentId {
        component::ComponentId("ui::components::count_badge::CountBadge")
    }

    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        "A small, pill-shaped badge that displays a numeric count."
    }

    fn preview(_window: &mut Window, cx: &mut App) -> AnyElement {
        let container = || {
            div()
                .relative()
                .size_8()
                .border_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().background)
        };

        v_flex()
            .gap_6()
            .child(example_group_with_title(
                "Badge",
                [("Zero", 0), ("Maximum", 99), ("Capped", 100)]
                    .into_iter()
                    .map(|(title, count)| {
                        single_example(
                            title,
                            container().child(Badge::new(count)).into_any_element(),
                        )
                    })
                    .collect(),
            ))
            .into_any_element()
    }
}

#[test]
fn test_badge_text() {
    assert_eq!(
        [0, 99, 100, usize::MAX].map(badge_text),
        ["0", "99", "99+", "99+"]
    );
}
