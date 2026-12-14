use ztracing_macro::instrument;

#[instrument(skip(values))]
fn first<T>(values: &[T]) -> Result<&T, &'static str> {
    values.first().ok_or("empty")
}

#[test]
fn instrument_preserves_borrowed_results_and_skipped_arguments_without_debug() {
    struct Opaque(u8);
    let value = Opaque(7);
    let result = first(std::slice::from_ref(&value));
    assert_eq!(result.map(|item| item.0), Ok(7));
    assert_eq!(first::<Opaque>(&[]).err(), Some("empty"));
}
