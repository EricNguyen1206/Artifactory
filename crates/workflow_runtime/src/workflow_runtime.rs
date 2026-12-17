pub mod allowlist;
pub mod broker;
#[cfg(unix)]
pub mod community;
pub mod credentials;
#[cfg(all(unix, feature = "test-support"))]
#[path = "../tests/journeys/fixtures.rs"]
pub mod journeys;
pub mod linked;
pub mod static_data;
pub mod store;
pub use store::{Effect, Store, StoreError};

#[cfg(unix)]
pub mod coordinator;
#[cfg(unix)]
pub use coordinator::{Coordinator, CoordinatorError, Launch};

#[cfg(unix)]
pub mod artifacts;
pub mod harness;
#[cfg(unix)]
pub mod providers;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod registry;
#[cfg(unix)]
pub mod remote;
#[cfg(unix)]
pub mod worker;

pub fn contains_s3_credentials(text: &str) -> bool {
    url::form_urlencoded::parse(text.as_bytes()).any(|(key, value)| {
        [key, value].iter().any(|field| {
            let lower = field.to_ascii_lowercase();
            lower.contains("x-amz-signature") || lower.contains("x-amz-security-token")
        })
    })
}
