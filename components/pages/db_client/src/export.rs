use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::Utc;
use serde_json::{Map, Value};

use crate::driver::QueryResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

pub fn format_as_csv(result: &QueryResult) -> String {
    let mut output = String::new();
    match result {
        QueryResult::Table { columns, rows, .. } => {
            write_csv_row(&mut output, columns.iter().map(String::as_str));
            for row in rows {
                write_csv_row(&mut output, row.iter().map(String::as_str));
            }
        }
        QueryResult::Objects(objects) => {
            write_csv_row(
                &mut output,
                ["type", "key", "size", "last_modified", "etag"].into_iter(),
            );
            for entry in objects {
                let kind = if entry.is_prefix { "prefix" } else { "object" };
                let size_text = entry.size.to_string();
                write_csv_row(
                    &mut output,
                    [
                        kind,
                        entry.key.as_str(),
                        size_text.as_str(),
                        entry.last_modified.as_str(),
                        entry.etag.as_str(),
                    ]
                    .into_iter(),
                );
            }
        }
        QueryResult::Json(value) => {
            write_csv_row(&mut output, ["json"].into_iter());
            let serialized = value.to_string();
            write_csv_row(&mut output, [serialized.as_str()].into_iter());
        }
        QueryResult::Text(text) => {
            write_csv_row(&mut output, ["value"].into_iter());
            write_csv_row(&mut output, [text.as_str()].into_iter());
        }
        QueryResult::AffectedRows(affected) => {
            write_csv_row(&mut output, ["affected_rows"].into_iter());
            let count = affected.to_string();
            write_csv_row(&mut output, [count.as_str()].into_iter());
        }
    }
    output
}

pub fn format_as_json(result: &QueryResult) -> Result<String> {
    let json_value = match result {
        QueryResult::Table { columns, rows, .. } => {
            let objects: Vec<Value> = rows
                .iter()
                .map(|row| {
                    let mut map = Map::with_capacity(columns.len());
                    for (index, column_name) in columns.iter().enumerate() {
                        let cell = row.get(index).cloned().unwrap_or_default();
                        let value = if cell == "NULL" {
                            Value::Null
                        } else {
                            Value::String(cell)
                        };
                        map.insert(column_name.clone(), value);
                    }
                    Value::Object(map)
                })
                .collect();
            Value::Array(objects)
        }
        QueryResult::Objects(objects) => {
            let items: Vec<Value> = objects
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "type": if entry.is_prefix { "prefix" } else { "object" },
                        "key": entry.key,
                        "size": entry.size,
                        "last_modified": entry.last_modified,
                        "etag": entry.etag,
                    })
                })
                .collect();
            Value::Array(items)
        }
        QueryResult::Json(value) => value.clone(),
        QueryResult::Text(text) => serde_json::json!({ "text": text }),
        QueryResult::AffectedRows(affected) => serde_json::json!({ "affected_rows": affected }),
    };

    serde_json::to_string_pretty(&json_value).context("failed to serialize query result as JSON")
}

pub fn default_exports_dir() -> PathBuf {
    paths::data_dir().join("db_exports")
}

pub fn write_export_file(
    exports_dir: &Path,
    connection_name: &str,
    format: ExportFormat,
    result: &QueryResult,
) -> Result<PathBuf> {
    fs::create_dir_all(exports_dir).with_context(|| {
        format!(
            "failed to create export directory {}",
            exports_dir.display()
        )
    })?;

    let safe_name = sanitize_filename(connection_name);
    let timestamp = Utc::now().format("%Y%m%d_%H%M%S");
    let file_path = exports_dir.join(format!("{safe_name}_{timestamp}.{}", format.extension()));

    let content = match format {
        ExportFormat::Csv => format_as_csv(result),
        ExportFormat::Json => format_as_json(result)?,
    };

    fs::write(&file_path, content)
        .with_context(|| format!("failed to write export file {}", file_path.display()))?;
    Ok(file_path)
}

fn write_csv_row<'a>(output: &mut String, fields: impl Iterator<Item = &'a str>) {
    for (index, field) in fields.enumerate() {
        if index > 0 {
            output.push(',');
        }
        let needs_quoting = field.contains(',')
            || field.contains('"')
            || field.contains('\n')
            || field.contains('\r');
        if needs_quoting {
            output.push('"');
            for character in field.chars() {
                if character == '"' {
                    output.push('"');
                }
                output.push(character);
            }
            output.push('"');
        } else {
            output.push_str(field);
        }
    }
    output.push('\n');
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "query_export".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_escapes_commas_quotes_and_newlines() {
        let result = QueryResult::Table {
            columns: vec!["id".to_string(), "note".to_string()],
            rows: vec![
                vec!["1".to_string(), "plain".to_string()],
                vec!["2".to_string(), "hello, \"world\"\nnext".to_string()],
            ],
            truncated: false,
        };
        let csv = format_as_csv(&result);
        assert_eq!(csv, "id,note\n1,plain\n2,\"hello, \"\"world\"\"\nnext\"\n");
    }

    #[test]
    fn json_exports_table_rows_with_nulls() -> Result<()> {
        let result = QueryResult::Table {
            columns: vec!["id".to_string(), "email".to_string()],
            rows: vec![vec!["1".to_string(), "NULL".to_string()]],
            truncated: false,
        };
        let json_text = format_as_json(&result)?;
        let parsed: Value = serde_json::from_str(&json_text)?;
        assert_eq!(parsed, serde_json::json!([{ "id": "1", "email": null }]));
        Ok(())
    }

    #[test]
    fn writes_export_file_to_disk() -> Result<()> {
        let temp_dir = tempfile::tempdir()?;
        let result = QueryResult::AffectedRows(3);
        let path = write_export_file(temp_dir.path(), "Prod / PG", ExportFormat::Json, &result)?;
        assert!(path.exists());
        let content = fs::read_to_string(&path)?;
        assert!(content.contains("\"affected_rows\": 3"));
        Ok(())
    }
}
