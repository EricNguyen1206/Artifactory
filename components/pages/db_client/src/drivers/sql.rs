use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures::TryStreamExt;
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow, PgSslMode};
use sqlx::{Column, Decode, Either, Row, TypeInfo, ValueRef};
use uuid::Uuid;

use crate::connection::ConnectionConfig;
use crate::driver::{BrowserNode, BrowserNodeKind, DatabaseDriver, QueryExecution, QueryResult};

const POOL_MAX_CONNECTIONS: u32 = 5;
const POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

enum SqlPool {
    Postgres(PgPool),
    MySql(MySqlPool),
}

pub struct SqlDriver {
    pool: SqlPool,
}

impl SqlDriver {
    pub async fn connect_postgres(config: &ConnectionConfig) -> Result<Self> {
        let mut options = PgConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.username)
            .password(&config.password)
            .ssl_mode(if config.use_tls {
                PgSslMode::Require
            } else {
                PgSslMode::Prefer
            });

        if !config.database.is_empty() {
            options = options.database(&config.database);
        }

        let pool = PgPoolOptions::new()
            .max_connections(POOL_MAX_CONNECTIONS)
            .acquire_timeout(POOL_ACQUIRE_TIMEOUT)
            .connect_with(options)
            .await
            .context("failed to connect to PostgreSQL")?;

        Ok(Self {
            pool: SqlPool::Postgres(pool),
        })
    }

    pub async fn connect_mysql(config: &ConnectionConfig) -> Result<Self> {
        let mut options = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.username)
            .password(&config.password)
            .ssl_mode(if config.use_tls {
                MySqlSslMode::Required
            } else {
                MySqlSslMode::Preferred
            });

        if !config.database.is_empty() {
            options = options.database(&config.database);
        }

        let pool = MySqlPoolOptions::new()
            .max_connections(POOL_MAX_CONNECTIONS)
            .acquire_timeout(POOL_ACQUIRE_TIMEOUT)
            .connect_with(options)
            .await
            .context("failed to connect to MySQL")?;

        Ok(Self {
            pool: SqlPool::MySql(pool),
        })
    }
}

#[async_trait]
impl DatabaseDriver for SqlDriver {
    async fn test_connection(&self) -> Result<()> {
        match &self.pool {
            SqlPool::Postgres(pool) => {
                sqlx::query("SELECT 1")
                    .execute(pool)
                    .await
                    .context("PostgreSQL connection test failed")?;
            }
            SqlPool::MySql(pool) => {
                sqlx::query("SELECT 1")
                    .execute(pool)
                    .await
                    .context("MySQL connection test failed")?;
            }
        }
        Ok(())
    }

    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>> {
        match &self.pool {
            SqlPool::Postgres(pool) => list_postgres_children(pool, parent).await,
            SqlPool::MySql(pool) => list_mysql_children(pool, parent).await,
        }
    }

    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution> {
        let trimmed_query = normalize_query(query)?;
        let started_at = Instant::now();
        let result = match &self.pool {
            SqlPool::Postgres(pool) => execute_postgres(pool, trimmed_query, max_rows).await?,
            SqlPool::MySql(pool) => execute_mysql(pool, trimmed_query, max_rows).await?,
        };

        Ok(QueryExecution {
            result,
            elapsed: started_at.elapsed(),
        })
    }

    async fn disconnect(&self) -> Result<()> {
        match &self.pool {
            SqlPool::Postgres(pool) => pool.close().await,
            SqlPool::MySql(pool) => pool.close().await,
        }
        Ok(())
    }
}

