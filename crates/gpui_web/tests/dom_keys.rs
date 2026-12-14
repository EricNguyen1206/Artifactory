#[path = "../src/dom_keys.rs"]
mod dom_keys;

use dom_keys::dom_key_to_gpui_key;

#[test]
fn browser_key_names_match_gpui_shortcuts() {
    assert_eq!(dom_key_to_gpui_key("Meta"), "platform");
    assert_eq!(dom_key_to_gpui_key("ArrowLeft"), "left");
    assert_eq!(dom_key_to_gpui_key(" "), "space");
    assert_eq!(dom_key_to_gpui_key("F12"), "f12");
    assert_eq!(dom_key_to_gpui_key("É"), "é");
}
