use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use async_trait::async_trait;
use url::Url;

use crate::connection::{ConnectionConfig, DatabaseKind};
use crate::driver::{BrowserNode, BrowserNodeKind, DatabaseDriver, QueryExecution, QueryResult};

const SCAN_BATCH_COUNT: usize = 200;
const MAX_SCANNED_KEYS: usize = 200;
const MAX_SCAN_ITERATIONS: usize = 50;

pub struct RedisDriver {
    connection: redis::aio::ConnectionManager,
}

impl RedisDriver {
    pub async fn connect(config: &ConnectionConfig) -> Result<Self> {
        let connection_url = build_redis_url(config)?;
        let client = redis::Client::open(connection_url).context("failed to open Redis client")?;
        let mut connection = redis::aio::ConnectionManager::new(client)
            .await
            .context("failed to connect to Redis")?;
        redis::cmd("PING")
            .query_async::<String>(&mut connection)
            .await
            .context("Redis PING failed")?;
        Ok(Self { connection })
    }
}

#[async_trait]
impl DatabaseDriver for RedisDriver {
    async fn test_connection(&self) -> Result<()> {
        let mut connection = self.connection.clone();
        redis::cmd("PING")
            .query_async::<String>(&mut connection)
            .await
            .context("Redis PING failed")?;
        Ok(())
    }

    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>> {
        let mut connection = self.connection.clone();
        match parent {
            None => {
                let keys = scan_keys(&mut connection, "*").await?;
                Ok(group_keys_into_nodes(&keys, ""))
            }
            Some(node) if node.kind == BrowserNodeKind::KeyGroup => {
                let Some(prefix) = node.id.strip_prefix("prefix:") else {
                    return Ok(Vec::new());
                };
                let pattern = format!("{prefix}*");
                let keys = scan_keys(&mut connection, &pattern).await?;
                Ok(group_keys_into_nodes(&keys, prefix))
            }
            Some(_) => Ok(Vec::new()),
        }
    }

    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution> {
        let tokens = tokenize_command(query)?;
        let Some((command_name, arguments)) = tokens.split_first() else {
            bail!("Redis command cannot be empty");
        };
        let started_at = Instant::now();
        let mut connection = self.connection.clone();

        if command_name.eq_ignore_ascii_case("INSPECT") {
            let [key] = arguments else {
                bail!("usage: INSPECT <key>");
            };
            let result = inspect_key(&mut connection, key, max_rows).await?;
            return Ok(QueryExecution {
                result,
                elapsed: started_at.elapsed(),
            });
        }

        let mut command = redis::cmd(command_name);
        for argument in arguments {
            command.arg(argument);
        }
        let value: redis::Value = command
            .query_async(&mut connection)
            .await
            .with_context(|| format!("Redis command `{command_name}` failed"))?;

        Ok(QueryExecution {
            result: redis_value_to_query_result(&value, max_rows),
            elapsed: started_at.elapsed(),
        })
    }

    async fn disconnect(&self) -> Result<()> {
        Ok(())
    }
}

fn build_redis_url(config: &ConnectionConfig) -> Result<String> {
    let scheme = if config.use_tls { "rediss" } else { "redis" };
    let host = config.host.trim();
    if host.is_empty() {
        bail!("Redis host cannot be empty");
    }
    let port = if config.port == 0 {
        DatabaseKind::Redis.default_port()
    } else {
        config.port
    };
    let host_for_url = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };

    let mut parsed_url = Url::parse(&format!("{scheme}://{host_for_url}:{port}"))
        .context("failed to build Redis URL")?;

    if !config.username.is_empty() {
        parsed_url
            .set_username(&config.username)
            .map_err(|()| anyhow::anyhow!("failed to encode Redis username in URL"))?;
    }
    if !config.password.is_empty() {
        parsed_url
            .set_password(Some(&config.password))
            .map_err(|()| anyhow::anyhow!("failed to encode Redis password in URL"))?;
    }

    let database_index = if config.database.trim().is_empty() {
        0
    } else {
        config
            .database
            .trim()
            .parse::<u32>()
            .with_context(|| format!("invalid Redis database index `{}`", config.database))?
    };
    parsed_url.set_path(&format!("/{database_index}"));

    Ok(parsed_url.into())
}