async fn list_postgres_children(
    pool: &PgPool,
    parent: Option<&BrowserNode>,
) -> Result<Vec<BrowserNode>> {
    match parent {
        None => {
            let schemas: Vec<String> = sqlx::query_scalar(
                "SELECT schema_name \
                 FROM information_schema.schemata \
                 WHERE schema_name NOT IN ('pg_catalog', 'information_schema') \
                   AND schema_name NOT LIKE 'pg_toast%' \
                 ORDER BY schema_name",
            )
            .fetch_all(pool)
            .await
            .context("failed to list PostgreSQL schemas")?;

            Ok(schemas
                .into_iter()
                .map(|schema| BrowserNode {
                    id: format!("schema:{schema}"),
                    label: schema,
                    kind: BrowserNodeKind::Schema,
                    expandable: true,
                    metadata: None,
                    default_query: None,
                })
                .collect())
        }
        Some(node) if node.kind == BrowserNodeKind::Schema => {
            let schema = node.id.strip_prefix("schema:").unwrap_or(&node.label);
            let tables: Vec<(String, String)> = sqlx::query_as(
                "SELECT table_name, table_type \
                 FROM information_schema.tables \
                 WHERE table_schema = $1 \
                 ORDER BY table_name",
            )
            .bind(schema)
            .fetch_all(pool)
            .await
            .with_context(|| format!("failed to list PostgreSQL tables in schema '{schema}'"))?;

            Ok(tables
                .into_iter()
                .map(|(table_name, table_type)| {
                    let kind = table_kind_from_type(&table_type);
                    let default_query = postgres_default_table_query(schema, &table_name);
                    BrowserNode {
                        id: format!("table:{schema}:{table_name}"),
                        label: table_name,
                        kind,
                        expandable: false,
                        metadata: Some(table_type),
                        default_query: Some(default_query),
                    }
                })
                .collect())
        }
        Some(_) => Ok(Vec::new()),
    }
}

async fn list_mysql_children(
    pool: &MySqlPool,
    parent: Option<&BrowserNode>,
) -> Result<Vec<BrowserNode>> {
    match parent {
        None => {
            // CAST ensures UTF-8 string decoding across MySQL/MariaDB collations.
            let databases: Vec<String> = sqlx::query_scalar(
                "SELECT CAST(schema_name AS CHAR) \
                 FROM information_schema.schemata \
                 WHERE schema_name NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys') \
                 ORDER BY schema_name",
            )
            .fetch_all(pool)
            .await
            .context("failed to list MySQL databases")?;

            Ok(databases
                .into_iter()
                .map(|database| BrowserNode {
                    id: format!("db:{database}"),
                    label: database,
                    kind: BrowserNodeKind::Database,
                    expandable: true,
                    metadata: None,
                    default_query: None,
                })
                .collect())
        }
        Some(node) if node.kind == BrowserNodeKind::Database => {
            let database = node.id.strip_prefix("db:").unwrap_or(&node.label);
            let tables: Vec<(String, String)> = sqlx::query_as(
                "SELECT CAST(table_name AS CHAR), CAST(table_type AS CHAR) \
                 FROM information_schema.tables \
                 WHERE table_schema = ? \
                 ORDER BY table_name",
            )
            .bind(database)
            .fetch_all(pool)
            .await
            .with_context(|| format!("failed to list MySQL tables in database '{database}'"))?;

            Ok(tables
                .into_iter()
                .map(|(table_name, table_type)| {
                    let kind = table_kind_from_type(&table_type);
                    let default_query = mysql_default_table_query(database, &table_name);
                    BrowserNode {
                        id: format!("table:{database}:{table_name}"),
                        label: table_name,
                        kind,
                        expandable: false,
                        metadata: Some(table_type),
                        default_query: Some(default_query),
                    }
                })
                .collect())
        }
        Some(_) => Ok(Vec::new()),
    }
}

async fn execute_postgres(pool: &PgPool, query: &str, max_rows: usize) -> Result<QueryResult> {
    let mut stream = sqlx::raw_sql(query).fetch_many(pool);
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut saw_row = false;
    let mut affected_rows: u64 = 0;

    while let Some(item) = stream
        .try_next()
        .await
        .context("PostgreSQL query execution failed")?
    {
        match item {
            Either::Left(query_result) => {
                affected_rows = affected_rows.saturating_add(query_result.rows_affected());
            }
            Either::Right(row) => {
                if !saw_row {
                    saw_row = true;
                    columns = row
                        .columns()
                        .iter()
                        .map(|column| column.name().to_string())
                        .collect();
                }
                if rows.len() >= max_rows {
                    truncated = true;
                    break;
                }
                let values = (0..columns.len())
                    .map(|column_index| format_postgres_value(&row, column_index))
                    .collect();
                rows.push(values);
            }
        }
    }

    if saw_row {
        Ok(QueryResult::Table {
            columns,
            rows,
            truncated,
        })
    } else {
        Ok(QueryResult::AffectedRows(affected_rows))
    }
}

