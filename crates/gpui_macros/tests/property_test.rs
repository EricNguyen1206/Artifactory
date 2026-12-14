use gpui::{AppContext, TestAppContext};

#[gpui::property_test]
fn generated_value_round_trips_through_entity(cx: &mut TestAppContext, value: i32) {
    let entity = cx.new(|_| value);
    assert_eq!(entity.read_with(cx, |stored, _| *stored), value);
}

#[gpui::property_test]
fn custom_strategy_limits_generated_values(
    #[strategy = 1..10] number: i32,
    #[strategy = "[a-zA-Z0-9]{20}"] text: String,
) {
    assert!((1..10).contains(&number));
    assert_eq!(text.len(), 20);
    assert!(text.bytes().all(|byte| byte.is_ascii_alphanumeric()));
}