async fn scan_keys(
    connection: &mut redis::aio::ConnectionManager,
    pattern: &str,
) -> Result<Vec<String>> {
    let mut cursor = "0".to_string();
    let mut collected_keys = Vec::new();
    let mut seen_keys = HashSet::new();

    for _ in 0..MAX_SCAN_ITERATIONS {
        let (next_cursor, batch): (String, Vec<String>) = redis::cmd("SCAN")
            .arg(&cursor)
            .arg("MATCH")
            .arg(pattern)
            .arg("COUNT")
            .arg(SCAN_BATCH_COUNT)
            .query_async(connection)
            .await
            .with_context(|| format!("Redis SCAN failed for pattern `{pattern}`"))?;

        for key in batch {
            if seen_keys.insert(key.clone()) {
                collected_keys.push(key);
                if collected_keys.len() >= MAX_SCANNED_KEYS {
                    return Ok(collected_keys);
                }
            }
        }

        if next_cursor == "0" {
            break;
        }
        cursor = next_cursor;
    }

    Ok(collected_keys)
}

fn group_keys_into_nodes(keys: &[String], current_prefix: &str) -> Vec<BrowserNode> {
    let mut group_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut leaf_keys: BTreeSet<String> = BTreeSet::new();

    for key in keys {
        let Some(remainder) = key.strip_prefix(current_prefix) else {
            continue;
        };
        if let Some((segment, _rest)) = remainder.split_once(':') {
            let group_prefix = format!("{current_prefix}{segment}:");
            *group_counts.entry(group_prefix).or_insert(0) += 1;
        } else {
            leaf_keys.insert(key.clone());
        }
    }

    let mut nodes = Vec::with_capacity(group_counts.len() + leaf_keys.len());

    for (group_prefix, count) in group_counts {
        let metadata = if count == 1 {
            "1 key".to_string()
        } else {
            format!("{count} keys")
        };
        nodes.push(BrowserNode {
            id: format!("prefix:{group_prefix}"),
            label: format!("{group_prefix}*"),
            kind: BrowserNodeKind::KeyGroup,
            expandable: true,
            metadata: Some(metadata),
            default_query: Some(format!("SCAN 0 MATCH {group_prefix}* COUNT 100")),
        });
    }

    for key in leaf_keys {
        let formatted_key = format_command_argument(&key);
        nodes.push(BrowserNode {
            id: format!("key:{key}"),
            label: key,
            kind: BrowserNodeKind::Key,
            expandable: false,
            metadata: None,
            default_query: Some(format!("INSPECT {formatted_key}")),
        });
    }

    nodes
}

fn format_command_argument(argument: &str) -> String {
    if argument.is_empty()
        || argument
            .chars()
            .any(|character| character.is_whitespace() || character == '"' || character == '\'')
    {
        let escaped = argument.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        argument.to_string()
    }
}

