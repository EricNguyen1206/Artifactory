use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;

use crate::connection::ConnectionConfig;
use crate::driver::{BrowserNode, BrowserNodeKind, DatabaseDriver, QueryExecution, QueryResult};

pub struct OracleDriver {
    connection: Arc<Mutex<oracle::Connection>>,
}

impl OracleDriver {
    pub async fn connect(config: &ConnectionConfig) -> Result<Self> {
        let username = config.username.clone();
        let password = config.password.clone();
        let connect_string = build_connect_string(config);

        let connection = tokio::task::spawn_blocking(move || {
            oracle::Connection::connect(&username, &password, &connect_string)
                .map_err(|error| anyhow!("{}", format_oracle_connect_error(&error.to_string())))
        })
        .await
        .context("Oracle connection task failed")??;

        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }
}

#[async_trait]
impl DatabaseDriver for OracleDriver {
    async fn test_connection(&self) -> Result<()> {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let guard = lock_connection(&connection)?;
            let rows = guard
                .query("SELECT 1 FROM DUAL", &[])
                .context("Oracle connection test failed")?;
            for row_result in rows {
                row_result.context("Oracle connection test failed")?;
            }
            Ok(())
        })
        .await
        .context("Oracle connection test task failed")?
    }

    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>> {
        let connection = self.connection.clone();
        match parent {
            None => tokio::task::spawn_blocking(move || {
                let guard = lock_connection(&connection)?;
                list_oracle_schemas(&guard)
            })
            .await
            .context("Oracle schema listing task failed")?,
            Some(node) if node.kind == BrowserNodeKind::Schema => {
                let owner = node
                    .id
                    .strip_prefix("schema:")
                    .unwrap_or(&node.label)
                    .to_string();
                tokio::task::spawn_blocking(move || {
                    let guard = lock_connection(&connection)?;
                    list_oracle_schema_objects(&guard, &owner)
                })
                .await
                .context("Oracle table listing task failed")?
            }
            Some(_) => Ok(Vec::new()),
        }
    }

    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution> {
        let cleaned_sql = normalize_query(query)?.to_string();
        let started_at = Instant::now();
        let connection = self.connection.clone();

        let result = tokio::task::spawn_blocking(move || -> Result<QueryResult> {
            let guard = lock_connection(&connection)?;
            let mut statement = guard
                .statement(&cleaned_sql)
                .build()
                .context("failed to prepare Oracle statement")?;

            if statement.is_query() {
                let rows_result = statement
                    .query(&[])
                    .context("Oracle query execution failed")?;
                let columns: Vec<String> = rows_result
                    .column_info()
                    .iter()
                    .map(|column| column.name().to_string())
                    .collect();
                let column_count = columns.len();

                let mut rows = Vec::new();
                let mut truncated = false;
                for row_result in rows_result {
                    let row = row_result.context("failed to fetch Oracle row")?;
                    if rows.len() >= max_rows {
                        truncated = true;
                        break;
                    }
                    let mut values = Vec::with_capacity(column_count);
                    for column_index in 0..column_count {
                        let formatted = match row.get::<usize, Option<String>>(column_index) {
                            Ok(Some(value)) => value,
                            Ok(None) => "NULL".to_string(),
                            Err(_) => "<binary>".to_string(),
                        };
                        values.push(formatted);
                    }
                    rows.push(values);
                }

                Ok(QueryResult::Table {
                    columns,
                    rows,
                    truncated,
                })
            } else {
                statement
                    .execute(&[])
                    .context("Oracle statement execution failed")?;
                let affected = statement.row_count().unwrap_or(0);
                Ok(QueryResult::AffectedRows(affected))
            }
        })
        .await
        .context("Oracle query execution task failed")??;

        Ok(QueryExecution {
            result,
            elapsed: started_at.elapsed(),
        })
    }

    async fn disconnect(&self) -> Result<()> {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let guard = lock_connection(&connection)?;
            match guard.close() {
                Ok(()) => Ok(()),
                Err(error) if is_already_closed_error(&error.to_string()) => Ok(()),
                Err(error) => Err(error).context("failed to close Oracle connection"),
            }
        })
        .await
        .context("Oracle disconnect task failed")?
    }
}

fn lock_connection(
    connection: &Mutex<oracle::Connection>,
) -> Result<MutexGuard<'_, oracle::Connection>> {
    connection
        .lock()
        .map_err(|_| anyhow!("Oracle connection mutex was poisoned"))
}

