use crate::worker::{Grant, Service, WorkerError};
use agent_harness::{ClaudeHarness, HarnessId};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRef {
    pub profile: Uuid,
    pub endpoint: Uuid,
    pub credential: Uuid,
    pub harness: HarnessId,
}

#[derive(Serialize, Deserialize)]
struct Registration {
    reference: ProviderRef,
    executable: PathBuf,
    base_url: String,
    api_key: String,
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    test,
    feature = "test-support"
))]
impl Registration {
    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    fn decode(bytes: &[u8], reference: ProviderRef) -> Result<Self> {
        let registration: Self = serde_json::from_slice(bytes).map_err(|_| WorkerError::Denied)?;
        registration.check(reference)?;
        Ok(registration)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    fn new(
        profile: Uuid,
        harness: HarnessId,
        executable: PathBuf,
        base_url: String,
        api_key: String,
    ) -> Result<Self> {
        let reference = ProviderRef {
            profile,
            harness,
            endpoint: Uuid::new_v4(),
            credential: Uuid::new_v4(),
        };
        let registration = Self {
            reference,
            executable: executable.canonicalize()?,
            base_url,
            api_key,
        };
        registration.check(reference)?;
        Ok(registration)
    }

    fn check(&self, expected: ProviderRef) -> Result<()> {
        let url = url::Url::parse(&self.base_url).map_err(|_| WorkerError::Denied)?;
        ensure!(
            self.reference == expected
                && !expected.profile.is_nil()
                && !expected.credential.is_nil()
                && !expected.endpoint.is_nil()
                && expected.harness == HarnessId::ClaudeCode
                && self.executable.is_absolute()
                && self.executable.is_file()
                && rustix::fs::access(&self.executable, rustix::fs::Access::EXEC_OK).is_ok()
                && url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && !self.api_key.trim().is_empty(),
            WorkerError::Denied
        );
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn service_name(profile: Uuid) -> String {
    format!("Wu.Workflow.Providers.{profile}")
}

/// Call only for a user-approved executable, compatible HTTPS endpoint and dedicated API key.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub async fn register(
    profile: Uuid,
    harness: HarnessId,
    executable: PathBuf,
    base_url: String,
    api_key: String,
) -> Result<ProviderRef> {
    let registration = Registration::new(profile, harness, executable, base_url, api_key)?;
    crate::registry::store(
        service_name(profile),
        registration.reference.endpoint,
        serde_json::to_vec(&registration)?,
    )
    .await?;
    Ok(registration.reference)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn resolve(reference: ProviderRef) -> Result<Registration> {
    let bytes = crate::registry::load(service_name(reference.profile), reference.endpoint).await?;
    Registration::decode(&bytes, reference)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn resolve(_: ProviderRef) -> Result<Registration> {
    Err(WorkerError::Denied.into())
}

#[derive(Clone)]
pub(crate) enum ProviderSource {
    System,
    #[cfg(feature = "test-support")]
    Disposable(ProviderRef, PathBuf, Arc<Vec<serde_json::Value>>),
}

pub(crate) async fn service(
    source: &ProviderSource,
    grant: &Grant,
    harness: HarnessId,
    home: &Path,
) -> Result<Service> {
    let reference = ProviderRef {
        profile: grant.scope.profile,
        harness,
        endpoint: grant.endpoint.ok_or(WorkerError::Denied)?,
        credential: grant.credential.ok_or(WorkerError::Denied)?,
    };
    ensure!(harness == HarnessId::ClaudeCode, WorkerError::Denied);
    let registration = match source {
        ProviderSource::System => resolve(reference).await?,
        #[cfg(feature = "test-support")]
        ProviderSource::Disposable(approved, executable, _) => {
            let registration = Registration {
                reference: *approved,
                executable: executable.clone(),
                base_url: "https://example.invalid".into(),
                api_key: "dummy".into(),
            };
            registration.check(reference)?;
            registration
        }
    };
    let adapter = ClaudeHarness::new()
        .with_executable(registration.executable)
        .with_scoped_provider(home.to_owned(), registration.base_url, registration.api_key);
    Ok(Service::Harness {
        profile: reference.profile,
        credential: reference.credential,
        endpoint: reference.endpoint,
        adapter: Arc::new(adapter),
    })
}

#[cfg(test)]
mod worker_scope {
    use super::*;
    #[test]
    fn provider_record_is_bound_to_profile_endpoint_and_credential() -> Result<()> {
        let profile = Uuid::new_v4();
        let executable = std::env::current_exe()?;
        let register = |url: &str| {
            Registration::new(
                profile,
                HarnessId::ClaudeCode,
                executable.clone(),
                url.to_owned(),
                "test-only".to_owned(),
            )
        };
        for invalid in [
            "http://example.invalid",
            "https://key@example.invalid",
            "https://example.invalid/?token=key",
        ] {
            assert!(register(invalid).is_err());
        }
        let file = tempfile::NamedTempFile::new()?;
        assert!(
            Registration::new(
                profile,
                HarnessId::ClaudeCode,
                file.path().to_owned(),
                "https://example.invalid".into(),
                "fake".into()
            )
            .is_err()
        );
        let approved = register("https://compatible.invalid/models")?;
        let reference = approved.reference;
        assert!(!serde_json::to_string(&reference)?.contains("test-only"));
        for changed in [
            ProviderRef {
                profile: Uuid::new_v4(),
                ..reference
            },
            ProviderRef {
                credential: Uuid::new_v4(),
                ..reference
            },
            ProviderRef {
                endpoint: Uuid::new_v4(),
                ..reference
            },
            ProviderRef {
                harness: HarnessId::Codex,
                ..reference
            },
        ] {
            assert!(approved.check(changed).is_err());
        }
        let bytes = serde_json::to_vec(&approved)?;
        Registration::decode(&bytes, reference)?;
        assert!(
            Registration::decode(
                &bytes,
                ProviderRef {
                    profile: Uuid::new_v4(),
                    ..reference
                }
            )
            .is_err()
        );
        approved.check(reference)
    }
}
