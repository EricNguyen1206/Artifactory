use refineable::{Cascade, Refineable};

#[derive(Clone, Default, Refineable)]
struct Style {
    size: u16,
    bold: bool,
}

#[test]
fn reserved_order_controls_precedence_and_clearing_restores_lower_layers() {
    let mut cascade = Cascade::<Style>::default();
    cascade.base().size = Some(12);
    let theme = cascade.reserve();
    let local = cascade.reserve();
    cascade.set(
        local,
        Some(StyleRefinement {
            size: Some(20),
            bold: None,
        }),
    );
    cascade.set(
        theme,
        Some(StyleRefinement {
            size: Some(16),
            bold: Some(true),
        }),
    );

    let style = Style::from_cascade(&cascade);
    assert_eq!(style.size, 20);
    assert!(style.bold);

    cascade.set(local, None);
    assert_eq!(Style::from_cascade(&cascade).size, 16);
    cascade.set(theme, None);
    let style = Style::from_cascade(&cascade);
    assert_eq!(style.size, 12);
    assert!(!style.bold);
}
