//! Credentials that point at an API key another tool already holds (Claude Code, Codex,
//! opencode). Wu stores nothing but a per-profile consent flag: the credential id is derived
//! from the tool and provider, listing only checks that a key exists, and the broker reads the
//! key at request time. The key is never written to Wu's keyring, database, graph or logs.

use crate::{allowlist::write_atomic, broker::AllowedEndpoint, credentials::Injection};
use agent_harness::{
    HarnessId,
    api_keys::{self, KeyState, Link, Sources},
};
use anyhow::{Result, bail};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const NAMESPACE: Uuid = Uuid::from_u128(0x5f0c_a1d3_7e42_4b8a_9c61_2d7e_3a90_b1f4);
const CONSENT_DIRECTORY: &str = "linked_consent";

/// What the credential selector shows for one linked credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: Uuid,
    pub label: String,
    /// Stable tool name used by `allow`.
    pub tool: &'static str,
    pub has_api_key: bool,
    pub allowed: bool,
}

pub fn tool_slug(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => "claude-code",
        HarnessId::Codex => "codex",
        HarnessId::Opencode => "opencode",
        HarnessId::Antigravity => "antigravity",
    }
}

pub fn id(link: &Link) -> Uuid {
    Uuid::new_v5(
        &NAMESPACE,
        format!("{}:{}", tool_slug(link.harness), link.provider).as_bytes(),
    )
}

/// Built-in hosts of the providers whose API host is fixed. A provider reached through
/// opencode has none, because opencode does not expose one: the profile allowlist must name it.
pub fn default_domains(link: &Link) -> Vec<AllowedEndpoint> {
    let host = match (link.harness, link.provider.as_str()) {
        (HarnessId::ClaudeCode, api_keys::ANTHROPIC) => "https://api.anthropic.com",
        (HarnessId::Codex, api_keys::OPENAI) => "https://api.openai.com",
        _ => return Vec::new(),
    };
    AllowedEndpoint::parse(host).into_iter().collect()
}

pub fn injection(link: &Link) -> (Injection, &'static str) {
    if link.provider == api_keys::ANTHROPIC {
        (Injection::Header("x-api-key".into()), "value")
    } else {
        (Injection::Bearer, "token")
    }
}

pub fn list(sources: &Sources, root: &Path, profile: Uuid) -> Vec<Entry> {
    let consented = consented(root, profile);
    sources
        .list()
        .into_iter()
        .map(|(link, state)| {
            let has_api_key = state == KeyState::ApiKey;
            let tool = api_keys::tool_name(link.harness);
            let label = match (link.harness, has_api_key) {
                (HarnessId::Opencode, true) => format!("{tool} · {}", link.provider),
                (HarnessId::Opencode, false) => {
                    format!("{tool} · {} · no API key", link.provider)
                }
                (_, true) => format!("{tool} · API key"),
                (_, false) => format!("{tool} · no API key"),
            };
            Entry {
                id: id(&link),
                label,
                tool: tool_slug(link.harness),
                has_api_key,
                allowed: consented.iter().any(|slug| slug == tool_slug(link.harness)),
            }
        })
        .collect()
}

pub(crate) fn find(sources: &Sources, wanted: Uuid) -> Option<Link> {
    sources
        .list()
        .into_iter()
        .map(|(link, _)| link)
        .find(|link| id(link) == wanted)
}

fn consent_path(root: &Path, profile: Uuid) -> PathBuf {
    root.join(CONSENT_DIRECTORY).join(format!("{profile}.json"))
}

fn consented(root: &Path, profile: Uuid) -> Vec<String> {
    fs::read(consent_path(root, profile))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn is_allowed(root: &Path, profile: Uuid, harness: HarnessId) -> bool {
    consented(root, profile)
        .iter()
        .any(|slug| slug == tool_slug(harness))
}

/// Records that the user agreed to let this profile's workflows read the tool's credentials.
pub fn allow(root: &Path, profile: Uuid, tool: &str) -> Result<()> {
    let known = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Opencode].map(tool_slug);
    if !known.contains(&tool) {
        bail!("{tool} has no credentials to link");
    }
    let mut slugs = consented(root, profile);
    if !slugs.iter().any(|slug| slug == tool) {
        slugs.push(tool.to_owned());
    }
    write_atomic(&consent_path(root, profile), &serde_json::to_vec(&slugs)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const KEY: &str = "sk-linked-fixture-key-98765";

    pub(crate) fn fixture_sources(directory: &Path) -> Sources {
        Sources {
            claude_config_file: directory.join(".claude.json"),
            claude_credentials_file: directory.join(".claude").join(".credentials.json"),
            codex_auth_file: directory.join(".codex").join("auth.json"),
            opencode_auth_file: directory.join("opencode").join("auth.json"),
            env: Arc::new(|_| None),
        }
    }

    pub(crate) fn write(path: &Path, content: &str) -> Result<()> {
        fs::create_dir_all(path.parent().ok_or_else(|| anyhow::anyhow!("parent"))?)?;
        fs::write(path, content)?;
        Ok(())
    }

    #[test]
    fn listing_labels_credentials_and_tracks_consent_per_profile() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = tempfile::tempdir()?;
        let sources = fixture_sources(home.path());
        write(
            &sources.codex_auth_file,
            &format!(r#"{{"OPENAI_API_KEY":"{KEY}"}}"#),
        )?;
        write(
            &sources.claude_credentials_file,
            r#"{"claudeAiOauth":{"accessToken":"oauth-fixture"}}"#,
        )?;
        write(
            &sources.opencode_auth_file,
            &format!(r#"{{"openrouter":{{"type":"api","key":"{KEY}"}}}}"#),
        )?;
        let (personal, company) = (Uuid::new_v4(), Uuid::new_v4());
        let entries = list(&sources, root.path(), personal);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Claude Code · no API key",
                "Codex · API key",
                "opencode · openrouter"
            ]
        );
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.has_api_key)
                .collect::<Vec<_>>(),
            [false, true, true]
        );
        assert!(entries.iter().all(|entry| !entry.allowed));
        assert!(!format!("{entries:?}").contains(KEY));

        allow(root.path(), personal, "codex")?;
        let allowed = |profile| {
            list(&sources, root.path(), profile)
                .into_iter()
                .filter(|entry| entry.allowed)
                .map(|entry| entry.tool)
                .collect::<Vec<_>>()
        };
        assert_eq!(allowed(personal), ["codex"]);
        assert!(allowed(company).is_empty());
        assert!(allow(root.path(), personal, "../etc").is_err());
        Ok(())
    }

    #[test]
    fn ids_are_stable_and_defaults_cover_only_the_fixed_hosts() -> Result<()> {
        let codex = Link {
            harness: HarnessId::Codex,
            provider: "openai".into(),
        };
        assert_eq!(id(&codex), id(&codex.clone()));
        assert_ne!(
            id(&codex),
            id(&Link {
                harness: HarnessId::Opencode,
                provider: "openai".into()
            })
        );
        assert_eq!(
            default_domains(&codex),
            vec![AllowedEndpoint::parse("https://api.openai.com")?]
        );
        let opencode = Link {
            harness: HarnessId::Opencode,
            provider: "openai".into(),
        };
        assert!(default_domains(&opencode).is_empty());
        Ok(())
    }
}
