use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseKind {
    Postgres,
    MySql,
    S3,
    Redis,
    MongoDb,
    Oracle,
}

impl DatabaseKind {
    pub const ALL: [Self; 6] = [
        Self::Postgres,
        Self::MySql,
        Self::S3,
        Self::Redis,
        Self::MongoDb,
        Self::Oracle,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::S3 => "S3",
            Self::Redis => "Redis",
            Self::MongoDb => "MongoDB",
            Self::Oracle => "Oracle",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::Postgres => "PG",
            Self::MySql => "MY",
            Self::S3 => "S3",
            Self::Redis => "RD",
            Self::MongoDb => "MG",
            Self::Oracle => "OR",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Postgres => 5432,
            Self::MySql => 3306,
            Self::S3 => 9000,
            Self::Redis => 6379,
            Self::MongoDb => 27017,
            Self::Oracle => 1521,
        }
    }

    pub fn default_query_placeholder(self) -> &'static str {
        match self {
            Self::Postgres | Self::MySql | Self::Oracle => "SELECT 1;",
            Self::S3 => "LIST <bucket> [prefix]  |  GET <bucket>/<key>  |  HEAD <bucket>/<key>  |  DELETE <bucket>/<key>",
            Self::Redis => "PING  |  GET <key>  |  SCAN 0 MATCH * COUNT 100",
            Self::MongoDb => r#"{"collection": "users", "filter": {}, "limit": 100}"#,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: Uuid,
    pub name: String,
    pub kind: DatabaseKind,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub use_tls: bool,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub path_style: bool,
}

impl ConnectionConfig {
    pub fn new(name: impl Into<String>, kind: DatabaseKind) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            host: match kind {
                DatabaseKind::S3 => String::new(),
                _ => "127.0.0.1".to_string(),
            },
            port: kind.default_port(),
            username: match kind {
                DatabaseKind::Postgres => "postgres".to_string(),
                DatabaseKind::MySql => "root".to_string(),
                _ => String::new(),
            },
            password: String::new(),
            database: String::new(),
            use_tls: matches!(kind, DatabaseKind::S3),
            endpoint: None,
            region: match kind {
                DatabaseKind::S3 => Some("us-east-1".to_string()),
                _ => None,
            },
            path_style: false,
        }
    }

    pub fn summary(&self) -> String {
        match self.kind {
            DatabaseKind::S3 => {
                if let Some(endpoint) = self.endpoint.as_deref().filter(|value| !value.is_empty()) {
                    endpoint.to_string()
                } else {
                    format!(
                        "s3.{}",
                        self.region.as_deref().unwrap_or("us-east-1")
                    )
                }
            }
            _ => {
                if self.database.is_empty() {
                    format!("{}:{}", self.host, self.port)
                } else {
                    format!("{}:{}/{}", self.host, self.port, self.database)
                }
            }
        }
    }
}

pub fn default_connections_path() -> PathBuf {
    paths::config_dir().join("db_connections.json")
}

pub fn load_connections(path: &Path) -> Result<Vec<ConnectionConfig>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read DB connections file {}", path.display()))?;
    if content.trim().is_empty() {
        return Ok(Vec::new());
    }
    let connections: Vec<ConnectionConfig> = serde_json::from_str(&content)
        .with_context(|| format!("failed to parse DB connections file {}", path.display()))?;
    Ok(connections)
}

pub fn save_connections(path: &Path, connections: &[ConnectionConfig]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let serialized = serde_json::to_string_pretty(connections)
        .context("failed to serialize DB connections")?;
    fs::write(path, serialized)
        .with_context(|| format!("failed to write DB connections file {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_connections_file() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let config_path = temp_dir.path().join("db_connections.json");

        assert!(load_connections(&config_path)?.is_empty());

        let mut postgres = ConnectionConfig::new("Local Postgres", DatabaseKind::Postgres);
        postgres.database = "app_dev".to_string();
        let mut s3 = ConnectionConfig::new("Local MinIO", DatabaseKind::S3);
        s3.endpoint = Some("http://127.0.0.1:9000".to_string());
        s3.path_style = true;

        save_connections(&config_path, &[postgres.clone(), s3.clone()])?;
        let loaded = load_connections(&config_path)?;
        assert_eq!(loaded, vec![postgres, s3]);
        Ok(())
    }
}
