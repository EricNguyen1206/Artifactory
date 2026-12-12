use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use async_trait::async_trait;
use futures::TryStreamExt as _;
use mongodb::bson::{Document, doc};
use mongodb::options::ClientOptions;
use serde::Deserialize;

use crate::connection::{ConnectionConfig, DatabaseKind};
use crate::driver::{BrowserNode, BrowserNodeKind, DatabaseDriver, QueryExecution, QueryResult};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct MongoDriver {
    client: mongodb::Client,
    default_database: Option<String>,
}

impl MongoDriver {
    pub async fn connect(config: &ConnectionConfig) -> Result<Self> {
        let uri = build_connection_uri(config)?;
        let mut options = ClientOptions::parse(&uri)
            .await
            .context("failed to parse MongoDB connection URI")?;
        options.connect_timeout = Some(CONNECT_TIMEOUT);
        options.server_selection_timeout = Some(CONNECT_TIMEOUT);

        let default_database = non_empty_trimmed(&config.database)
            .map(ToOwned::to_owned)
            .or_else(|| {
                options
                    .default_database
                    .as_deref()
                    .and_then(non_empty_trimmed)
                    .map(ToOwned::to_owned)
            });

        let client = mongodb::Client::with_options(options)
            .context("failed to create MongoDB client")?;

        let ping_database = default_database.as_deref().unwrap_or("admin");
        client
            .database(ping_database)
            .run_command(doc! { "ping": 1 })
            .await
            .with_context(|| format!("failed to ping MongoDB database `{ping_database}`"))?;

        Ok(Self {
            client,
            default_database,
        })
    }
}

