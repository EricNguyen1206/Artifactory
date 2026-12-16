use crate::Store;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sqlx::SqlitePool;
use uuid::Uuid;

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS static_data (workflow BLOB NOT NULL, profile BLOB NOT NULL, value TEXT NOT NULL, PRIMARY KEY(workflow, profile))";

const MAX_BYTES: usize = 1024 * 1024;
const SECRET_FRAGMENTS: [&str; 6] = [
    "secret",
    "token",
    "password",
    "apikey",
    "api_key",
    "credential",
];

#[derive(Clone)]
pub struct StaticData {
    pool: SqlitePool,
}

impl StaticData {
    pub async fn open(store: &Store) -> Result<Self> {
        let pool = store.pool();
        sqlx::query(SCHEMA).execute(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn read(&self, workflow: Uuid, profile: Uuid) -> Result<Value> {
        let stored = sqlx::query_scalar::<_, String>(
            "SELECT value FROM static_data WHERE workflow = ? AND profile = ?",
        )
        .bind(workflow)
        .bind(profile)
        .fetch_optional(&self.pool)
        .await?;
        match stored {
            Some(text) => {
                serde_json::from_str(&text).context("stored static data is not valid JSON")
            }
            None => Ok(Value::Object(Default::default())),
        }
    }

    pub async fn write(&self, workflow: Uuid, profile: Uuid, value: Value) -> Result<()> {
        reject_secret_keys(&value, "$")?;
        let text = serde_json::to_string(&value)?;
        if text.len() > MAX_BYTES {
            bail!("static data exceeds {MAX_BYTES} bytes");
        }
        sqlx::query(
            "INSERT INTO static_data (workflow, profile, value) VALUES (?, ?, ?) \
             ON CONFLICT(workflow, profile) DO UPDATE SET value = excluded.value",
        )
        .bind(workflow)
        .bind(profile)
        .bind(text)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn reject_secret_keys(value: &Value, path: &str) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let lower = key.to_ascii_lowercase();
                let child_path = format!("{path}.{key}");
                if SECRET_FRAGMENTS
                    .iter()
                    .any(|fragment| lower.contains(fragment))
                {
                    bail!("static data key `{child_path}` looks like a secret");
                }
                reject_secret_keys(child, &child_path)?;
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                reject_secret_keys(child, &format!("{path}[{index}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn open(root: &tempfile::TempDir) -> Result<StaticData> {
        let store = Store::open(&root.path().join("runs.sqlite")).await?;
        StaticData::open(&store).await
    }

    #[tokio::test]
    async fn static_data_is_partitioned_and_rejects_secrets() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = open(&root).await?;
        let workflow = Uuid::new_v4();
        let personal = Uuid::new_v4();
        let company = Uuid::new_v4();
        data.write(workflow, personal, json!({"cursor": 5})).await?;
        assert_eq!(data.read(workflow, personal).await?, json!({"cursor": 5}));
        assert_eq!(data.read(workflow, company).await?, json!({}));
        assert!(
            data.write(workflow, personal, json!({"apiKey":"abc"}))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn static_data_survives_reopen() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("runs.sqlite");
        let workflow = Uuid::new_v4();
        let profile = Uuid::new_v4();
        {
            let store = Store::open(&path).await?;
            StaticData::open(&store)
                .await?
                .write(workflow, profile, json!({"k":1}))
                .await?;
        }
        let store = Store::open(&path).await?;
        assert_eq!(
            StaticData::open(&store)
                .await?
                .read(workflow, profile)
                .await?,
            json!({"k":1})
        );
        Ok(())
    }

    #[tokio::test]
    async fn rejects_nested_and_array_keys_without_echoing_values() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = open(&root).await?;
        let (workflow, profile) = (Uuid::new_v4(), Uuid::new_v4());
        let nested = data
            .write(workflow, profile, json!({"a": {"nextToken": "hunter2"}}))
            .await;
        let message = format!("{:#}", nested.err().context("nested key accepted")?);
        assert!(message.contains("$.a.nextToken"), "{message}");
        assert!(!message.contains("hunter2"));
        let array = data
            .write(
                workflow,
                profile,
                json!({"a": [{"x": 1}, {"Password": "p"}]}),
            )
            .await;
        assert!(
            format!("{:#}", array.err().context("array key accepted")?).contains("$.a[1].Password")
        );
        assert_eq!(data.read(workflow, profile).await?, json!({}));
        Ok(())
    }

    #[tokio::test]
    async fn rejects_oversize_values() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = open(&root).await?;
        let big = "x".repeat(MAX_BYTES);
        assert!(
            data.write(Uuid::new_v4(), Uuid::new_v4(), json!({"blob": big}))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn overwrite_replaces_and_plain_keys_pass() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = open(&root).await?;
        let (workflow, profile) = (Uuid::new_v4(), Uuid::new_v4());
        data.write(workflow, profile, json!({"cursor": 1, "old": true}))
            .await?;
        data.write(workflow, profile, json!({"cursor": 2})).await?;
        assert_eq!(data.read(workflow, profile).await?, json!({"cursor": 2}));
        Ok(())
    }

    #[tokio::test]
    async fn corrupt_stored_value_is_an_error() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = open(&root).await?;
        let (workflow, profile) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO static_data (workflow, profile, value) VALUES (?, ?, 'not json')")
            .bind(workflow)
            .bind(profile)
            .execute(&data.pool)
            .await?;
        assert!(data.read(workflow, profile).await.is_err());
        Ok(())
    }
}