async fn inspect_key(
    connection: &mut redis::aio::ConnectionManager,
    key: &str,
    max_rows: usize,
) -> Result<QueryResult> {
    let key_type: String = redis::cmd("TYPE")
        .arg(key)
        .query_async(connection)
        .await
        .with_context(|| format!("Redis TYPE failed for key `{key}`"))?;

    let ttl: i64 = redis::cmd("TTL")
        .arg(key)
        .query_async(connection)
        .await
        .with_context(|| format!("Redis TTL failed for key `{key}`"))?;

    let (value, truncated) = match key_type.as_str() {
        "none" => (serde_json::Value::Null, false),
        "string" => {
            let raw_value: redis::Value = redis::cmd("GET")
                .arg(key)
                .query_async(connection)
                .await
                .with_context(|| format!("Redis GET failed for key `{key}`"))?;
            (redis_value_to_json(&raw_value), false)
        }
        "hash" => {
            let raw_value: redis::Value = redis::cmd("HGETALL")
                .arg(key)
                .query_async(connection)
                .await
                .with_context(|| format!("Redis HGETALL failed for key `{key}`"))?;
            hash_value_to_json(&raw_value, max_rows)
        }
        "list" => {
            if max_rows == 0 {
                (serde_json::Value::Array(Vec::new()), false)
            } else {
                let raw_items: Vec<redis::Value> = redis::cmd("LRANGE")
                    .arg(key)
                    .arg(0_i64)
                    .arg(max_rows as i64)
                    .query_async(connection)
                    .await
                    .with_context(|| format!("Redis LRANGE failed for key `{key}`"))?;
                let truncated = raw_items.len() > max_rows;
                let items = raw_items
                    .iter()
                    .take(max_rows)
                    .map(redis_value_to_json)
                    .collect();
                (serde_json::Value::Array(items), truncated)
            }
        }
        "set" => {
            let raw_items: Vec<redis::Value> = redis::cmd("SMEMBERS")
                .arg(key)
                .query_async(connection)
                .await
                .with_context(|| format!("Redis SMEMBERS failed for key `{key}`"))?;
            let truncated = raw_items.len() > max_rows;
            let items = raw_items
                .iter()
                .take(max_rows)
                .map(redis_value_to_json)
                .collect();
            (serde_json::Value::Array(items), truncated)
        }
        "zset" => {
            if max_rows == 0 {
                (serde_json::Value::Array(Vec::new()), false)
            } else {
                let raw_value: redis::Value = redis::cmd("ZRANGE")
                    .arg(key)
                    .arg(0_i64)
                    .arg(max_rows as i64)
                    .arg("WITHSCORES")
                    .query_async(connection)
                    .await
                    .with_context(|| format!("Redis ZRANGE failed for key `{key}`"))?;
                zset_value_to_json(&raw_value, max_rows)
            }
        }
        other => (
            serde_json::Value::String(format!("unsupported Redis type `{other}`")),
            false,
        ),
    };

    let mut payload = serde_json::Map::new();
    payload.insert(
        "key".to_string(),
        serde_json::Value::String(key.to_string()),
    );
    payload.insert("type".to_string(), serde_json::Value::String(key_type));
    payload.insert("ttl".to_string(), serde_json::json!(ttl));
    if truncated {
        payload.insert("truncated".to_string(), serde_json::Value::Bool(true));
    }
    payload.insert("value".to_string(), value);

    Ok(QueryResult::Json(serde_json::Value::Object(payload)))
}

fn hash_value_to_json(value: &redis::Value, max_rows: usize) -> (serde_json::Value, bool) {
    let mut map = serde_json::Map::new();
    match value {
        redis::Value::Map(entries) => {
            let truncated = entries.len() > max_rows;
            for (field, field_value) in entries.iter().take(max_rows) {
                map.insert(format_redis_value(field), redis_value_to_json(field_value));
            }
            (serde_json::Value::Object(map), truncated)
        }
        redis::Value::Array(items) => {
            // RESP2 returns HGETALL as a flat alternating [field, value, ...] array.
            let pair_count = items.len() / 2;
            let truncated = pair_count > max_rows;
            for pair in items.chunks_exact(2).take(max_rows) {
                if let [field, field_value] = pair {
                    map.insert(format_redis_value(field), redis_value_to_json(field_value));
                }
            }
            (serde_json::Value::Object(map), truncated)
        }
        other => (redis_value_to_json(other), false),
    }
}

fn zset_value_to_json(value: &redis::Value, max_rows: usize) -> (serde_json::Value, bool) {
    let mut entries = Vec::new();
    match value {
        redis::Value::Array(items) => {
            let is_nested_pairs = items
                .first()
                .is_some_and(|first| matches!(first, redis::Value::Array(pair) if pair.len() == 2));
            if is_nested_pairs {
                let truncated = items.len() > max_rows;
                for item in items.iter().take(max_rows) {
                    if let redis::Value::Array(pair) = item {
                        if let [member, score] = pair.as_slice() {
                            entries.push(serde_json::json!({
                                "member": redis_value_to_json(member),
                                "score": redis_value_to_json(score),
                            }));
                        }
                    }
                }
                (serde_json::Value::Array(entries), truncated)
            } else {
                let pair_count = items.len() / 2;
                let truncated = pair_count > max_rows;
                for pair in items.chunks_exact(2).take(max_rows) {
                    if let [member, score] = pair {
                        entries.push(serde_json::json!({
                            "member": redis_value_to_json(member),
                            "score": redis_value_to_json(score),
                        }));
                    }
                }
                (serde_json::Value::Array(entries), truncated)
            }
        }
        other => (redis_value_to_json(other), false),
    }
}