async fn execute_mysql(pool: &MySqlPool, query: &str, max_rows: usize) -> Result<QueryResult> {
    let mut stream = sqlx::raw_sql(query).fetch_many(pool);
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut saw_row = false;
    let mut affected_rows: u64 = 0;

    while let Some(item) = stream
        .try_next()
        .await
        .context("MySQL query execution failed")?
    {
        match item {
            Either::Left(query_result) => {
                affected_rows = affected_rows.saturating_add(query_result.rows_affected());
            }
            Either::Right(row) => {
                if !saw_row {
                    saw_row = true;
                    columns = row
                        .columns()
                        .iter()
                        .map(|column| column.name().to_string())
                        .collect();
                }
                if rows.len() >= max_rows {
                    truncated = true;
                    break;
                }
                let values = (0..columns.len())
                    .map(|column_index| format_mysql_value(&row, column_index))
                    .collect();
                rows.push(values);
            }
        }
    }

    if saw_row {
        Ok(QueryResult::Table {
            columns,
            rows,
            truncated,
        })
    } else {
        Ok(QueryResult::AffectedRows(affected_rows))
    }
}

fn format_postgres_value(row: &PgRow, column_index: usize) -> String {
    let raw_value = match row.try_get_raw(column_index) {
        Ok(value) => value,
        Err(_) => return "<error>".to_string(),
    };
    if raw_value.is_null() {
        return "NULL".to_string();
    }

    let type_name = row
        .columns()
        .get(column_index)
        .map(|column| column.type_info().name())
        .unwrap_or("");

    let decoded = match type_name {
        "BOOL" => row
            .try_get::<bool, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "INT2" => row
            .try_get::<i16, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "INT4" => row
            .try_get::<i32, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "INT8" => row
            .try_get::<i64, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "FLOAT4" => row
            .try_get::<f32, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "FLOAT8" => row
            .try_get::<f64, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "UUID" => row
            .try_get::<Uuid, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "JSON" | "JSONB" => row
            .try_get::<serde_json::Value, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "DATE" => row
            .try_get::<NaiveDate, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TIME" => row
            .try_get::<NaiveTime, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TIMESTAMP" => row
            .try_get::<NaiveDateTime, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TIMESTAMPTZ" => row
            .try_get::<DateTime<Utc>, _>(column_index)
            .ok()
            .map(|value| value.to_rfc3339()),
        "BYTEA" => row
            .try_get::<Vec<u8>, _>(column_index)
            .ok()
            .map(|bytes| format_hex_bytes(&bytes)),
        "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" | "CHAR" | "UNKNOWN" => {
            row.try_get::<String, _>(column_index).ok()
        }
        _ => None,
    };

    if let Some(formatted) = decoded {
        return formatted;
    }

    if let Ok(text) = row.try_get::<String, _>(column_index) {
        return text;
    }

    raw_value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|_| "<binary>".to_string())
}

fn format_mysql_value(row: &MySqlRow, column_index: usize) -> String {
    let raw_value = match row.try_get_raw(column_index) {
        Ok(value) => value,
        Err(_) => return "<error>".to_string(),
    };
    if raw_value.is_null() {
        return "NULL".to_string();
    }

    let type_name = row
        .columns()
        .get(column_index)
        .map(|column| column.type_info().name())
        .unwrap_or("");

    let decoded = match type_name {
        "BOOLEAN" => row
            .try_get::<bool, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TINYINT" => row
            .try_get::<i8, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "SMALLINT" => row
            .try_get::<i16, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "MEDIUMINT" | "INT" => row
            .try_get::<i32, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "BIGINT" => row
            .try_get::<i64, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TINYINT UNSIGNED" => row
            .try_get::<u8, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "SMALLINT UNSIGNED" => row
            .try_get::<u16, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "MEDIUMINT UNSIGNED" | "INT UNSIGNED" => row
            .try_get::<u32, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "BIGINT UNSIGNED" => row
            .try_get::<u64, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "FLOAT" => row
            .try_get::<f32, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "DOUBLE" => row
            .try_get::<f64, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "JSON" => row
            .try_get::<serde_json::Value, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "DATE" => row
            .try_get::<NaiveDate, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TIME" => row
            .try_get::<NaiveTime, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "DATETIME" => row
            .try_get::<NaiveDateTime, _>(column_index)
            .ok()
            .map(|value| value.to_string()),
        "TIMESTAMP" => row
            .try_get::<DateTime<Utc>, _>(column_index)
            .ok()
            .map(|value| value.to_rfc3339()),
        "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" => row
            .try_get::<Vec<u8>, _>(column_index)
            .ok()
            .map(|bytes| format_hex_bytes(&bytes)),
        "CHAR" | "VARCHAR" | "TINYTEXT" | "TEXT" | "MEDIUMTEXT" | "LONGTEXT" | "ENUM" | "SET" => {
            row.try_get::<String, _>(column_index).ok()
        }
        _ => None,
    };

    if let Some(formatted) = decoded {
        return formatted;
    }

    if let Ok(text) = row.try_get::<String, _>(column_index) {
        return text;
    }

    <&str as Decode<sqlx::MySql>>::decode(raw_value)
        .map(str::to_string)
        .unwrap_or_else(|_| "<binary>".to_string())
}

