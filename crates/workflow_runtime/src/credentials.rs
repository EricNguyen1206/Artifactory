use crate::broker::AllowedEndpoint;
use anyhow::{Context, Result, bail};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    types::Json,
};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::Path,
    sync::{Arc, Mutex},
};
use uuid::Uuid;
pub use workflow_core::validation::{
    CredentialField, CredentialFieldKind, CredentialType, Injection,
};

/// The four injection kinds a node can reference. Header and query names are fixed per
/// type because `Injection` carries the name; a differently named header needs its own type.
pub fn builtin_types() -> Vec<CredentialType> {
    let secret = |name: &str| CredentialField {
        name: name.into(),
        kind: CredentialFieldKind::Secret,
        required: true,
    };
    vec![
        CredentialType {
            name: "httpHeaderAuth".into(),
            fields: vec![secret("value")],
            inject: Injection::Header("X-API-Key".into()),
        },
        CredentialType {
            name: "httpBearerAuth".into(),
            fields: vec![secret("token")],
            inject: Injection::Bearer,
        },
        CredentialType {
            name: "httpBasicAuth".into(),
            fields: vec![
                CredentialField {
                    name: "username".into(),
                    kind: CredentialFieldKind::Text,
                    required: true,
                },
                secret("password"),
            ],
            inject: Injection::Basic,
        },
        CredentialType {
            name: "httpQueryAuth".into(),
            fields: vec![secret("value")],
            inject: Injection::Query("api_key".into()),
        },
    ]
}

/// Ids and kinds of a profile's credentials. Never reads secret values, so the UI process
/// can list credentials without holding them.
pub async fn list_kinds(root: &Path, profile: Uuid) -> Result<Vec<(Uuid, String)>> {
    let path = root.join("credentials.db");
    // Listing must not create the database; a profile with no credentials has no file yet.
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    Store::open_lazy(&path, SecretStore::Keyring)?
        .kinds(profile)
        .await
}

/// `values` is a SQL keyword, so every statement quotes it. The column holds only the
/// field names; secret values live in the host secret storage.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS credentials (id BLOB PRIMARY KEY, profile BLOB NOT NULL, kind TEXT NOT NULL, \"values\" TEXT NOT NULL, allowed_domains TEXT NOT NULL DEFAULT '[]')";

#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub id: Uuid,
    pub profile: Uuid,
    pub kind: String,
    pub values: BTreeMap<String, String>,
    /// Endpoints this credential may be sent to, in the n8n sense of allowed domains. Not secret.
    pub allowed_domains: Vec<String>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Credential")
            .field("id", &self.id)
            .field("profile", &self.profile)
            .field("kind", &self.kind)
            .field("values", &format_args!("<{} redacted>", self.values.len()))
            .field("allowed_domains", &self.allowed_domains)
            .finish()
    }
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    secrets: SecretStore,
}

const SECRET_SERVICE: &str = "workflow-credentials";

/// Host secret storage for credential values, keyed by credential id.
#[derive(Clone)]
pub enum SecretStore {
    Keyring,
    Memory(Arc<Mutex<HashMap<Uuid, Vec<u8>>>>),
}

impl SecretStore {
    pub fn memory() -> Self {
        Self::Memory(Arc::default())
    }

    async fn set(&self, id: Uuid, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Keyring => keyring_set(id, bytes).await,
            Self::Memory(map) => {
                map.lock().map_err(|_| poisoned())?.insert(id, bytes);
                Ok(())
            }
        }
    }

    async fn get(&self, id: Uuid) -> Result<Vec<u8>> {
        match self {
            Self::Keyring => keyring_get(id).await,
            Self::Memory(map) => map
                .lock()
                .map_err(|_| poisoned())?
                .get(&id)
                .cloned()
                .context("credential secret is unavailable"),
        }
    }

    async fn remove(&self, id: Uuid) -> Result<()> {
        match self {
            Self::Keyring => keyring_delete(id).await,
            Self::Memory(map) => {
                map.lock().map_err(|_| poisoned())?.remove(&id);
                Ok(())
            }
        }
    }
}

