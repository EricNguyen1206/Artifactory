use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_ROWS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserNodeKind {
    Database,
    Schema,
    Table,
    View,
    Collection,
    Bucket,
    Prefix,
    Object,
    KeyGroup,
    Key,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserNode {
    pub id: String,
    pub label: String,
    pub kind: BrowserNodeKind,
    pub expandable: bool,
    pub metadata: Option<String>,
    pub default_query: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEntry {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
    pub etag: String,
    pub is_prefix: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueryResult {
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        truncated: bool,
    },
    Json(serde_json::Value),
    Objects(Vec<ObjectEntry>),
    Text(String),
    AffectedRows(u64),
}

impl QueryResult {
    pub fn row_count(&self) -> usize {
        match self {
            Self::Table { rows, .. } => rows.len(),
            Self::Objects(entries) => entries.len(),
            Self::Json(_) | Self::Text(_) => 1,
            Self::AffectedRows(_) => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueryExecution {
    pub result: QueryResult,
    pub elapsed: Duration,
}

#[async_trait]
pub trait DatabaseDriver: Send + Sync {
    async fn test_connection(&self) -> Result<()>;
    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>>;
    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution>;
    async fn disconnect(&self) -> Result<()>;
}