#[derive(Clone, Copy)]
enum QuoteMode {
    Single,
    Double,
}

fn tokenize_command(input: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut quote_mode: Option<QuoteMode> = None;
    let mut characters = input.chars().peekable();

    while let Some(character) = characters.next() {
        match quote_mode {
            None => match character {
                whitespace if whitespace.is_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                '"' => {
                    quote_mode = Some(QuoteMode::Double);
                    has_token = true;
                }
                '\'' => {
                    quote_mode = Some(QuoteMode::Single);
                    has_token = true;
                }
                '\\' => {
                    let Some(escaped) = characters.next() else {
                        bail!("unterminated escape sequence in Redis command");
                    };
                    current.push(escaped);
                    has_token = true;
                }
                _ => {
                    current.push(character);
                    has_token = true;
                }
            },
            Some(QuoteMode::Double) => match character {
                '"' => {
                    quote_mode = None;
                }
                '\\' => {
                    let Some(escaped) = characters.next() else {
                        bail!("unclosed double quote in Redis command");
                    };
                    match escaped {
                        'n' => current.push('\n'),
                        'r' => current.push('\r'),
                        't' => current.push('\t'),
                        '"' => current.push('"'),
                        '\\' => current.push('\\'),
                        other => current.push(other),
                    }
                }
                _ => current.push(character),
            },
            Some(QuoteMode::Single) => match character {
                '\'' => {
                    quote_mode = None;
                }
                '\\' => match characters.peek().copied() {
                    Some('\'') | Some('\\') => {
                        if let Some(escaped) = characters.next() {
                            current.push(escaped);
                        }
                    }
                    Some(_) => current.push('\\'),
                    None => bail!("unclosed single quote in Redis command"),
                },
                _ => current.push(character),
            },
        }
    }

    match quote_mode {
        Some(QuoteMode::Double) => bail!("unclosed double quote in Redis command"),
        Some(QuoteMode::Single) => bail!("unclosed single quote in Redis command"),
        None => {}
    }

    if has_token {
        tokens.push(current);
    }

    if tokens.is_empty() {
        bail!("Redis command cannot be empty");
    }

    Ok(tokens)
}

fn redis_value_to_query_result(value: &redis::Value, max_rows: usize) -> QueryResult {
    match value {
        redis::Value::Nil => QueryResult::Text("(nil)".to_string()),
        redis::Value::Int(number) => QueryResult::Text(number.to_string()),
        redis::Value::Double(number) => QueryResult::Text(number.to_string()),
        redis::Value::Boolean(flag) => QueryResult::Text(flag.to_string()),
        redis::Value::Okay => QueryResult::Text("OK".to_string()),
        redis::Value::SimpleString(text) => QueryResult::Text(text.clone()),
        redis::Value::BulkString(bytes) => QueryResult::Text(format_bytes(bytes)),
        redis::Value::VerbatimString { text, .. } => QueryResult::Text(text.clone()),
        redis::Value::Attribute { data, .. } => redis_value_to_query_result(data, max_rows),
        redis::Value::Map(entries) => {
            let truncated = entries.len() > max_rows;
            let rows = entries
                .iter()
                .take(max_rows)
                .map(|(field, field_value)| {
                    vec![format_redis_value(field), format_redis_value(field_value)]
                })
                .collect();
            QueryResult::Table {
                columns: vec!["field".to_string(), "value".to_string()],
                rows,
                truncated,
            }
        }
        redis::Value::Array(items) | redis::Value::Set(items) => {
            let truncated = items.len() > max_rows;
            let rows = items
                .iter()
                .take(max_rows)
                .enumerate()
                .map(|(index, item)| vec![index.to_string(), format_redis_value(item)])
                .collect();
            QueryResult::Table {
                columns: vec!["index".to_string(), "value".to_string()],
                rows,
                truncated,
            }
        }
        other => QueryResult::Text(format!("{other:?}")),
    }
}

