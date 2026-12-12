use gpui::AnyView;
use std::{rc::Rc, sync::Arc};

use crate::{Switch, SwitchColor, ToggleState, Tooltip, prelude::*};

/// # SwitchField
///
/// A field component that combines a label, description, and switch into one reusable component.
///
/// # Examples
///
/// ```
/// use ui::prelude::*;
/// use ui::{SwitchField, ToggleState};
///
/// let switch_field = SwitchField::new(
///     "feature-toggle",
///     Some("Enable feature"),
///     Some("This feature adds new functionality to the app.".into()),
///     ToggleState::Unselected,
///     |state, window, cx| {
///         // Logic here
///     }
/// );
/// ```
#[derive(IntoElement, RegisterComponent)]
pub struct SwitchField {
    id: ElementId,
    label: Option<SharedString>,
    description: Option<SharedString>,
    toggle_state: ToggleState,
    on_click: Arc<dyn Fn(&ToggleState, &mut Window, &mut App) + 'static>,
    disabled: bool,
    color: SwitchColor,
    tooltip: Option<Rc<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    tab_index: Option<isize>,
}

impl SwitchField {
    pub fn new(
        id: impl Into<ElementId>,
        label: Option<impl Into<SharedString>>,
        description: Option<SharedString>,
        toggle_state: impl Into<ToggleState>,
        on_click: impl Fn(&ToggleState, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.map(Into::into),
            description,
            toggle_state: toggle_state.into(),
            on_click: Arc::new(on_click),
            disabled: false,
            color: SwitchColor::Accent,
            tooltip: None,
            tab_index: None,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the color of the switch using the specified [`SwitchColor`].
    /// This changes the color scheme of the switch when it's in the "on" state.
    pub fn color(mut self, color: SwitchColor) -> Self {
        self.color = color;
        self
    }

    pub fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Rc::new(tooltip));
        self
    }

    pub fn tab_index(mut self, tab_index: isize) -> Self {
        self.tab_index = Some(tab_index);
        self
    }
}

impl RenderOnce for SwitchField {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let tooltip = self
            .tooltip
            .zip(self.label.clone())
            .map(|(tooltip_fn, label)| {
                h_flex().gap_0p5().child(Typography::new(label)).child(
                    IconButton::new("tooltip_button", IconName::Info)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .shape(crate::IconButtonShape::Square)
                        .style(ButtonStyle::Transparent)
                        .tooltip({
                            let tooltip = tooltip_fn.clone();
                            move |window, cx| tooltip(window, cx)
                        })
                        .on_click(|_, _, _| {}), // Intentional empty on click handler so that clicking on the info tooltip icon doesn't trigger the switch toggle
                )
            });

        h_flex()
            .id((self.id.clone(), "container"))
            .when(!self.disabled, |this| {
                this.hover(|this| this.cursor_pointer())
            })
            .w_full()
            .gap_4()
            .justify_between()
            .flex_wrap()
            .child(match (&self.description, tooltip) {
                (Some(description), Some(tooltip)) => v_flex()
                    .gap_0p5()
                    .max_w_5_6()
                    .child(tooltip)
                    .child(Typography::new(description.clone()).color(Color::Muted))
                    .into_any_element(),
                (Some(description), None) => v_flex()
                    .gap_0p5()
                    .max_w_5_6()
                    .when_some(self.label, |this, label| this.child(Typography::new(label)))
                    .child(Typography::new(description.clone()).color(Color::Muted))
                    .into_any_element(),
                (None, Some(tooltip)) => tooltip.into_any_element(),
                (None, None) => {
                    if let Some(label) = self.label.clone() {
                        Typography::new(label).into_any_element()
                    } else {
                        gpui::Empty.into_any_element()
                    }
                }
            })
            .child(
                Switch::new((self.id.clone(), "switch"), self.toggle_state)
                    .color(self.color)
                    .disabled(self.disabled)
                    .when_some(
                        self.tab_index.filter(|_| !self.disabled),
                        |this, tab_index| this.tab_index(tab_index),
                    )
                    .on_click({
                        let on_click = self.on_click.clone();
                        move |state, window, cx| {
                            (on_click)(state, window, cx);
                        }
                    }),
            )
            .when(!self.disabled, |this| {
                this.on_click({
                    let on_click = self.on_click.clone();
                    let toggle_state = self.toggle_state;
                    move |_click, window, cx| {
                        (on_click)(&toggle_state.inverse(), window, cx);
                    }
                })
            })
    }
}

impl Component for SwitchField {
    fn id() -> component::ComponentId {
        component::ComponentId("ui::components::toggle::SwitchField")
    }

    fn scope() -> ComponentScope {
        ComponentScope::Input
    }

    fn description() -> &'static str {
        "A field component that combines a label, description, and switch"
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![
                example_group_with_title(
                    "States",
                    vec![
                        single_example(
                            "Unselected",
                            SwitchField::new(
                                "switch_field_unselected",
                                Some("Enable notifications"),
                                Some("Receive notifications when new messages arrive.".into()),
                                ToggleState::Unselected,
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ),
                        single_example(
                            "Selected",
                            SwitchField::new(
                                "switch_field_selected",
                                Some("Enable notifications"),
                                Some("Receive notifications when new messages arrive.".into()),
                                ToggleState::Selected,
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "Colors",
                    vec![
                        single_example(
                            "Default",
                            SwitchField::new(
                                "switch_field_default",
                                Some("Default color"),
                                Some("This uses the default switch color.".into()),
                                ToggleState::Selected,
                                |_, _, _| {},
                            )
                            .into_any_element(),
                        ),
                        single_example(
                            "Accent",
                            SwitchField::new(
                                "switch_field_accent",
                                Some("Accent color"),
                                Some("This uses the accent color scheme.".into()),
                                ToggleState::Selected,
                                |_, _, _| {},
                            )
                            .color(SwitchColor::Accent)
                            .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "Disabled",
                    vec![single_example(
                        "Disabled",
                        SwitchField::new(
                            "switch_field_disabled",
                            Some("Disabled field"),
                            Some("This field is disabled and cannot be toggled.".into()),
                            ToggleState::Selected,
                            |_, _, _| {},
                        )
                        .disabled(true)
                        .into_any_element(),
                    )],
                ),
                example_group_with_title(
                    "No Description",
                    vec![single_example(
                        "No Description",
                        SwitchField::new(
                            "switch_field_disabled",
                            Some("Disabled field"),
                            None,
                            ToggleState::Selected,
                            |_, _, _| {},
                        )
                        .into_any_element(),
                    )],
                ),
                example_group_with_title(
                    "With Tooltip",
                    vec![
                        single_example(
                            "Tooltip with Description",
                            SwitchField::new(
                                "switch_field_tooltip_with_desc",
                                Some("Nice Feature"),
                                Some("Enable advanced configuration options.".into()),
                                ToggleState::Unselected,
                                |_, _, _| {},
                            )
                            .tooltip(Tooltip::text("This is content for this tooltip!"))
                            .into_any_element(),
                        ),
                        single_example(
                            "Tooltip without Description",
                            SwitchField::new(
                                "switch_field_tooltip_no_desc",
                                Some("Nice Feature"),
                                None,
                                ToggleState::Selected,
                                |_, _, _| {},
                            )
                            .tooltip(Tooltip::text("This is content for this tooltip!"))
                            .into_any_element(),
                        ),
                    ],
                ),
            ])
            .into_any_element()
    }
}