fn list_oracle_schemas(connection: &oracle::Connection) -> Result<Vec<BrowserNode>> {
    let rows = connection
        .query(
            "SELECT DISTINCT OWNER FROM ALL_TABLES \
             WHERE OWNER NOT IN ('SYS','SYSTEM','OUTLN','XDB','WMSYS','CTXSYS','MDSYS',\
             'ORDSYS','ORDDATA','APEX_PUBLIC_USER','DBSNMP','GSMADMIN_INTERNAL','OJVMSYS',\
             'APPQOSSYS','AUDSYS','DVSYS','LBACSYS') \
             ORDER BY OWNER",
            &[],
        )
        .context("failed to list Oracle schemas")?;

    let mut schemas = Vec::new();
    for row_result in rows {
        let row = row_result.context("failed to read Oracle schema row")?;
        let owner: String = row.get(0).context("failed to decode Oracle schema owner")?;
        schemas.push(BrowserNode {
            id: format!("schema:{owner}"),
            label: owner,
            kind: BrowserNodeKind::Schema,
            expandable: true,
            metadata: None,
            default_query: None,
        });
    }

    if schemas.is_empty() {
        let fallback_rows = connection
            .query("SELECT USER FROM DUAL", &[])
            .context("failed to query current Oracle user")?;
        for row_result in fallback_rows {
            let row = row_result.context("failed to read current Oracle user row")?;
            let current_user: Option<String> =
                row.get(0).context("failed to decode current Oracle user")?;
            if let Some(owner) = current_user.filter(|value| !value.is_empty()) {
                schemas.push(BrowserNode {
                    id: format!("schema:{owner}"),
                    label: owner,
                    kind: BrowserNodeKind::Schema,
                    expandable: true,
                    metadata: None,
                    default_query: None,
                });
            }
        }
    }

    Ok(schemas)
}

fn list_oracle_schema_objects(
    connection: &oracle::Connection,
    owner: &str,
) -> Result<Vec<BrowserNode>> {
    let rows = connection
        .query(
            "SELECT TABLE_NAME, 'TABLE' AS KIND FROM ALL_TABLES WHERE OWNER = :1 \
             UNION ALL \
             SELECT VIEW_NAME, 'VIEW' AS KIND FROM ALL_VIEWS WHERE OWNER = :2 \
             ORDER BY 1",
            &[&owner, &owner],
        )
        .with_context(|| format!("failed to list Oracle tables in schema '{owner}'"))?;

    let mut objects = Vec::new();
    for row_result in rows {
        let row = row_result.context("failed to read Oracle table row")?;
        let name: String = row.get(0).context("failed to decode Oracle object name")?;
        let kind_label: String = row.get(1).context("failed to decode Oracle object kind")?;
        let kind = if kind_label.eq_ignore_ascii_case("VIEW") {
            BrowserNodeKind::View
        } else {
            BrowserNodeKind::Table
        };
        let default_query = oracle_default_table_query(owner, &name);
        objects.push(BrowserNode {
            id: format!("table:{owner}:{name}"),
            label: name,
            kind,
            expandable: false,
            metadata: Some(kind_label),
            default_query: Some(default_query),
        });
    }

    Ok(objects)
}

fn build_connect_string(config: &ConnectionConfig) -> String {
    let host = config.host.trim();
    if host.contains('/') || host.contains('(') {
        return host.to_string();
    }
    let service = config.database.trim();
    if service.is_empty() {
        format!("{host}:{}", config.port)
    } else {
        format!("{host}:{}/{service}", config.port)
    }
}

fn normalize_query(query: &str) -> Result<&str> {
    let trimmed = query.trim();
    // Oracle OCI/ODPI-C rejects a trailing semicolon on SQL statements.
    let cleaned = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
    if cleaned.is_empty() {
        bail!("Query cannot be empty");
    }
    Ok(cleaned)
}

fn quote_oracle_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn quote_qualified_identifier(owner: &str, name: &str) -> String {
    format!(
        "{}.{}",
        quote_oracle_identifier(owner),
        quote_oracle_identifier(name)
    )
}

fn oracle_default_table_query(owner: &str, name: &str) -> String {
    format!(
        "SELECT * FROM {} FETCH FIRST 100 ROWS ONLY",
        quote_qualified_identifier(owner, name)
    )
}