fn format_redis_value(value: &redis::Value) -> String {
    match value {
        redis::Value::Nil => "(nil)".to_string(),
        redis::Value::Int(number) => number.to_string(),
        redis::Value::Double(number) => number.to_string(),
        redis::Value::Boolean(flag) => flag.to_string(),
        redis::Value::Okay => "OK".to_string(),
        redis::Value::SimpleString(text) => text.clone(),
        redis::Value::BulkString(bytes) => format_bytes(bytes),
        redis::Value::VerbatimString { text, .. } => text.clone(),
        redis::Value::Attribute { data, .. } => format_redis_value(data),
        redis::Value::Array(items) | redis::Value::Set(items) => {
            let formatted: Vec<String> = items.iter().map(format_redis_value).collect();
            format!("[{}]", formatted.join(", "))
        }
        redis::Value::Map(entries) => {
            let formatted: Vec<String> = entries
                .iter()
                .map(|(field, field_value)| {
                    format!(
                        "{}: {}",
                        format_redis_value(field),
                        format_redis_value(field_value)
                    )
                })
                .collect();
            format!("{{{}}}", formatted.join(", "))
        }
        other => format!("{other:?}"),
    }
}

fn redis_value_to_json(value: &redis::Value) -> serde_json::Value {
    match value {
        redis::Value::Nil => serde_json::Value::Null,
        redis::Value::Int(number) => serde_json::json!(number),
        redis::Value::Double(number) => serde_json::json!(number),
        redis::Value::Boolean(flag) => serde_json::Value::Bool(*flag),
        redis::Value::Okay => serde_json::Value::String("OK".to_string()),
        redis::Value::SimpleString(text) => serde_json::Value::String(text.clone()),
        redis::Value::BulkString(bytes) => serde_json::Value::String(format_bytes(bytes)),
        redis::Value::VerbatimString { text, .. } => serde_json::Value::String(text.clone()),
        redis::Value::Attribute { data, .. } => redis_value_to_json(data),
        redis::Value::Array(items) | redis::Value::Set(items) => {
            serde_json::Value::Array(items.iter().map(redis_value_to_json).collect())
        }
        redis::Value::Map(entries) => {
            let map = entries
                .iter()
                .map(|(field, field_value)| {
                    (format_redis_value(field), redis_value_to_json(field_value))
                })
                .collect();
            serde_json::Value::Object(map)
        }
        other => serde_json::Value::String(format!("{other:?}")),
    }
}

