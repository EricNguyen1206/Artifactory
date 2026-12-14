use std::sync::OnceLock;

use rustls::ClientConfig;
use rustls_platform_verifier::ConfigVerifierExt;

static TLS_CONFIG: OnceLock<rustls::ClientConfig> = OnceLock::new();

pub fn tls_config() -> ClientConfig {
    TLS_CONFIG
        .get_or_init(|| {
            // This only errors if the default provider has already
            // been installed. We can ignore this `Result`.
            rustls::crypto::ring::default_provider()
                .install_default()
                .ok();

            ClientConfig::with_platform_verifier().unwrap_or_else(|error| {
                log::error!(
                    "failed to load platform TLS certificate verifier, falling back to bundled webpki roots: {error}"
                );
                ClientConfig::builder()
                    .with_root_certificates(rustls::RootCertStore {
                        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
                    })
                    .with_no_client_auth()
            })
        })
        .clone()
}

#[test]
fn client_protocol_preferences_are_isolated() {
    let mut first = tls_config();
    first.alpn_protocols = vec![b"h2".to_vec()];
    let second = tls_config();
    assert!(second.alpn_protocols.is_empty());
    let provider = first.crypto_provider();
    assert!(std::sync::Arc::ptr_eq(provider, second.crypto_provider()));
}
