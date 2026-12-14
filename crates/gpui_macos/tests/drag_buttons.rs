#[path = "../src/drag_buttons.rs"]
mod drag_buttons;

use drag_buttons::is_pressed;
use gpui::{MouseButton, NavigationDirection};

#[test]
fn synthetic_drag_requires_the_original_button_to_still_be_down() {
    let buttons = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Navigate(NavigationDirection::Back),
        MouseButton::Navigate(NavigationDirection::Forward),
    ];
    for (bit, button) in buttons.into_iter().enumerate() {
        let mask = 1 << bit;
        assert!(is_pressed(Some(button), mask));
        assert!(!is_pressed(Some(button), !mask));
    }
    assert!(!is_pressed(None, 0b11111));
}
