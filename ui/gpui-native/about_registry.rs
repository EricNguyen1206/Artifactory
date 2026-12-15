fn has_about_button(registry: &CustomElementRegistry) -> bool {
    registry.factories.contains_key("kit-button")
}

#[napi_derive::napi(js_name = "wuHasAboutButton")]
pub fn wu_has_about_button() -> bool {
    has_about_button(&CustomElementRegistry::with_defaults())
}

#[test]
fn wu_about_requires_button_factory() {
    let mut registry = CustomElementRegistry::with_defaults();
    assert!(has_about_button(&registry));
    assert!(registry.factories.remove("kit-button").is_some());
    assert!(registry.factories.contains_key("kit-checkbox"));
    assert!(!has_about_button(&registry));
}