fn poisoned() -> anyhow::Error {
    anyhow::anyhow!("credential secret storage is unavailable")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn keyring_set(id: Uuid, bytes: Vec<u8>) -> Result<()> {
    crate::registry::store(SECRET_SERVICE.into(), id, bytes).await
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn keyring_get(id: Uuid) -> Result<Vec<u8>> {
    crate::registry::load(SECRET_SERVICE.into(), id).await
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn keyring_delete(id: Uuid) -> Result<()> {
    crate::registry::delete(SECRET_SERVICE.into(), id).await
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn keyring_set(_: Uuid, _: Vec<u8>) -> Result<()> {
    bail!("no host secret storage on this platform")
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn keyring_get(_: Uuid) -> Result<Vec<u8>> {
    bail!("no host secret storage on this platform")
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn keyring_delete(_: Uuid) -> Result<()> {
    bail!("no host secret storage on this platform")
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("credentials::Store")
            .finish_non_exhaustive()
    }
}

impl Store {
    pub(crate) fn new(pool: SqlitePool, secrets: SecretStore) -> Self {
        Self { pool, secrets }
    }

    pub(crate) fn open_lazy(path: &Path, secrets: SecretStore) -> Result<Self> {
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        file.open(path)
            .context("credential database could not be created")?;
        let options = SqliteConnectOptions::new().filename(path);
        Ok(Self::new(
            SqlitePoolOptions::new()
                .max_connections(1)
                .connect_lazy_with(options),
            secrets,
        ))
    }

    async fn ensure(&self) -> Result<()> {
        sqlx::query(SCHEMA).execute(&self.pool).await?;
        let migrated: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('credentials') WHERE name = 'allowed_domains'",
        )
        .fetch_one(&self.pool)
        .await?;
        if migrated == 0 {
            let altered = sqlx::query(
                "ALTER TABLE credentials ADD COLUMN allowed_domains TEXT NOT NULL DEFAULT '[]'",
            )
            .execute(&self.pool)
            .await;
            // Another process may have migrated between the check and the ALTER.
            if let Err(error) = altered
                && !error.to_string().contains("duplicate column name")
            {
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Domains the credential allows, in stored form. An entry that no longer parses is dropped,
    /// so a damaged row never widens what a credential can reach. A credential of another
    /// profile or an unknown id has none.
    async fn domain_entries(&self, profile: Uuid, id: Uuid) -> Result<Vec<String>> {
        self.ensure().await?;
        let stored = sqlx::query_scalar::<_, String>(
            "SELECT allowed_domains FROM credentials WHERE id = ? AND profile = ?",
        )
        .bind(id)
        .bind(profile)
        .fetch_optional(&self.pool)
        .await?;
        let entries: Vec<String> = stored
            .and_then(|stored| serde_json::from_str(&stored).ok())
            .unwrap_or_default();
        Ok(entries
            .into_iter()
            .filter(|entry| AllowedEndpoint::parse(entry).is_ok())
            .collect())
    }

    pub(crate) async fn allowed_domains(
        &self,
        profile: Uuid,
        id: Uuid,
    ) -> Result<Vec<AllowedEndpoint>> {
        Ok(self
            .domain_entries(profile, id)
            .await?
            .iter()
            .filter_map(|entry| AllowedEndpoint::parse(entry).ok())
            .collect())
    }

    pub async fn put(&self, credential: &Credential) -> Result<()> {
        self.ensure().await?;
        let owner = sqlx::query_scalar::<_, Uuid>("SELECT profile FROM credentials WHERE id = ?")
            .bind(credential.id)
            .fetch_optional(&self.pool)
            .await?;
        if owner.is_some_and(|owner| owner != credential.profile) {
            bail!("credential id belongs to another profile");
        }
        let names: Vec<&String> = credential.values.keys().collect();
        let domains = credential
            .allowed_domains
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                AllowedEndpoint::parse(entry)
                    .map(|endpoint| endpoint.to_string())
                    .with_context(|| format!("allowed domain {} is not an endpoint", index + 1))
            })
            .collect::<Result<Vec<_>>>()?;
        if owner.is_some() {
            // The keyring never replaces in place, so an update would leave two items.
            self.secrets.remove(credential.id).await?;
        }
        self.secrets
            .set(credential.id, serde_json::to_vec(&credential.values)?)
            .await?;
        let written = sqlx::query(
            "INSERT INTO credentials (id, profile, kind, \"values\", allowed_domains) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, \"values\" = excluded.\"values\",
             allowed_domains = excluded.allowed_domains
             WHERE credentials.profile = excluded.profile",
        )
        .bind(credential.id)
        .bind(credential.profile)
        .bind(&credential.kind)
        .bind(Json(names))
        .bind(Json(&domains))
        .execute(&self.pool)
        .await;
        match written {
            Ok(result) if result.rows_affected() > 0 => Ok(()),
            outcome => {
                self.secrets.remove(credential.id).await?;
                outcome?;
                bail!("credential id belongs to another profile")
            }
        }
    }

    pub(crate) async fn contains(&self, profile: Uuid, id: Uuid) -> Result<bool> {
        self.ensure().await?;
        Ok(
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM credentials WHERE id = ? AND profile = ?",
            )
            .bind(id)
            .bind(profile)
            .fetch_optional(&self.pool)
            .await?
            .is_some(),
        )
    }

    pub async fn get(&self, profile: Uuid, id: Uuid) -> Result<Option<Credential>> {
        self.ensure().await?;
        let row = sqlx::query_scalar::<_, String>(
            "SELECT kind FROM credentials WHERE id = ? AND profile = ?",
        )
        .bind(id)
        .bind(profile)
        .fetch_optional(&self.pool)
        .await?;
        let Some(kind) = row else { return Ok(None) };
        self.assemble(id, profile, kind).await.map(Some)
    }

    async fn assemble(&self, id: Uuid, profile: Uuid, kind: String) -> Result<Credential> {
        let bytes = self.secrets.get(id).await?;
        let values = serde_json::from_slice(&bytes).context("credential secret is unreadable")?;
        Ok(Credential {
            id,
            profile,
            kind,
            values,
            allowed_domains: self.domain_entries(profile, id).await?,
        })
    }

    pub(crate) async fn kinds(&self, profile: Uuid) -> Result<Vec<(Uuid, String)>> {
        self.ensure().await?;
        Ok(sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, kind FROM credentials WHERE profile = ? ORDER BY id",
        )
        .bind(profile)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn list(&self, profile: Uuid) -> Result<Vec<Credential>> {
        self.ensure().await?;
        let rows = sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, kind FROM credentials WHERE profile = ? ORDER BY id",
        )
        .bind(profile)
        .fetch_all(&self.pool)
        .await?;
        let mut credentials = Vec::with_capacity(rows.len());
        for (id, kind) in rows {
            credentials.push(self.assemble(id, profile, kind).await?);
        }
        Ok(credentials)
    }

    pub async fn delete(&self, profile: Uuid, id: Uuid) -> Result<bool> {
        self.ensure().await?;
        let result = sqlx::query("DELETE FROM credentials WHERE id = ? AND profile = ?")
            .bind(id)
            .bind(profile)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Ok(false);
        }
        self.secrets.remove(id).await?;
        Ok(true)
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
            allowed_domains: Vec::new(),
        }
    }

    #[tokio::test]
    async fn domains_persist_validate_and_old_rows_decode() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("c.db");
        let (profile, old_id) = (Uuid::new_v4(), Uuid::new_v4());
        // A database written before allowed_domains existed.
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let old = SqlitePool::connect_with(options).await?;
        sqlx::query("CREATE TABLE credentials (id BLOB PRIMARY KEY, profile BLOB NOT NULL, kind TEXT NOT NULL, \"values\" TEXT NOT NULL)")
            .execute(&old)
            .await?;
        sqlx::query("INSERT INTO credentials (id, profile, kind, \"values\") VALUES (?, ?, 'api', '[\"token\"]')")
            .bind(old_id)
            .bind(profile)
            .execute(&old)
            .await?;
        old.close().await;

        let secrets = SecretStore::memory();
        secrets
            .set(
                old_id,
                serde_json::to_vec(&BTreeMap::from([("token", "t")]))?,
            )
            .await?;
        let store = Store::open_lazy(&path, secrets)?;
        let decoded = store.get(profile, old_id).await?.context("old row")?;
        assert!(decoded.allowed_domains.is_empty());

        let mut fresh = credential(profile, "s");
        fresh.allowed_domains = vec!["HTTPS://API.Example.com".into()];
        store.put(&fresh).await?;
        let stored = store.get(profile, fresh.id).await?.context("fresh")?;
        assert_eq!(stored.allowed_domains, vec!["https://api.example.com:443"]);
        assert!(
            store
                .allowed_domains(Uuid::new_v4(), fresh.id)
                .await?
                .is_empty()
        );

        for bad in [
            "https://*.example.com",
            "https://u:p@example.com",
            "example.com",
        ] {
            fresh.allowed_domains = vec![bad.into()];
            assert!(store.put(&fresh).await.is_err(), "{bad}");
        }
        sqlx::query("UPDATE credentials SET allowed_domains = ? WHERE id = ?")
            .bind("[\"https://*.example.com\", \"https://ok.example\"]")
            .bind(fresh.id)
            .execute(&store.pool)
            .await?;
        assert_eq!(
            store
                .get(profile, fresh.id)
                .await?
                .context("fresh")?
                .allowed_domains,
            vec!["https://ok.example"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn round_trip_is_isolated_per_profile() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open_lazy(&root.path().join("c.db"), SecretStore::memory())?;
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

    #[tokio::test]
    async fn secrets_stay_out_of_the_database_and_follow_delete() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("c.db");
        let secrets = SecretStore::memory();
        let store = Store::open_lazy(&path, secrets.clone())?;
        let mine = credential(Uuid::new_v4(), "s3cret-value");
        store.put(&mine).await?;
        let stored = sqlx::query_scalar::<_, String>("SELECT \"values\" FROM credentials")
            .fetch_one(&store.pool)
            .await?;
        assert_eq!(stored, "[\"token\"]");
        assert!(
            !std::fs::read(&path)?
                .windows(12)
                .any(|window| window == b"s3cret-value")
        );
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path)?.permissions())
                & 0o777,
            0o600
        );

        let updated = Credential {
            values: BTreeMap::from([("token".into(), "rotated".into())]),
            ..mine.clone()
        };
        store.put(&updated).await?;
        assert_eq!(store.get(mine.profile, mine.id).await?, Some(updated));
        assert!(store.delete(mine.profile, mine.id).await?);
        assert!(secrets.get(mine.id).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn kinds_list_ids_without_secret_access() -> Result<()> {
        let root = tempfile::tempdir()?;
        let secrets = SecretStore::memory();
        let store = Store::open_lazy(&root.path().join("c.db"), secrets.clone())?;
        let (personal, company) = (Uuid::new_v4(), Uuid::new_v4());
        let mine = credential(personal, "s3cret-value");
        store.put(&mine).await?;
        store.put(&credential(company, "other")).await?;
        // Dropping the secret must not matter: `kinds` never touches secret storage.
        secrets.remove(mine.id).await?;
        assert_eq!(
            store.kinds(personal).await?,
            vec![(mine.id, "api".to_owned())]
        );
        Ok(())
    }

    #[test]
    fn builtin_types_cover_the_four_injections() {
        let injections: Vec<Injection> = builtin_types()
            .into_iter()
            .map(|kind| kind.inject)
            .collect();
        assert!(injections.contains(&Injection::Bearer));
        assert!(injections.contains(&Injection::Basic));
        assert!(
            injections
                .iter()
                .any(|inject| matches!(inject, Injection::Header(_)))
        );
        assert!(
            injections
                .iter()
                .any(|inject| matches!(inject, Injection::Query(_)))
        );
    }

    #[test]
    fn debug_redacts_values() {
        let rendered = format!("{:?}", credential(Uuid::new_v4(), "s3cret-value"));
        assert!(!rendered.contains("s3cret-value"));
    }
}
