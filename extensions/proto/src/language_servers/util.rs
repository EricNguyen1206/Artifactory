use std::fs;

use zed_extension_api::Result;

pub(super) fn remove_outdated_versions(
    language_server_id: &'static str,
    version_dir: &str,
) -> Result<()> {
    let entries = fs::read_dir(".").map_err(|e| format!("failed to list working directory {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to load directory entry {e}"))?;
        if entry
            .file_name()
            .to_str()
            .is_none_or(|file_name| is_outdated_version(file_name, language_server_id, version_dir))
        {
            fs::remove_dir_all(entry.path()).ok();
        }
    }
    Ok(())
}

fn is_outdated_version(file_name: &str, server: &str, current: &str) -> bool {
    file_name.starts_with(server) && file_name != current
}

#[test]
fn cleanup_preserves_the_current_version_and_other_servers() {
    let outdated = |name| is_outdated_version(name, "protols", "protols-2");
    assert!(outdated("protols-1"));
    assert!(!outdated("protols-2"));
    assert!(!outdated("buf-1"));
}
