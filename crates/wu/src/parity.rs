pub(crate) fn fallback(component_available: bool, compatible: bool) -> &'static str {
    if component_available && compatible {
        "control"
    } else {
        "screen"
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::fallback;
    use crate::registry::{Route, route};

    #[test]
    fn gpui_b_parity_fallback() {
        assert_eq!(fallback(true, true), "control");
        assert_eq!(fallback(false, true), "screen");
        assert_eq!(fallback(true, false), "screen");
        assert_eq!(fallback(false, false), "screen");
    }

    #[test]
    fn gpui_b_parity_inventory_routes_to_rust() {
        let coverage = include_str!("../../../docs/gpui-native/coverage.tsv");
        let mut page_ids = BTreeSet::new();
        for row in coverage.lines().skip(1) {
            let mut columns = row.split('\t');
            let (Some(id), Some(kind)) = (columns.next(), columns.next()) else {
                panic!("invalid coverage row: {row}");
            };

            assert_eq!(route(id, false, true), Route::Rust, "{id}");
            assert_eq!(route(id, true, false), Route::Rust, "{id}");
            if id != "about" {
                assert_eq!(route(id, true, true), Route::Rust, "{id}");
            }
            if kind == "page" {
                assert!(page_ids.insert(id), "duplicate page: {id}");
            }
        }

        for id in [
            "settings_ui",
            "project_panel",
            "git_ui",
            "agent_chat",
            "ai_workflow",
            "db_client",
            "extensions_ui",
        ] {
            assert!(page_ids.contains(id), "missing page: {id}");
        }
    }
}