fn format_oracle_connect_error(error_message: &str) -> String {
    let lower = error_message.to_ascii_lowercase();
    if lower.contains("dpi-1047")
        || lower.contains("libclntsh")
        || lower.contains("oracle client library")
    {
        format!(
            "Oracle Instant Client library could not be loaded ({error_message}). \
             Install Oracle Instant Client and set LD_LIBRARY_PATH (Linux), \
             DYLD_LIBRARY_PATH (macOS), or PATH (Windows)."
        )
    } else {
        format!("failed to connect to Oracle: {error_message}")
    }
}

fn is_already_closed_error(error_message: &str) -> bool {
    let lower = error_message.to_ascii_lowercase();
    lower.contains("dpi-1010")
        || lower.contains("not connected")
        || lower.contains("already closed")
        || lower.contains("connection is closed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::DatabaseKind;

    #[test]
    fn build_connect_string_formats_standard_easy_connect() {
        let mut config = ConnectionConfig::new("Local Oracle", DatabaseKind::Oracle);
        config.host = "db.example.com".to_string();
        config.port = 1521;
        config.database = "ORCLPDB1".to_string();

        assert_eq!(
            build_connect_string(&config),
            "db.example.com:1521/ORCLPDB1"
        );
    }

    #[test]
    fn build_connect_string_preserves_preformatted_tns_and_easy_connect() {
        let mut easy_connect = ConnectionConfig::new("Easy Connect", DatabaseKind::Oracle);
        easy_connect.host = "db.example.com:1522/FREEPDB1".to_string();
        easy_connect.database = "IGNORED".to_string();
        assert_eq!(
            build_connect_string(&easy_connect),
            "db.example.com:1522/FREEPDB1"
        );

        let mut tns = ConnectionConfig::new("TNS", DatabaseKind::Oracle);
        tns.host = "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=ORCL)))".to_string();
        assert_eq!(build_connect_string(&tns), tns.host);
    }

    #[test]
    fn build_connect_string_handles_empty_service() {
        let mut config = ConnectionConfig::new("No Service", DatabaseKind::Oracle);
        config.host = "127.0.0.1".to_string();
        config.port = 1521;
        config.database = "   ".to_string();

        assert_eq!(build_connect_string(&config), "127.0.0.1:1521");
    }

    #[test]
    fn normalize_query_strips_single_trailing_semicolon_and_rejects_empty() {
        assert_eq!(
            normalize_query("  SELECT 1 FROM DUAL;  ").ok(),
            Some("SELECT 1 FROM DUAL")
        );
        assert_eq!(
            normalize_query("SELECT 'a;b' FROM DUAL").ok(),
            Some("SELECT 'a;b' FROM DUAL")
        );
        assert!(normalize_query("").is_err());
        assert!(normalize_query("   \n\t  ").is_err());
        assert!(normalize_query(" ; ").is_err());
    }

    #[test]
    fn quote_identifiers_and_default_table_query_escape_double_quotes() {
        assert_eq!(
            quote_qualified_identifier("HR", "EMPLOYEES"),
            "\"HR\".\"EMPLOYEES\""
        );
        assert_eq!(
            quote_qualified_identifier("MY\"SCHEMA", "EMP\"DATA"),
            "\"MY\"\"SCHEMA\".\"EMP\"\"DATA\""
        );
        assert_eq!(
            oracle_default_table_query("HR", "EMPLOYEES"),
            "SELECT * FROM \"HR\".\"EMPLOYEES\" FETCH FIRST 100 ROWS ONLY"
        );
    }

    #[test]
    fn format_oracle_connect_error_adds_instant_client_hint_for_dpi_1047() {
        let dpi_message = format_oracle_connect_error(
            "DPI-1047: Cannot locate a 64-bit Oracle Client library: \"libclntsh.so: cannot open shared object file\"",
        );
        assert!(dpi_message.contains("Oracle Instant Client"));
        assert!(dpi_message.contains("LD_LIBRARY_PATH"));
        assert!(dpi_message.contains("DYLD_LIBRARY_PATH"));
        assert!(dpi_message.contains("PATH"));

        let other_message = format_oracle_connect_error("ORA-01017: invalid username/password");
        assert_eq!(
            other_message,
            "failed to connect to Oracle: ORA-01017: invalid username/password"
        );
    }
}