fn normalize_query(query: &str) -> Result<&str> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        bail!("Query cannot be empty");
    }
    Ok(trimmed)
}

fn table_kind_from_type(table_type: &str) -> BrowserNodeKind {
    if table_type.eq_ignore_ascii_case("VIEW") {
        BrowserNodeKind::View
    } else {
        BrowserNodeKind::Table
    }
}

fn quote_postgres_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn quote_mysql_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

fn postgres_default_table_query(schema: &str, table: &str) -> String {
    format!(
        "SELECT * FROM {}.{} LIMIT 100;",
        quote_postgres_identifier(schema),
        quote_postgres_identifier(table)
    )
}

fn mysql_default_table_query(database: &str, table: &str) -> String {
    format!(
        "SELECT * FROM {}.{} LIMIT 100;",
        quote_mysql_identifier(database),
        quote_mysql_identifier(table)
    )
}

fn format_hex_bytes(bytes: &[u8]) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(2 + bytes.len() * 2);
    output.push_str("0x");
    for &byte in bytes {
        output.push(HEX_DIGITS[usize::from(byte >> 4)] as char);
        output.push(HEX_DIGITS[usize::from(byte & 0x0f)] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_postgres_identifier_escapes_double_quotes() {
        assert_eq!(quote_postgres_identifier("users"), "\"users\"");
        assert_eq!(quote_postgres_identifier("user\"data"), "\"user\"\"data\"");
    }

    #[test]
    fn quote_mysql_identifier_escapes_backticks() {
        assert_eq!(quote_mysql_identifier("orders"), "`orders`");
        assert_eq!(quote_mysql_identifier("my`table"), "`my``table`");
    }

    #[test]
    fn default_table_queries_format_identifiers() {
        assert_eq!(
            postgres_default_table_query("public", "users"),
            "SELECT * FROM \"public\".\"users\" LIMIT 100;"
        );
        assert_eq!(
            mysql_default_table_query("app_db", "orders"),
            "SELECT * FROM `app_db`.`orders` LIMIT 100;"
        );
    }

    #[test]
    fn table_kind_classifies_views_and_tables() {
        assert_eq!(table_kind_from_type("VIEW"), BrowserNodeKind::View);
        assert_eq!(table_kind_from_type("view"), BrowserNodeKind::View);
        assert_eq!(table_kind_from_type("BASE TABLE"), BrowserNodeKind::Table);
        assert_eq!(table_kind_from_type("TABLE"), BrowserNodeKind::Table);
    }

    #[test]
    fn format_hex_bytes_encodes_binary_values() {
        assert_eq!(format_hex_bytes(&[]), "0x");
        assert_eq!(format_hex_bytes(&[0x00, 0x0a, 0xff]), "0x000aff");
    }

    #[test]
    fn normalize_query_rejects_empty_and_whitespace() {
        assert!(normalize_query("").is_err());
        assert!(normalize_query("   \n\t  ").is_err());
        assert_eq!(normalize_query("  SELECT 1;  ").ok(), Some("SELECT 1;"));
    }
}
