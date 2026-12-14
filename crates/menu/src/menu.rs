use gpui::actions;

// If the zed binary doesn't use anything in this crate, it will be optimized away
// and the actions won't initialize. So we just provide an empty initialization function
// to be called from main.
//
// These may provide relevant context:
// https://github.com/rust-lang/rust/issues/47384
// https://github.com/mmastrac/rust-ctor/issues/280
pub fn init() {}

actions!(
    menu,
    [
        /// Cancels the current menu operation.
        Cancel,
        /// Confirms the selected menu item.
        Confirm,
        /// Performs secondary confirmation action.
        SecondaryConfirm,
        /// Selects the previous item in the menu.
        SelectPrevious,
        /// Selects the next item in the menu.
        SelectNext,
        /// Selects the first item in the menu.
        SelectFirst,
        /// Selects the last item in the menu.
        SelectLast,
        /// Enters a submenu (navigates to child menu).
        SelectChild,
        /// Exits a submenu (navigates to parent menu).
        SelectParent,
        /// Restarts the menu from the beginning.
        Restart,
        EndSlot,
    ]
);

#[test]
fn keymap_names_resolve_to_distinct_menu_actions() {
    use std::any::TypeId;

    init();
    for (name, expected) in [
        ("menu::Confirm", TypeId::of::<Confirm>()),
        ("menu::SecondaryConfirm", TypeId::of::<SecondaryConfirm>()),
        ("menu::Cancel", TypeId::of::<Cancel>()),
    ] {
        let registered = gpui::generate_list_of_all_registered_actions()
            .find(|action| action.name == name)
            .map(|action| action.type_id);
        assert_eq!(registered, Some(expected));
    }
}