fn format_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
            let mut output = String::with_capacity(2 + bytes.len() * 2);
            output.push_str("0x");
            for &byte in bytes {
                output.push(HEX_DIGITS[(byte >> 4) as usize] as char);
                output.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
            }
            output
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_plain_and_quoted_commands() -> Result<()> {
        assert_eq!(tokenize_command("PING")?, vec!["PING"]);
        assert_eq!(
            tokenize_command("SET counter 42 EX 60")?,
            vec!["SET", "counter", "42", "EX", "60"]
        );
        assert_eq!(
            tokenize_command(r#"SET "my key" 'hello world'"#)?,
            vec!["SET", "my key", "hello world"]
        );
        assert_eq!(
            tokenize_command(r#"SET greeting "say \"hello\"" 'it\'s fine'"#)?,
            vec!["SET", "greeting", "say \"hello\"", "it's fine"]
        );
        assert_eq!(
            tokenize_command(r#"SET empty """#)?,
            vec!["SET", "empty", ""]
        );
        Ok(())
    }

    #[test]
    fn tokenize_rejects_empty_and_unclosed_quotes() {
        assert!(tokenize_command("").is_err());
        assert!(tokenize_command("   \t  ").is_err());
        assert!(tokenize_command(r#"GET "unclosed"#).is_err());
        assert!(tokenize_command("GET 'unclosed").is_err());
        assert!(tokenize_command(r"GET trailing\").is_err());
    }

    #[test]
    fn build_redis_url_variants() -> Result<()> {
        let mut plain = ConnectionConfig::new("Local Redis", DatabaseKind::Redis);
        assert_eq!(build_redis_url(&plain)?, "redis://127.0.0.1:6379/0");

        plain.use_tls = true;
        plain.host = "cache.example.com".to_string();
        plain.port = 6380;
        assert_eq!(
            build_redis_url(&plain)?,
            "rediss://cache.example.com:6380/0"
        );

        let mut password_only = ConnectionConfig::new("Auth Redis", DatabaseKind::Redis);
        password_only.password = "s@cr:t".to_string();
        assert_eq!(
            build_redis_url(&password_only)?,
            "redis://:s%40cr%3At@127.0.0.1:6379/0"
        );

        let mut acl = ConnectionConfig::new("ACL Redis", DatabaseKind::Redis);
        acl.username = "alice".to_string();
        acl.password = "p@ss".to_string();
        acl.database = "3".to_string();
        assert_eq!(
            build_redis_url(&acl)?,
            "redis://alice:p%40ss@127.0.0.1:6379/3"
        );

        let mut invalid_database = ConnectionConfig::new("Bad DB", DatabaseKind::Redis);
        invalid_database.database = "not_a_number".to_string();
        assert!(build_redis_url(&invalid_database).is_err());

        Ok(())
    }

    #[test]
    fn group_keys_into_prefixes_and_leaves() {
        let keys = vec![
            "user:1".to_string(),
            "user:2".to_string(),
            "session:abc".to_string(),
            "standalone".to_string(),
        ];

        let root_nodes = group_keys_into_nodes(&keys, "");
        assert_eq!(root_nodes.len(), 3);

        assert_eq!(root_nodes[0].id, "prefix:session:");
        assert_eq!(root_nodes[0].label, "session:*");
        assert_eq!(root_nodes[0].kind, BrowserNodeKind::KeyGroup);
        assert!(root_nodes[0].expandable);
        assert_eq!(
            root_nodes[0].default_query.as_deref(),
            Some("SCAN 0 MATCH session:* COUNT 100")
        );

        assert_eq!(root_nodes[1].id, "prefix:user:");
        assert_eq!(root_nodes[1].label, "user:*");
        assert_eq!(root_nodes[1].kind, BrowserNodeKind::KeyGroup);
        assert_eq!(root_nodes[1].metadata.as_deref(), Some("2 keys"));
        assert!(root_nodes[1].expandable);
        assert_eq!(
            root_nodes[1].default_query.as_deref(),
            Some("SCAN 0 MATCH user:* COUNT 100")
        );

        assert_eq!(root_nodes[2].id, "key:standalone");
        assert_eq!(root_nodes[2].label, "standalone");
        assert_eq!(root_nodes[2].kind, BrowserNodeKind::Key);
        assert!(!root_nodes[2].expandable);
        assert_eq!(
            root_nodes[2].default_query.as_deref(),
            Some("INSPECT standalone")
        );
    }

    #[test]
    fn group_nested_prefixes_under_key_group() {
        let keys = vec![
            "user:1".to_string(),
            "user:profile:1".to_string(),
            "user:profile:2".to_string(),
        ];

        let children = group_keys_into_nodes(&keys, "user:");
        assert_eq!(children.len(), 2);

        assert_eq!(children[0].id, "prefix:user:profile:");
        assert_eq!(children[0].label, "user:profile:*");
        assert_eq!(children[0].kind, BrowserNodeKind::KeyGroup);
        assert!(children[0].expandable);

        assert_eq!(children[1].id, "key:user:1");
        assert_eq!(children[1].label, "user:1");
        assert_eq!(children[1].kind, BrowserNodeKind::Key);
        assert!(!children[1].expandable);
        assert_eq!(children[1].default_query.as_deref(), Some("INSPECT user:1"));
    }
}