#[async_trait]
impl DatabaseDriver for MongoDriver {
    async fn test_connection(&self) -> Result<()> {
        let ping_database = self.default_database.as_deref().unwrap_or("admin");
        self.client
            .database(ping_database)
            .run_command(doc! { "ping": 1 })
            .await
            .with_context(|| format!("MongoDB ping failed on database `{ping_database}`"))?;
        Ok(())
    }

    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>> {
        match parent {
            None => {
                let database_names = match self.client.list_database_names().await {
                    Ok(names) => {
                        let non_system: Vec<String> = names
                            .iter()
                            .filter(|name| !matches!(name.as_str(), "admin" | "local" | "config"))
                            .cloned()
                            .collect();
                        let mut filtered = if non_system.is_empty() {
                            names
                        } else {
                            non_system
                        };
                        if let Some(default_database) = &self.default_database
                            && !filtered.iter().any(|name| name == default_database)
                        {
                            filtered.push(default_database.clone());
                        }
                        filtered.sort();
                        filtered
                    }
                    Err(error) => {
                        // Fall back to the configured default database when the user lacks
                        // cluster-wide `listDatabases` privileges (common on Atlas).
                        if let Some(default_database) = &self.default_database {
                            vec![default_database.clone()]
                        } else {
                            return Err(error).context("failed to list MongoDB databases");
                        }
                    }
                };

                Ok(database_names
                    .into_iter()
                    .map(|database_name| BrowserNode {
                        id: format!("db:{database_name}"),
                        label: database_name,
                        kind: BrowserNodeKind::Database,
                        expandable: true,
                        metadata: None,
                        default_query: None,
                    })
                    .collect())
            }
            Some(node) if node.kind == BrowserNodeKind::Database => {
                let database_name = &node.label;
                let mut collection_names = self
                    .client
                    .database(database_name)
                    .list_collection_names()
                    .await
                    .with_context(|| {
                        format!("failed to list collections in MongoDB database `{database_name}`")
                    })?;
                collection_names.sort();

                Ok(collection_names
                    .into_iter()
                    .map(|collection_name| BrowserNode {
                        id: format!("coll:{database_name}:{collection_name}"),
                        label: collection_name.clone(),
                        kind: BrowserNodeKind::Collection,
                        expandable: false,
                        metadata: Some(database_name.clone()),
                        default_query: Some(format!(
                            "{{\n  \"database\": \"{database_name}\",\n  \"collection\": \"{collection_name}\",\n  \"filter\": {{}},\n  \"limit\": 100\n}}"
                        )),
                    })
                    .collect())
            }
            Some(_) => Ok(Vec::new()),
        }
    }

    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution> {
        let started_at = Instant::now();
        let parsed = parse_query_spec(query, self.default_database.as_deref())?;
        let database = self.client.database(&parsed.database);

        let result = match parsed.mode {
            MongoQueryMode::Command { command } => {
                let response = database
                    .run_command(command)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to run MongoDB command on database `{}`",
                            parsed.database
                        )
                    })?;
                let json_value = serde_json::to_value(&response)
                    .context("failed to serialize MongoDB command response to JSON")?;
                QueryResult::Json(json_value)
            }
            MongoQueryMode::Aggregate {
                collection: collection_name,
                pipeline,
                limit,
            } => {
                let effective_limit = limit.unwrap_or(max_rows).min(max_rows);
                if effective_limit == 0 {
                    QueryResult::Json(serde_json::Value::Array(Vec::new()))
                } else {
                    let collection = database.collection::<Document>(&collection_name);
                    let cursor = collection
                        .aggregate(pipeline)
                        .await
                        .with_context(|| {
                            format!(
                                "failed to run MongoDB aggregation on `{}.{collection_name}`",
                                parsed.database
                            )
                        })?;
                    let documents = collect_cursor_documents(cursor, effective_limit).await?;
                    QueryResult::Json(serde_json::Value::Array(documents))
                }
            }
            MongoQueryMode::Find {
                collection: collection_name,
                filter,
                sort,
                projection,
                limit,
            } => {
                let effective_limit = limit.unwrap_or(max_rows).min(max_rows);
                // MongoDB interprets `limit(0)` as unlimited, so short-circuit when 0 rows are requested.
                if effective_limit == 0 {
                    QueryResult::Json(serde_json::Value::Array(Vec::new()))
                } else {
                    let collection = database.collection::<Document>(&collection_name);
                    let limit_i64 = i64::try_from(effective_limit).unwrap_or(i64::MAX);
                    let mut find_action = collection.find(filter).limit(limit_i64);
                    if let Some(sort_document) = sort {
                        find_action = find_action.sort(sort_document);
                    }
                    if let Some(projection_document) = projection {
                        find_action = find_action.projection(projection_document);
                    }
                    let cursor = find_action.await.with_context(|| {
                        format!(
                            "failed to query MongoDB collection `{}.{collection_name}`",
                            parsed.database
                        )
                    })?;
                    let documents = collect_cursor_documents(cursor, effective_limit).await?;
                    QueryResult::Json(serde_json::Value::Array(documents))
                }
            }
        };

        Ok(QueryExecution {
            result,
            elapsed: started_at.elapsed(),
        })
    }

    async fn disconnect(&self) -> Result<()> {
        self.client.clone().shutdown().await;
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct MongoQuerySpec {
    database: Option<String>,
    collection: Option<String>,
    filter: Option<serde_json::Value>,
    sort: Option<serde_json::Value>,
    projection: Option<serde_json::Value>,
    limit: Option<usize>,
    pipeline: Option<Vec<serde_json::Value>>,
    command: Option<serde_json::Value>,
}

#[derive(Debug, PartialEq)]
enum MongoQueryMode {
    Find {
        collection: String,
        filter: Document,
        sort: Option<Document>,
        projection: Option<Document>,
        limit: Option<usize>,
    },
    Aggregate {
        collection: String,
        pipeline: Vec<Document>,
        limit: Option<usize>,
    },
    Command {
        command: Document,
    },
}

#[derive(Debug, PartialEq)]
struct ParsedMongoQuery {
    database: String,
    mode: MongoQueryMode,
}

fn parse_query_spec(query: &str, default_database: Option<&str>) -> Result<ParsedMongoQuery> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        bail!(
            "MongoDB query cannot be empty; expected a JSON object such as {{\"collection\": \"users\", \"filter\": {{}}, \"limit\": 100}}"
        );
    }

    let spec: MongoQuerySpec =
        serde_json::from_str(trimmed).context("failed to parse MongoDB query as JSON")?;

    let database = spec
        .database
        .as_deref()
        .and_then(non_empty_trimmed)
        .or_else(|| default_database.and_then(non_empty_trimmed))
        .map(ToOwned::to_owned)
        .context(
            "MongoDB query requires a \"database\" field (or a default database configured on the connection)",
        )?;

    if let Some(command_value) = spec.command {
        let command = json_value_to_document(command_value, "command")?;
        return Ok(ParsedMongoQuery {
            database,
            mode: MongoQueryMode::Command { command },
        });
    }

    let collection = spec
        .collection
        .as_deref()
        .and_then(non_empty_trimmed)
        .map(ToOwned::to_owned)
        .context("MongoDB query requires a \"collection\" field (unless \"command\" is provided)")?;

    if let Some(pipeline_values) = spec.pipeline {
        let mut pipeline = Vec::with_capacity(pipeline_values.len());
        for (stage_index, stage_value) in pipeline_values.into_iter().enumerate() {
            let stage_document =
                json_value_to_document(stage_value, &format!("pipeline[{stage_index}]"))?;
            pipeline.push(stage_document);
        }
        return Ok(ParsedMongoQuery {
            database,
            mode: MongoQueryMode::Aggregate {
                collection,
                pipeline,
                limit: spec.limit,
            },
        });
    }

    let filter = match spec.filter {
        Some(filter_value) => json_value_to_document(filter_value, "filter")?,
        None => Document::new(),
    };
    let sort = spec
        .sort
        .map(|sort_value| json_value_to_document(sort_value, "sort"))
        .transpose()?;
    let projection = spec
        .projection
        .map(|projection_value| json_value_to_document(projection_value, "projection"))
        .transpose()?;

    Ok(ParsedMongoQuery {
        database,
        mode: MongoQueryMode::Find {
            collection,
            filter,
            sort,
            projection,
            limit: spec.limit,
        },
    })
}

