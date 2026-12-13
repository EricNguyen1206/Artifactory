use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_HISTORY_ENTRIES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistoryEntry {
    pub connection_id: Uuid,
    pub connection_name: String,
    pub query: String,
    pub executed_at: DateTime<Utc>,
    pub elapsed_ms: u64,
    pub succeeded: bool,
}

pub fn default_history_path() -> PathBuf {
    paths::config_dir().join("db_query_history.json")
}

pub fn load_history(path: &Path) -> Result<Vec<QueryHistoryEntry>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read DB query history {}", path.display()))?;
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let entries: Vec<QueryHistoryEntry> = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse DB query history {}", path.display()))?;
    Ok(entries)
}

pub fn record_query(path: &Path, entry: QueryHistoryEntry) -> Result<Vec<QueryHistoryEntry>> {
    let mut entries = load_history(path).unwrap_or_default();

    let is_duplicate_of_latest = entries.first().is_some_and(|latest| {
        latest.connection_id == entry.connection_id && latest.query == entry.query
    });
    if is_duplicate_of_latest {
        if let Some(latest) = entries.first_mut() {
            *latest = entry;
        }
    } else {
        entries.insert(0, entry);
    }

    entries.truncate(MAX_HISTORY_ENTRIES);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let serialized =
        serde_json::to_string_pretty(&entries).context("failed to serialize DB query history")?;
    fs::write(path, serialized)
        .with_context(|| format!("failed to write DB query history {}", path.display()))?;

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_deduplicates_latest_and_caps_history() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let history_path = temp_dir.path().join("db_query_history.json");
        let connection_id = Uuid::new_v4();

        let first = QueryHistoryEntry {
            connection_id,
            connection_name: "Local PG".to_string(),
            query: "SELECT 1;".to_string(),
            executed_at: Utc::now(),
            elapsed_ms: 5,
            succeeded: true,
        };
        let entries = record_query(&history_path, first)?;
        assert_eq!(entries.len(), 1);

        let duplicate = QueryHistoryEntry {
            connection_id,
            connection_name: "Local PG".to_string(),
            query: "SELECT 1;".to_string(),
            executed_at: Utc::now(),
            elapsed_ms: 3,
            succeeded: true,
        };
        let entries = record_query(&history_path, duplicate)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries.first().map(|entry| entry.elapsed_ms), Some(3));

        let second = QueryHistoryEntry {
            connection_id,
            connection_name: "Local PG".to_string(),
            query: "SELECT 2;".to_string(),
            executed_at: Utc::now(),
            elapsed_ms: 4,
            succeeded: true,
        };
        let entries = record_query(&history_path, second)?;
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries.first().map(|entry| entry.query.as_str()),
            Some("SELECT 2;")
        );

        let reloaded = load_history(&history_path)?;
        assert_eq!(reloaded.len(), 2);
        Ok(())
    }
}
