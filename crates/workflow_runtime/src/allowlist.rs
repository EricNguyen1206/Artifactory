use crate::broker::AllowedEndpoint;
use anyhow::{Context, Result};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const DIRECTORY: &str = "allowlist";

/// Endpoints a profile's HTTP requests may reach, with the entries that were refused.
/// A missing or unreadable file yields no endpoints, never more than the file states.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub endpoints: Vec<AllowedEndpoint>,
    pub skipped: Vec<String>,
}

pub fn path(root: &Path, profile: Uuid) -> PathBuf {
    root.join(DIRECTORY).join(format!("{profile}.json"))
}

const MAX_FILE_BYTES: u64 = 1024 * 1024;

fn read_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(std::io::Error::other("file is larger than 1 MiB"));
    }
    Ok(bytes)
}

pub fn load(root: &Path, profile: Uuid) -> Loaded {
    let path = path(root, profile);
    let bytes = match read_capped(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::default(),
        Err(error) => {
            return Loaded {
                skipped: vec![format!("allowlist file is unreadable: {error}")],
                ..Loaded::default()
            };
        }
    };
    let Ok(entries) = serde_json::from_slice::<Vec<String>>(&bytes) else {
        return Loaded {
            skipped: vec!["allowlist file is not a JSON array of strings".into()],
            ..Loaded::default()
        };
    };
    let mut loaded = Loaded::default();
    // The entry text is never echoed: a pasted URL may carry userinfo.
    for (index, entry) in entries.iter().enumerate() {
        match AllowedEndpoint::parse(entry) {
            Ok(endpoint) => loaded.endpoints.push(endpoint),
            Err(error) => loaded.skipped.push(format!("entry {}: {error}", index + 1)),
        }
    }
    loaded
}

/// Replaces the profile's allowlist. Every entry is validated first so a typo cannot be
/// written; the file is replaced atomically and readable only by the owner.
pub fn save(root: &Path, profile: Uuid, entries: &[String]) -> Result<()> {
    let normalized: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            AllowedEndpoint::parse(entry)
                .map(|endpoint| endpoint.to_string())
                .with_context(|| format!("entry {} is not an allowed endpoint", index + 1))
        })
        .collect::<Result<_>>()?;
    write_atomic(
        &path(root, profile),
        &serde_json::to_vec_pretty(&normalized)?,
    )
}

/// Replaces `path` through a staged file readable only by the owner, so a reader never sees
/// half a file and a failed write keeps the old one.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().context("path has no directory")?;
    fs::create_dir_all(directory)?;
    let staged = directory.join(format!(".{}.tmp", Uuid::new_v4()));
    let written =
        write_private(&staged, bytes).and_then(|()| fs::rename(&staged, path).map_err(Into::into));
    if written.is_err()
        && let Err(error) = fs::remove_file(&staged)
    {
        eprintln!(
            "workflow endpoint allowlist: could not remove {}: {error}",
            staged.display()
        );
    }
    written
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_then_load_round_trips_normalized_entries() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        save(
            root.path(),
            profile,
            &[
                "HTTPS://API.Example.COM".into(),
                "http://127.0.0.1:8080".into(),
            ],
        )?;
        let loaded = load(root.path(), profile);
        assert!(loaded.skipped.is_empty());
        assert_eq!(
            loaded.endpoints,
            vec![
                AllowedEndpoint::parse("https://api.example.com:443")?,
                AllowedEndpoint::parse("http://127.0.0.1:8080")?,
            ]
        );
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &fs::metadata(path(root.path(), profile))?.permissions()
            ) & 0o777,
            0o600
        );
        assert_eq!(load(root.path(), Uuid::new_v4()), Loaded::default());
        Ok(())
    }

    #[test]
    fn save_refuses_bad_entries_and_keeps_the_old_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        save(root.path(), profile, &["https://a.example".into()])?;
        for bad in [
            "https://*.example.com",
            "https://user:pw@example.com",
            "https://user@example.com",
            "ftp://example.com",
            "example.com",
            "https://example.com/path",
            "https://example.com?x=1",
        ] {
            assert!(save(root.path(), profile, &[bad.into()]).is_err(), "{bad}");
        }
        assert_eq!(load(root.path(), profile).endpoints.len(), 1);
        assert_eq!(
            fs::read_dir(path(root.path(), profile).parent().context("dir")?)?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn skipped_reports_never_echo_the_entry_and_huge_files_are_refused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let file = path(root.path(), profile);
        fs::create_dir_all(file.parent().context("dir")?)?;
        fs::write(&file, r#"["https://user:hunter2@x.example"]"#)?;
        let loaded = load(root.path(), profile);
        assert_eq!(loaded.skipped.len(), 1);
        assert!(!format!("{loaded:?}").contains("hunter2"));
        let error = save(
            root.path(),
            profile,
            &["https://user:hunter2@x.example".into()],
        )
        .expect_err("userinfo");
        assert!(!format!("{error:#}").contains("hunter2"));
        fs::write(&file, vec![b' '; MAX_FILE_BYTES as usize + 1])?;
        let loaded = load(root.path(), profile);
        assert!(loaded.endpoints.is_empty() && loaded.skipped.len() == 1);
        Ok(())
    }

    #[test]
    fn bad_entries_are_skipped_and_a_malformed_file_widens_nothing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let file = path(root.path(), profile);
        fs::create_dir_all(file.parent().context("dir")?)?;
        fs::write(
            &file,
            r#"["https://ok.example", "https://*.example.com", "https://u:p@x.example", 7]"#,
        )?;
        let loaded = load(root.path(), profile);
        assert!(
            loaded.endpoints.is_empty(),
            "a non-string entry spoils the whole file"
        );
        assert_eq!(loaded.skipped.len(), 1);
        fs::write(
            &file,
            r#"["https://ok.example", "https://*.example.com", "https://u:p@x.example"]"#,
        )?;
        let loaded = load(root.path(), profile);
        assert_eq!(
            loaded.endpoints,
            vec![AllowedEndpoint::parse("https://ok.example")?]
        );
        assert_eq!(loaded.skipped.len(), 2);
        fs::write(&file, "{ not json")?;
        let loaded = load(root.path(), profile);
        assert!(loaded.endpoints.is_empty() && loaded.skipped.len() == 1);
        Ok(())
    }
}