fn json_value_to_document(value: serde_json::Value, field_name: &str) -> Result<Document> {
    if !value.is_object() {
        bail!("MongoDB \"{field_name}\" must be a JSON object");
    }
    serde_json::from_value::<Document>(value)
        .with_context(|| format!("failed to convert MongoDB \"{field_name}\" to BSON document"))
}

async fn collect_cursor_documents(
    mut cursor: mongodb::Cursor<Document>,
    limit: usize,
) -> Result<Vec<serde_json::Value>> {
    let mut documents = Vec::new();
    while documents.len() < limit {
        let Some(document) = cursor
            .try_next()
            .await
            .context("failed to read document from MongoDB cursor")?
        else {
            break;
        };
        let json_value = serde_json::to_value(&document)
            .context("failed to serialize BSON document to JSON")?;
        documents.push(json_value);
    }
    Ok(documents)
}

fn non_empty_trimmed(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn build_connection_uri(config: &ConnectionConfig) -> Result<String> {
    let host = config.host.trim();
    if host.is_empty() {
        bail!("MongoDB host is required");
    }
    if host.starts_with("mongodb://") || host.starts_with("mongodb+srv://") {
        return Ok(host.to_string());
    }

    let port = if config.port == 0 {
        DatabaseKind::MongoDb.default_port()
    } else {
        config.port
    };

    let mut uri = String::from("mongodb://");
    if !config.username.is_empty() {
        uri.push_str(&percent_encode_component(&config.username));
        if !config.password.is_empty() {
            uri.push(':');
            uri.push_str(&percent_encode_component(&config.password));
        }
        uri.push('@');
    }

    uri.push_str(host);
    uri.push(':');
    uri.push_str(&port.to_string());

    if let Some(database) = non_empty_trimmed(&config.database) {
        uri.push('/');
        uri.push_str(&percent_encode_component(database));
    }

    if config.use_tls {
        uri.push_str("?tls=true");
    }

    Ok(uri)
}

fn percent_encode_component(input: &str) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX_DIGITS[usize::from(byte >> 4)] as char);
            encoded.push(HEX_DIGITS[usize::from(byte & 0x0F)] as char);
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_uri_plain_host_and_port() -> Result<()> {
        let config = ConnectionConfig::new("Local Mongo", DatabaseKind::MongoDb);
        assert_eq!(build_connection_uri(&config)?, "mongodb://127.0.0.1:27017");
        Ok(())
    }

    #[test]
    fn build_uri_with_auth_special_chars_and_database() -> Result<()> {
        let mut config = ConnectionConfig::new("Prod Mongo", DatabaseKind::MongoDb);
        config.host = "mongo.example.com".to_string();
        config.port = 27018;
        config.username = "admin@corp".to_string();
        config.password = "p@ss:w/ord%1#?".to_string();
        config.database = "app_prod".to_string();

        assert_eq!(
            build_connection_uri(&config)?,
            "mongodb://admin%40corp:p%40ss%3Aw%2Ford%251%23%3F@mongo.example.com:27018/app_prod"
        );
        Ok(())
    }

    #[test]
    fn build_uri_with_tls() -> Result<()> {
        let mut config = ConnectionConfig::new("TLS Mongo", DatabaseKind::MongoDb);
        config.host = "secure.example.com".to_string();
        config.database = "analytics".to_string();
        config.use_tls = true;

        assert_eq!(
            build_connection_uri(&config)?,
            "mongodb://secure.example.com:27017/analytics?tls=true"
        );
        Ok(())
    }

    #[test]
    fn build_uri_passthrough_for_preformatted_srv_host() -> Result<()> {
        let mut config = ConnectionConfig::new("Atlas", DatabaseKind::MongoDb);
        config.host =
            "mongodb+srv://user:secret@cluster0.example.mongodb.net/app?retryWrites=true"
                .to_string();
        config.use_tls = true;

        assert_eq!(
            build_connection_uri(&config)?,
            "mongodb+srv://user:secret@cluster0.example.mongodb.net/app?retryWrites=true"
        );
        Ok(())
    }

    #[test]
    fn parse_find_query_with_filter_sort_projection_and_limit() -> Result<()> {
        let query = r#"{
            "database": "shop",
            "collection": "orders",
            "filter": { "status": "paid" },
            "sort": { "created_at": -1 },
            "projection": { "total": 1, "_id": 0 },
            "limit": 25
        }"#;

        let parsed = parse_query_spec(query, None)?;
        assert_eq!(parsed.database, "shop");
        match parsed.mode {
            MongoQueryMode::Find {
                collection,
                filter,
                sort,
                projection,
                limit,
            } => {
                assert_eq!(collection, "orders");
                assert_eq!(
                    serde_json::to_value(&filter)?,
                    serde_json::json!({ "status": "paid" })
                );
                assert_eq!(
                    serde_json::to_value(&sort)?,
                    serde_json::json!({ "created_at": -1 })
                );
                assert_eq!(
                    serde_json::to_value(&projection)?,
                    serde_json::json!({ "total": 1, "_id": 0 })
                );
                assert_eq!(limit, Some(25));
            }
            other => bail!("expected Find mode, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn parse_aggregate_pipeline_query_uses_default_database() -> Result<()> {
        let query = r#"{
            "collection": "events",
            "pipeline": [
                { "$match": { "active": true } },
                { "$limit": 10 }
            ],
            "limit": 50
        }"#;

        let parsed = parse_query_spec(query, Some("telemetry"))?;
        assert_eq!(parsed.database, "telemetry");
        match parsed.mode {
            MongoQueryMode::Aggregate {
                collection,
                pipeline,
                limit,
            } => {
                assert_eq!(collection, "events");
                assert_eq!(
                    serde_json::to_value(&pipeline)?,
                    serde_json::json!([
                        { "$match": { "active": true } },
                        { "$limit": 10 }
                    ])
                );
                assert_eq!(limit, Some(50));
            }
            other => bail!("expected Aggregate mode, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn parse_raw_command_query() -> Result<()> {
        let query = r#"{
            "database": "admin",
            "command": { "ping": 1 }
        }"#;

        let parsed = parse_query_spec(query, None)?;
        assert_eq!(parsed.database, "admin");
        match parsed.mode {
            MongoQueryMode::Command { command } => {
                assert_eq!(
                    serde_json::to_value(&command)?,
                    serde_json::json!({ "ping": 1 })
                );
            }
            other => bail!("expected Command mode, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn parse_query_errors_when_database_or_collection_missing() {
        let missing_database = parse_query_spec(r#"{ "collection": "users" }"#, None);
        assert!(missing_database.is_err());

        let missing_collection =
            parse_query_spec(r#"{ "database": "app", "filter": {} }"#, None);
        assert!(missing_collection.is_err());
    }
}
