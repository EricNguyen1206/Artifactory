//! Read-only access to API keys that a machine's Claude Code, Codex and opencode setups already
//! hold. Nothing here writes, refreshes or copies a CLI store, and OAuth subscription logins are
//! never exposed: an account that only has a login reports `OAuthOnly` and cannot be read.

use std::{
    fmt,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::Value;

use crate::HarnessId;

const MAX_STORE_BYTES: u64 = 1024 * 1024;

pub const ANTHROPIC: &str = "anthropic";
pub const OPENAI: &str = "openai";

/// Where each tool keeps its login, and how environment variables are read. Production code uses
/// `detect`; tests pass folders of their own so no real credential store is ever opened.
#[derive(Clone)]
pub struct Sources {
    pub claude_config_file: PathBuf,
    pub claude_credentials_file: PathBuf,
    pub codex_auth_file: PathBuf,
    pub opencode_auth_file: PathBuf,
    pub env: Arc<dyn Fn(&str) -> Option<String> + Send + Sync>,
}

impl fmt::Debug for Sources {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Sources")
            .field("claude_config_file", &self.claude_config_file)
            .field("claude_credentials_file", &self.claude_credentials_file)
            .field("codex_auth_file", &self.codex_auth_file)
            .field("opencode_auth_file", &self.opencode_auth_file)
            .finish_non_exhaustive()
    }
}

/// One credential a tool holds: the tool and the provider the key belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    pub harness: HarnessId,
    pub provider: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    ApiKey,
    /// Signed in with a subscription login, which is not exposed.
    OAuthOnly,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ApiKeyError {
    #[error("{0} has no API key. A subscription login cannot be used for HTTP requests")]
    OAuthOnly(&'static str),
    #[error("{0} has no API key for this provider")]
    NotFound(&'static str),
    #[error("{0}'s credential store could not be read")]
    Unreadable(&'static str),
}

pub struct ApiKey(String);

impl ApiKey {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiKey(<redacted>)")
    }
}

pub fn tool_name(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => "Claude Code",
        HarnessId::Codex => "Codex",
        HarnessId::Opencode => "opencode",
        HarnessId::Antigravity => "Antigravity",
    }
}

impl Sources {
    pub fn detect() -> Option<Self> {
        let home = crate::executable::home_dir()?;
        let directory = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let claude_directory = directory("CLAUDE_CONFIG_DIR");
        Some(Self {
            claude_config_file: match &claude_directory {
                Some(directory) => directory.join(".claude.json"),
                None => home.join(".claude.json"),
            },
            claude_credentials_file: claude_directory
                .unwrap_or_else(|| home.join(".claude"))
                .join(".credentials.json"),
            codex_auth_file: directory("CODEX_HOME")
                .unwrap_or_else(|| home.join(".codex"))
                .join("auth.json"),
            opencode_auth_file: directory("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local").join("share"))
                .join("opencode")
                .join("auth.json"),
            env: Arc::new(|name| {
                std::env::var(name)
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            }),
        })
    }

    /// Existence only. The key is parsed to decide the state and dropped, never returned.
    pub fn list(&self) -> Vec<(Link, KeyState)> {
        let mut found = Vec::new();
        let link = |harness, provider: &str| Link {
            harness,
            provider: provider.to_owned(),
        };
        if let Some(state) = self.claude_state() {
            found.push((link(HarnessId::ClaudeCode, ANTHROPIC), state));
        }
        if let Some(state) = self.codex_state() {
            found.push((link(HarnessId::Codex, OPENAI), state));
        }
        if let Some(Value::Object(providers)) = read_json(&self.opencode_auth_file) {
            for (provider, entry) in providers {
                let state = match opencode_key(&entry) {
                    Some(_) => KeyState::ApiKey,
                    None => KeyState::OAuthOnly,
                };
                found.push((link(HarnessId::Opencode, &provider), state));
            }
        }
        found
    }

    pub fn read(&self, link: &Link) -> Result<ApiKey, ApiKeyError> {
        let tool = tool_name(link.harness);
        let key = match (link.harness, link.provider.as_str()) {
            (HarnessId::ClaudeCode, ANTHROPIC) => self.claude_key(),
            (HarnessId::Codex, OPENAI) => {
                string_at(&read_json(&self.codex_auth_file), "OPENAI_API_KEY")
            }
            (HarnessId::Opencode, provider) => match read_json(&self.opencode_auth_file) {
                Some(Value::Object(providers)) => providers.get(provider).and_then(opencode_key),
                _ => None,
            },
            _ => return Err(ApiKeyError::NotFound(tool)),
        };
        match key {
            Some(key) => Ok(ApiKey(key)),
            None if self.list().iter().any(|(listed, _)| listed == link) => {
                Err(ApiKeyError::OAuthOnly(tool))
            }
            None => Err(ApiKeyError::NotFound(tool)),
        }
    }

    fn claude_key(&self) -> Option<String> {
        (self.env)("ANTHROPIC_API_KEY")
            .or_else(|| string_at(&read_json(&self.claude_config_file), "primaryApiKey"))
    }

    fn claude_state(&self) -> Option<KeyState> {
        if self.claude_key().is_some() {
            return Some(KeyState::ApiKey);
        }
        read_json(&self.claude_credentials_file)
            .filter(|credentials| credentials.get("claudeAiOauth").is_some())
            .map(|_| KeyState::OAuthOnly)
    }

    fn codex_state(&self) -> Option<KeyState> {
        let auth = read_json(&self.codex_auth_file)?;
        if string_at(&Some(auth.clone()), "OPENAI_API_KEY").is_some() {
            Some(KeyState::ApiKey)
        } else if auth.get("tokens").is_some_and(Value::is_object) {
            Some(KeyState::OAuthOnly)
        } else {
            None
        }
    }
}

