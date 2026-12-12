//! # UI – Zed UI Primitives & Components
//!
//! This crate provides a set of UI primitives and components that are used to build all of the elements in Zed's UI.
//!
//! ## Related Crates:
//!
//! - [`ui_macros`] - proc_macros support for this crate
//! - `ui_input` - the single line input component

mod atoms;
pub mod component_prelude;
mod molecules;
mod navigable;
mod organisms;
pub mod prelude;
mod redistributable_columns;
mod sticky_items;
mod styles;
mod traits;
pub mod utils;

pub use atoms::*;
pub use molecules::*;
pub use navigable::*;
pub use organisms::*;
pub use prelude::*;
pub use redistributable_columns::*;
pub use sticky_items::*;
pub use styles::*;
pub use traits::animation_ext::*;

#[test]
fn test_atomic_exports() {
    use crate::{AvatarGroup, Badge, Tabs, Typography};
    use gpui::IntoElement;

    let _: crate::prelude::Typography = Typography::new("Title");
    let _: Badge = Badge::new(100);
    let _: AvatarGroup = AvatarGroup::new([gpui::div().into_any_element()].into_iter().collect());
    let _: Tabs = Tabs::new("tabs");
}
