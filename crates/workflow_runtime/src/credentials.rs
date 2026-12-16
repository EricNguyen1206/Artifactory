use anyhow::{Result, bail};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    types::Json,
};
use std::{collections::BTreeMap, fmt, path::Path};
use uuid::Uuid;
pub use workflow_core::validation::{
    CredentialField, CredentialFieldKind, CredentialType, Injection,
};

/// `values` is a SQL keyword, so every statement quotes it.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS credentials (id BLOB PRIMARY KEY, profile BLOB NOT NULL, kind TEXT NOT NULL, \"values\" TEXT NOT NULL)";

#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub id: Uuid,
    pub profile: Uuid,
    pub kind: String,
    pub values: BTreeMap<String, String>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credential")
            .field("id", &self.id)
            .field("profile", &self.profile)
            .field("kind", &self.kind)
            .field("values", &format_args!("<{} redacted>", self.values.len()))
            .finish()
    }
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("credentials::Store")
            .finish_non_exhaustive()
    }
}

impl Store {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) fn open_lazy(path: &Path) -> Self {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        Self::new(
            SqlitePoolOptions::new()
                .max_connections(1)
                .connect_lazy_with(options),
        )
    }

    async fn ensure(&self) -> Result<()> {
        sqlx::query(SCHEMA).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn put(&self, credential: &Credential) -> Result<()> {
        self.ensure().await?;
        let result = sqlx::query(
            "INSERT INTO credentials (id, profile, kind, \"values\") VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, \"values\" = excluded.\"values\"
             WHERE credentials.profile = excluded.profile",
        )
        .bind(credential.id)
        .bind(credential.profile)
        .bind(&credential.kind)
        .bind(Json(&credential.values))
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            bail!("credential id belongs to another profile");
        }
        Ok(())
    }

    pub async fn get(&self, profile: Uuid, id: Uuid) -> Result<Option<Credential>> {
        self.ensure().await?;
        let row = sqlx::query_as::<_, (String, Json<BTreeMap<String, String>>)>(
            "SELECT kind, \"values\" FROM credentials WHERE id = ? AND profile = ?",
        )
        .bind(id)
        .bind(profile)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(kind, Json(values))| Credential {
            id,
            profile,
            kind,
            values,
        }))
    }

    pub async fn list(&self, profile: Uuid) -> Result<Vec<Credential>> {
        self.ensure().await?;
        let rows = sqlx::query_as::<_, (Uuid, String, Json<BTreeMap<String, String>>)>(
            "SELECT id, kind, \"values\" FROM credentials WHERE profile = ? ORDER BY id",
        )
        .bind(profile)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, kind, Json(values))| Credential {
                id,
                profile,
                kind,
                values,
            })
            .collect())
    }

    pub async fn delete(&self, profile: Uuid, id: Uuid) -> Result<bool> {
        self.ensure().await?;
        let result = sqlx::query("DELETE FROM credentials WHERE id = ? AND profile = ?")
            .bind(id)
            .bind(profile)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(profile: Uuid, secret: &str) -> Credential {
        Credential {
            id: Uuid::new_v4(),
            profile,
            kind: "api".into(),
            values: BTreeMap::from([("token".into(), secret.into())]),
        }
    }

    #[tokio::test]
    async fn round_trip_is_isolated_per_profile() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open_lazy(&root.path().join("c.db"));
        let (personal, company) = (Uuid::new_v4(), Uuid::new_v4());
        let mine = credential(personal, "s3cret-value");
        store.put(&mine).await?;
        assert_eq!(store.get(personal, mine.id).await?, Some(mine.clone()));
        assert_eq!(store.get(company, mine.id).await?, None);
        assert!(store.list(company).await?.is_empty());
        assert_eq!(store.list(personal).await?, vec![mine.clone()]);

        let hijack = Credential {
            profile: company,
            ..mine.clone()
        };
        let error = store
            .put(&hijack)
            .await
            .expect_err("cross-profile overwrite");
        assert!(error.to_string().contains("profile"));
        assert!(!store.delete(company, mine.id).await?);
        assert!(store.delete(personal, mine.id).await?);
        assert_eq!(store.get(personal, mine.id).await?, None);
        Ok(())
    }

    #[test]
    fn debug_redacts_values() {
        let rendered = format!("{:?}", credential(Uuid::new_v4(), "s3cret-value"));
        assert!(!rendered.contains("s3cret-value"));
    }
}