fn opencode_key(entry: &Value) -> Option<String> {
    (entry.get("type").and_then(Value::as_str) == Some("api"))
        .then(|| string_at(&Some(entry.clone()), "key"))
        .flatten()
}

fn string_at(value: &Option<Value>, key: &str) -> Option<String> {
    value
        .as_ref()?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn read_json(path: &Path) -> Option<Value> {
    // Checked before opening: opening a FIFO or device would block or read without end.
    if !std::fs::metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_STORE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_STORE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const KEY: &str = "sk-test-fixture-key-123456";

    fn sources(directory: &Path, env: &'static [(&'static str, &'static str)]) -> Sources {
        let env: BTreeMap<_, _> = env.iter().copied().collect();
        Sources {
            claude_config_file: directory.join(".claude.json"),
            claude_credentials_file: directory.join(".claude").join(".credentials.json"),
            codex_auth_file: directory.join(".codex").join("auth.json"),
            opencode_auth_file: directory.join("opencode").join("auth.json"),
            env: Arc::new(move |name| env.get(name).map(|value| (*value).to_owned())),
        }
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, content).expect("write");
    }

    fn snapshot(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(current).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.push((path.clone(), std::fs::read(&path).expect("read")));
                }
            }
        }
        files.sort();
        files
    }

    #[test]
    fn listing_reports_presence_and_oauth_only_without_the_value() {
        let directory = tempfile::tempdir().expect("directory");
        let sources = sources(directory.path(), &[]);
        assert!(sources.list().is_empty());

        write(
            &sources.codex_auth_file,
            &format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}"#),
        );
        write(
            &sources.claude_credentials_file,
            r#"{"claudeAiOauth":{"accessToken":"oauth-token-fixture"}}"#,
        );
        write(
            &sources.opencode_auth_file,
            &format!(
                r#"{{"openrouter":{{"type":"api","key":"{KEY}"}},"github-copilot":{{"type":"oauth","access":"oauth-fixture"}}}}"#
            ),
        );
        let listed = sources.list();
        let state = |harness, provider: &str| {
            listed
                .iter()
                .find(|(link, _)| link.harness == harness && link.provider == provider)
                .map(|(_, state)| *state)
        };
        assert_eq!(state(HarnessId::Codex, OPENAI), Some(KeyState::ApiKey));
        assert_eq!(
            state(HarnessId::ClaudeCode, ANTHROPIC),
            Some(KeyState::OAuthOnly)
        );
        assert_eq!(
            state(HarnessId::Opencode, "openrouter"),
            Some(KeyState::ApiKey)
        );
        assert_eq!(
            state(HarnessId::Opencode, "github-copilot"),
            Some(KeyState::OAuthOnly)
        );
        let rendered = format!("{listed:?}");
        assert!(!rendered.contains(KEY) && !rendered.contains("oauth"));
    }

    #[test]
    fn read_returns_api_keys_and_refuses_oauth_logins() {
        let directory = tempfile::tempdir().expect("directory");
        let with_env = sources(directory.path(), &[("ANTHROPIC_API_KEY", KEY)]);
        write(
            &with_env.codex_auth_file,
            r#"{"OPENAI_API_KEY":null,"tokens":{"access_token":"chatgpt-token-fixture"}}"#,
        );
        write(
            &with_env.claude_credentials_file,
            r#"{"claudeAiOauth":{"accessToken":"oauth-token-fixture"}}"#,
        );
        let claude = Link {
            harness: HarnessId::ClaudeCode,
            provider: ANTHROPIC.into(),
        };
        let codex = Link {
            harness: HarnessId::Codex,
            provider: OPENAI.into(),
        };
        assert_eq!(with_env.read(&claude).expect("env key").expose(), KEY);
        assert_eq!(
            format!("{:?}", with_env.read(&claude).expect("key")),
            "ApiKey(<redacted>)"
        );
        assert_eq!(
            with_env.read(&codex).expect_err("oauth only"),
            ApiKeyError::OAuthOnly("Codex")
        );

        let without_env = sources(directory.path(), &[]);
        assert_eq!(
            without_env.read(&claude).expect_err("oauth only"),
            ApiKeyError::OAuthOnly("Claude Code")
        );
        write(
            &without_env.claude_config_file,
            &format!(r#"{{"primaryApiKey":"{KEY}"}}"#),
        );
        assert_eq!(without_env.read(&claude).expect("file key").expose(), KEY);
        let missing = Link {
            harness: HarnessId::Opencode,
            provider: "none".into(),
        };
        assert_eq!(
            without_env.read(&missing).expect_err("absent"),
            ApiKeyError::NotFound("opencode")
        );
        for error in [
            ApiKeyError::OAuthOnly("Codex"),
            ApiKeyError::NotFound("opencode"),
            ApiKeyError::Unreadable("Claude Code"),
        ] {
            assert!(!error.to_string().contains(KEY));
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_under_the_size_cap_are_read() {
        let directory = tempfile::tempdir().expect("directory");
        let sources = sources(directory.path(), &[]);
        let codex = Link {
            harness: HarnessId::Codex,
            provider: OPENAI.into(),
        };
        std::fs::create_dir_all(sources.codex_auth_file.parent().expect("parent")).expect("dir");
        let fifo = std::ffi::CString::new(sources.codex_auth_file.as_os_str().as_encoded_bytes())
            .expect("path");
        // A FIFO with no writer would block an open forever.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(sources.read(&codex).is_err());
        assert!(sources.list().is_empty());
        std::fs::remove_file(&sources.codex_auth_file).expect("remove");
        let padding = " ".repeat(MAX_STORE_BYTES as usize);
        write(
            &sources.codex_auth_file,
            &format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}{padding}"#),
        );
        assert!(sources.read(&codex).is_err());
    }

    #[test]
    fn a_missing_or_changed_store_fails_closed() {
        let directory = tempfile::tempdir().expect("directory");
        let sources = sources(directory.path(), &[]);
        let codex = Link {
            harness: HarnessId::Codex,
            provider: OPENAI.into(),
        };
        write(
            &sources.codex_auth_file,
            &format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}"#),
        );
        assert!(sources.read(&codex).is_ok());
        write(&sources.codex_auth_file, "{ truncated");
        assert_eq!(
            sources.read(&codex).expect_err("garbled"),
            ApiKeyError::NotFound("Codex")
        );
        std::fs::remove_file(&sources.codex_auth_file).expect("remove");
        assert!(sources.read(&codex).is_err());
        assert!(sources.list().is_empty());
    }

    #[test]
    fn listing_and_reading_never_write_to_a_store() {
        let directory = tempfile::tempdir().expect("directory");
        let sources = sources(directory.path(), &[("ANTHROPIC_API_KEY", KEY)]);
        write(
            &sources.codex_auth_file,
            &format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}"#),
        );
        write(
            &sources.claude_credentials_file,
            r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1}}"#,
        );
        write(
            &sources.opencode_auth_file,
            &format!(r#"{{"openai":{{"type":"api","key":"{KEY}"}}}}"#),
        );
        let before = snapshot(directory.path());
        for (link, _) in sources.list() {
            sources.read(&link).ok();
        }
        assert_eq!(snapshot(directory.path()), before);
    }
}
