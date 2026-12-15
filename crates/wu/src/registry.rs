#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Rust,
    Experimental,
}

pub(crate) fn route(feature: &str, enabled: bool, compatible: bool) -> Route {
    match (feature, enabled, compatible) {
        ("about", true, true) => Route::Experimental,
        _ => Route::Rust,
    }
}

#[cfg(test)]
mod tests {
    use super::{Route, route};

    #[test]
    fn gpui_c_registry() {
        assert_eq!(route("unknown", true, true), Route::Rust);
        assert_eq!(route("about", false, true), Route::Rust);
        assert_eq!(route("about", true, false), Route::Rust);
        assert_eq!(route("about", false, false), Route::Rust);
        assert_eq!(route("about", true, true), Route::Experimental);
        assert_eq!(route("workspace", true, true), Route::Rust);
    }
}
