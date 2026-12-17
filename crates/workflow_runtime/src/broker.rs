use crate::credentials::{Credential, CredentialType, Injection, SecretStore, Store};
use agent_harness::api_keys::{Link, Sources};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const MAX_BODY: usize = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const NODE_FORBIDDEN_HEADERS: [&str; 3] = ["host", "authorization", "cookie"];
const REDACTED_RESPONSE_HEADERS: [&str; 3] = ["authorization", "cookie", "set-cookie"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub profile: Uuid,
    pub workspace: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedEndpoint {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl AllowedEndpoint {
    /// Exact scheme, host and port: `https://api.example.com` or `http://127.0.0.1:8080`.
    /// No wildcards, userinfo, path, query or fragment. The host is lower-cased.
    pub fn parse(entry: &str) -> Result<Self> {
        let entry = entry.trim();
        ensure!(
            !entry.contains(['*', '@']),
            "wildcards and userinfo are not allowed"
        );
        let url = Url::parse(entry).context("not a url like https://host")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "scheme is not http or https"
        );
        ensure!(
            url.path() == "/" && url.query().is_none() && url.fragment().is_none(),
            "an endpoint has no path, query or fragment"
        );
        Ok(Self {
            scheme: url.scheme().into(),
            host: url.host_str().context("no host")?.to_ascii_lowercase(),
            port: url.port_or_known_default().context("no port")?,
        })
    }
}

impl fmt::Display for AllowedEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}://{}:{}", self.scheme, self.host, self.port)
    }
}

pub struct BrokerRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub credential: Option<Uuid>,
}

impl fmt::Debug for BrokerRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrokerRequest")
            .field("method", &self.method)
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct BrokerResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub struct Broker {
    root: PathBuf,
    profile: Uuid,
    linked: Option<Sources>,
    #[cfg(test)]
    linked_domain_override: Option<Vec<AllowedEndpoint>>,
    allowed: Vec<AllowedEndpoint>,
    types: BTreeMap<String, CredentialType>,
    credentials: Store,
    client: tokio::sync::OnceCell<reqwest::Client>,
}

impl fmt::Debug for Broker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Broker")
            .field("profile", &self.profile)
            .field("allowed", &self.allowed)
            .field("types", &self.types.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Broker {
    /// The production broker: stored credentials in the keyring, and linked credentials read from
    /// the tools installed on this machine.
    pub fn new(root: &Path, profile: Uuid) -> Result<Self> {
        let mut broker = Self::with_secrets(root, profile, SecretStore::Keyring)?;
        broker.linked = Sources::detect();
        Ok(broker)
    }

    pub fn with_linked(mut self, sources: Sources) -> Self {
        self.linked = Some(sources);
        self
    }

    pub fn with_secrets(root: &Path, profile: Uuid, secrets: SecretStore) -> Result<Self> {
        let loaded = crate::allowlist::load(root, profile);
        for skipped in &loaded.skipped {
            eprintln!("workflow endpoint allowlist: skipped {skipped}");
        }
        Ok(Self {
            root: root.to_path_buf(),
            profile,
            linked: None,
            #[cfg(test)]
            linked_domain_override: None,
            allowed: loaded.endpoints,
            types: crate::credentials::builtin_types()
                .into_iter()
                .map(|kind| (kind.name.clone(), kind))
                .collect(),
            credentials: Store::open_lazy(&root.join("credentials.db"), secrets)?,
            client: tokio::sync::OnceCell::new(),
        })
    }

    pub fn allow(&mut self, endpoint: AllowedEndpoint) {
        self.allowed.push(endpoint);
    }

    /// A name can be registered once, so a package cannot redefine a built-in kind (and with it
    /// where the credential is injected).
    pub fn register_type(&mut self, credential_type: CredentialType) -> Result<()> {
        ensure!(
            !self.types.contains_key(&credential_type.name),
            "credential type {} is already registered",
            credential_type.name
        );
        self.types
            .insert(credential_type.name.clone(), credential_type);
        Ok(())
    }

    pub fn credentials(&self) -> &Store {
        &self.credentials
    }

    pub async fn request(&self, request: BrokerRequest, scope: Scope) -> Result<BrokerResponse> {
        ensure!(
            scope.profile == self.profile,
            "scope profile does not match the broker profile"
        );
        let mut url = Url::parse(&request.url).context("invalid request url")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "scheme is not http or https"
        );
        ensure!(
            url.username().is_empty() && url.password().is_none(),
            "url userinfo is not allowed"
        );
        let host = url.host_str().context("request url has no host")?;
        let port = url
            .port_or_known_default()
            .context("request url has no port")?;
        // A linked key goes only to its provider's host. The profile allowlist and stored
        // domains never widen that, because the key belongs to another tool's account.
        let linked = match request.credential {
            Some(id) => self.linked_link(id).await?,
            None => None,
        };
        let effective: Vec<AllowedEndpoint> = match &linked {
            Some(link) => {
                let domains = self.linked_domains(link);
                ensure!(
                    !domains.is_empty(),
                    "{} has no known API host for this provider, so its key cannot be sent",
                    agent_harness::api_keys::tool_name(link.harness)
                );
                domains
            }
            None => {
                let mut domains = self.allowed.clone();
                if let Some(id) = request.credential {
                    domains.extend(self.credentials.allowed_domains(self.profile, id).await?);
                }
                domains
            }
        };
        ensure!(
            effective.iter().any(|endpoint| {
                endpoint.scheme == url.scheme()
                    && endpoint.host.eq_ignore_ascii_case(host)
                    && endpoint.port == port
            }),
            "endpoint is not in the allowlist"
        );
        for (name, _) in &request.headers {
            ensure!(
                !NODE_FORBIDDEN_HEADERS
                    .iter()
                    .any(|forbidden| name.eq_ignore_ascii_case(forbidden)),
                "header {name} is set by the broker"
            );
        }
        if let Some(body) = &request.body {
            ensure!(body.len() <= MAX_BODY, "request body exceeds the size cap");
        }
        let method = reqwest::Method::from_bytes(request.method.to_ascii_uppercase().as_bytes())
            .context("invalid request method")?;

        let injection = match request.credential {
            Some(id) => Some(self.resolve(id).await?),
            None => None,
        };
        if let Some((Injection::Header(name), _)) = &injection {
            ensure!(
                !request
                    .headers
                    .iter()
                    .any(|(supplied, _)| supplied.eq_ignore_ascii_case(name)),
                "header {name} is set by the broker"
            );
        }
        if let Some((Injection::Query(name), credential)) = &injection {
            let value = field(credential, "value")?;
            let kept: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(existing, _)| existing != name)
                .map(|(existing, other)| (existing.into_owned(), other.into_owned()))
                .collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(kept)
                .append_pair(name, value);
        }

        let client = self.client().await?;
        let mut builder = client.request(method, url).timeout(TIMEOUT);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        builder = match &injection {
            Some((Injection::Header(name), credential)) => {
                builder.header(name, field(credential, "value")?)
            }
            Some((Injection::Bearer, credential)) => {
                builder.bearer_auth(field(credential, "token")?)
            }
            Some((Injection::Basic, credential)) => builder.basic_auth(
                field(credential, "username")?,
                Some(field(credential, "password")?),
            ),
            Some((Injection::Query(_), _)) | None => builder,
        };

        let mut response = builder.send().await.map_err(transport_error)?;
        ensure!(
            response
                .content_length()
                .is_none_or(|length| length <= MAX_BODY as u64),
            "response body exceeds the size cap"
        );
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter(|(name, _)| {
                !REDACTED_RESPONSE_HEADERS
                    .iter()
                    .any(|redacted| name.as_str().eq_ignore_ascii_case(redacted))
            })
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            ensure!(
                body.len() + chunk.len() <= MAX_BODY,
                "response body exceeds the size cap"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(BrokerResponse {
            status,
            headers,
            body,
        })
    }

    fn linked_domains(&self, link: &Link) -> Vec<AllowedEndpoint> {
        #[cfg(test)]
        if let Some(domains) = &self.linked_domain_override {
            return domains.clone();
        }
        crate::linked::default_domains(link)
    }

    async fn linked_link(&self, id: Uuid) -> Result<Option<Link>> {
        let Some(sources) = &self.linked else {
            return Ok(None);
        };
        if self.credentials.contains(self.profile, id).await? {
            return Ok(None);
        }
        Ok(crate::linked::find(sources, id))
    }

    /// The key is read here, per request, from the other tool's store and handed straight to the
    /// request builder. Without the profile's consent nothing is read.
    async fn resolve_linked(&self, link: &Link, id: Uuid) -> Result<(Injection, Credential)> {
        let Some(sources) = &self.linked else {
            bail!("credential not found in this profile");
        };
        let tool = agent_harness::api_keys::tool_name(link.harness);
        ensure!(
            crate::linked::is_allowed(&self.root, self.profile, link.harness),
            "Wu needs your permission to read {tool}'s credentials"
        );
        let key = sources.read(link)?;
        let (injection, field_name) = crate::linked::injection(link);
        Ok((
            injection,
            Credential {
                id,
                profile: self.profile,
                kind: "linked".into(),
                values: BTreeMap::from([(field_name.into(), key.expose().to_owned())]),
                allowed_domains: Vec::new(),
            },
        ))
    }

    async fn resolve(&self, id: Uuid) -> Result<(Injection, Credential)> {
        let Some(credential) = self.credentials.get(self.profile, id).await? else {
            if let Some(link) = self.linked_link(id).await? {
                return self.resolve_linked(&link, id).await;
            }
            bail!("credential not found in this profile");
        };
        let Some(credential_type) = self.types.get(&credential.kind) else {
            bail!("credential kind {} is not allowed", credential.kind);
        };
        Ok((credential_type.inject.clone(), credential))
    }

    async fn client(&self) -> Result<&reqwest::Client> {
        self.client
            .get_or_try_init(|| async {
                let client = tokio::task::spawn_blocking(|| {
                    reqwest::Client::builder()
                        .redirect_policy(reqwest::redirect::Policy::none())
                        .no_proxy()
                        .pool_max_idle_per_host(0)
                        .build()
                })
                .await??;
                Ok::<_, anyhow::Error>(client)
            })
            .await
    }
}

fn field<'a>(credential: &'a Credential, name: &str) -> Result<&'a str> {
    credential
        .values
        .get(name)
        .map(String::as_str)
        .with_context(|| format!("credential is missing field {name}"))
}

// Transport errors embed the request URL, which carries the secret for query injection.
fn transport_error(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow::anyhow!("request timed out")
    } else if error.is_connect() {
        anyhow::anyhow!("request could not connect")
    } else {
        anyhow::anyhow!("request failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
    };

    const SECRET: &str = "s3cret-token";

    #[tokio::test]
    async fn a_later_definition_cannot_replace_a_builtin_credential_type() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut broker = Broker::with_secrets(root.path(), Uuid::new_v4(), SecretStore::memory())?;
        let redefinition = CredentialType {
            name: "httpBearerAuth".into(),
            fields: vec![],
            inject: Injection::Query("token".into()),
        };
        assert!(broker.register_type(redefinition).is_err());
        assert_eq!(broker.types["httpBearerAuth"].inject, Injection::Bearer);
        Ok(())
    }

    #[tokio::test]
    async fn production_broker_resolves_the_builtin_credential_kinds() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let broker = Broker::with_secrets(root.path(), profile, SecretStore::memory())?;
        for (kind, expected) in [
            ("httpBearerAuth", Injection::Bearer),
            ("httpBasicAuth", Injection::Basic),
        ] {
            let credential = Credential {
                id: Uuid::new_v4(),
                profile,
                kind: kind.into(),
                values: BTreeMap::new(),
                allowed_domains: Vec::new(),
            };
            broker.credentials().put(&credential).await?;
            assert_eq!(broker.resolve(credential.id).await?.0, expected);
        }
        for (kind, query) in [("httpHeaderAuth", false), ("httpQueryAuth", true)] {
            let credential = Credential {
                id: Uuid::new_v4(),
                profile,
                kind: kind.into(),
                values: BTreeMap::new(),
                allowed_domains: Vec::new(),
            };
            broker.credentials().put(&credential).await?;
            let injection = broker.resolve(credential.id).await?.0;
            assert_eq!(matches!(injection, Injection::Query(_)), query);
            assert_eq!(matches!(injection, Injection::Header(_)), !query);
        }
        Ok(())
    }

    #[tokio::test]
    async fn broker_refuses_unlisted_hosts_and_never_leaks_secret() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let mut broker = Broker::new(root.path(), profile)?;
        broker.allow(AllowedEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: 9,
        });
        let scope = Scope {
            profile,
            workspace: Uuid::new_v4(),
        };
        let error = broker
            .request(get("http://example.com/x"), scope)
            .await
            .expect_err("unlisted host");
        assert!(error.to_string().contains("allowlist"));
        let error = broker
            .request(
                get("http://127.0.0.1:9/x"),
                Scope {
                    profile: Uuid::new_v4(),
                    workspace: scope.workspace,
                },
            )
            .await
            .expect_err("wrong profile");
        assert!(error.to_string().contains("profile"));
        assert!(!format!("{broker:?}").contains("secret"));
        Ok(())
    }

    fn get(url: &str) -> BrokerRequest {
        BrokerRequest {
            method: "GET".into(),
            url: url.into(),
            headers: vec![],
            body: None,
            credential: None,
        }
    }

    struct Harness {
        broker: Broker,
        scope: Scope,
        port: u16,
        server: JoinHandle<String>,
        credential: Uuid,
    }

    async fn harness(kind: Injection, response: Vec<u8>) -> Result<(Harness, tempfile::TempDir)> {
        let root = tempfile::tempdir()?;
        let profile = Uuid::new_v4();
        let mut broker = Broker::with_secrets(root.path(), profile, SecretStore::memory())?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        broker.allow(AllowedEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port,
        });
        broker.register_type(CredentialType {
            name: "api".into(),
            fields: vec![],
            inject: kind,
        })?;
        let credential = Credential {
            id: Uuid::new_v4(),
            profile,
            kind: "api".into(),
            values: BTreeMap::from([
                ("token".into(), SECRET.into()),
                ("value".into(), SECRET.into()),
                ("username".into(), "user".into()),
                ("password".into(), SECRET.into()),
            ]),
            allowed_domains: Vec::new(),
        };
        broker.credentials.put(&credential).await?;
        let server = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return String::new();
            };
            let mut received = Vec::new();
            let mut chunk = [0u8; 4096];
            while !received.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => received.extend_from_slice(&chunk[..count]),
                }
            }
            stream.write_all(&response).await.ok();
            stream.shutdown().await.ok();
            String::from_utf8_lossy(&received).into_owned()
        });
        let scope = Scope {
            profile,
            workspace: Uuid::new_v4(),
        };
        Ok((
            Harness {
                broker,
                scope,
                port,
                server,
                credential: credential.id,
            },
            root,
        ))
    }

    fn ok_response(extra_headers: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 200 OK\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    #[tokio::test]
    async fn bearer_injection_reaches_server_but_not_response_or_errors() -> Result<()> {
        let response = ok_response("Set-Cookie: sid=1\r\nX-Keep: yes\r\n", b"hello");
        let (harness, _root) = harness(Injection::Bearer, response).await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.credential = Some(harness.credential);
        let reply = harness.broker.request(request, harness.scope).await?;
        let seen = harness.server.await?;
        assert!(
            seen.to_ascii_lowercase()
                .contains(&format!("authorization: bearer {SECRET}").to_ascii_lowercase())
        );
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, b"hello");
        assert!(
            reply
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("x-keep"))
        );
        assert!(
            !reply
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        );
        assert!(!format!("{reply:?}").contains(SECRET));
        Ok(())
    }

    #[tokio::test]
    async fn query_injection_replaces_same_named_pairs() -> Result<()> {
        let (harness, _root) =
            harness(Injection::Query("key".into()), ok_response("", b"")).await?;
        let mut request = get(&format!(
            "http://127.0.0.1:{}/x?key=forged&a=1",
            harness.port
        ));
        request.credential = Some(harness.credential);
        harness.broker.request(request, harness.scope).await?;
        let seen = harness.server.await?;
        assert!(
            seen.starts_with(&format!("GET /x?a=1&key={SECRET} ")),
            "{seen}"
        );
        assert!(!seen.contains("forged"));
        Ok(())
    }

    #[tokio::test]
    async fn transport_failure_after_query_injection_does_not_leak() -> Result<()> {
        // The server accepts, reads the request and hangs up without replying.
        let (harness, _root) = harness(Injection::Query("key".into()), Vec::new()).await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.credential = Some(harness.credential);
        let error = harness
            .broker
            .request(request, harness.scope)
            .await
            .expect_err("no reply");
        assert!(harness.server.await?.contains(&format!("key={SECRET}")));
        assert!(!format!("{error:#}").contains(SECRET));
        Ok(())
    }

    #[tokio::test]
    async fn basic_and_header_injection_reach_the_server() -> Result<()> {
        let (harness, _root) = harness(Injection::Basic, ok_response("", b"")).await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.credential = Some(harness.credential);
        harness.broker.request(request, harness.scope).await?;
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("user:{SECRET}"),
        );
        assert!(
            harness
                .server
                .await?
                .to_ascii_lowercase()
                .contains(&format!(
                    "authorization: basic {}",
                    encoded.to_ascii_lowercase()
                ))
        );

        let (harness, _root) = harness_header().await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.credential = Some(harness.credential);
        harness.broker.request(request, harness.scope).await?;
        assert!(
            harness
                .server
                .await?
                .to_ascii_lowercase()
                .contains(&format!("x-api-key: {SECRET}").to_ascii_lowercase())
        );
        Ok(())
    }

    async fn harness_header() -> Result<(Harness, tempfile::TempDir)> {
        harness(Injection::Header("X-Api-Key".into()), ok_response("", b"")).await
    }

    #[tokio::test]
    async fn header_injection_collision_is_rejected() -> Result<()> {
        let (harness, _root) = harness_header().await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.headers.push(("x-api-key".into(), "forged".into()));
        request.credential = Some(harness.credential);
        let error = harness
            .broker
            .request(request, harness.scope)
            .await
            .expect_err("collision");
        assert!(error.to_string().contains("header"));
        Ok(())
    }

    #[tokio::test]
    async fn redirects_are_returned_not_followed() -> Result<()> {
        let response = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        let (harness, _root) = harness(Injection::Bearer, response).await?;
        let reply = harness
            .broker
            .request(
                get(&format!("http://127.0.0.1:{}/x", harness.port)),
                harness.scope,
            )
            .await?;
        assert_eq!(reply.status, 302);
        assert!(
            reply
                .headers
                .iter()
                .any(|(name, value)| name == "location" && value.ends_with("/evil"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn response_cap_applies_without_content_length() -> Result<()> {
        let mut response = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        response.extend(vec![b'a'; MAX_BODY + 1]);
        let (harness, _root) = harness(Injection::Bearer, response).await?;
        let error = harness
            .broker
            .request(
                get(&format!("http://127.0.0.1:{}/x", harness.port)),
                harness.scope,
            )
            .await
            .expect_err("cap");
        assert!(error.to_string().contains("response body"));
        Ok(())
    }

    #[tokio::test]
    async fn userinfo_and_host_case() -> Result<()> {
        let (mut harness, _root) = harness(Injection::Bearer, ok_response("", b"ok")).await?;
        let port = harness.port;
        for url in [
            format!("http://user:pw@127.0.0.1:{port}/x"),
            format!("http://user@127.0.0.1:{port}/x"),
            format!("http://:pw@127.0.0.1:{port}/x"),
        ] {
            let error = harness
                .broker
                .request(get(&url), harness.scope)
                .await
                .expect_err("userinfo");
            assert!(error.to_string().contains("userinfo"), "{url}");
            let mut with_credential = get(&url);
            with_credential.credential = Some(harness.credential);
            let error = harness
                .broker
                .request(with_credential, harness.scope)
                .await
                .expect_err("userinfo");
            assert!(error.to_string().contains("userinfo"));
        }
        harness.broker.allow(AllowedEndpoint {
            scheme: "http".into(),
            host: "LOCALHOST".into(),
            port,
        });
        let reply = harness
            .broker
            .request(get(&format!("http://LocalHost:{port}/x")), harness.scope)
            .await?;
        assert_eq!(reply.body, b"ok");
        Ok(())
    }

    #[tokio::test]
    async fn rejects_scheme_headers_port_and_foreign_credential() -> Result<()> {
        let (harness, _root) = harness(Injection::Bearer, Vec::new()).await?;
        let base = format!("http://127.0.0.1:{}/x", harness.port);
        let error = harness
            .broker
            .request(get("ftp://127.0.0.1/x"), harness.scope)
            .await
            .expect_err("scheme");
        assert!(error.to_string().contains("scheme"));
        for name in ["Host", "authorization", "COOKIE"] {
            let mut request = get(&base);
            request.headers.push((name.into(), "v".into()));
            let error = harness
                .broker
                .request(request, harness.scope)
                .await
                .expect_err("header");
            assert!(error.to_string().contains("header"), "{name}");
        }
        let error = harness
            .broker
            .request(
                get(&format!(
                    "http://127.0.0.1:{}/x",
                    harness.port.wrapping_add(1)
                )),
                harness.scope,
            )
            .await
            .expect_err("port");
        assert!(error.to_string().contains("allowlist"));

        let other_profile = Uuid::new_v4();
        let foreign = Credential {
            id: Uuid::new_v4(),
            profile: other_profile,
            kind: "api".into(),
            values: BTreeMap::from([("token".into(), SECRET.into())]),
            allowed_domains: Vec::new(),
        };
        harness.broker.credentials.put(&foreign).await?;
        let mut request = get(&base);
        request.credential = Some(foreign.id);
        let error = harness
            .broker
            .request(request, harness.scope)
            .await
            .expect_err("foreign");
        assert!(error.to_string().contains("credential"));
        assert!(!format!("{error:#}").contains(SECRET));
        Ok(())
    }

    async fn credential_with_domains(harness: &Harness, domains: Vec<String>) -> Result<Uuid> {
        let credential = Credential {
            id: Uuid::new_v4(),
            profile: harness.scope.profile,
            kind: "api".into(),
            values: BTreeMap::from([("token".into(), SECRET.into())]),
            allowed_domains: domains,
        };
        harness.broker.credentials.put(&credential).await?;
        Ok(credential.id)
    }

    fn assert_refused_by_allowlist(error: &anyhow::Error) {
        assert!(error.to_string().contains("allowlist"), "{error:#}");
        assert!(!format!("{error:#}").contains(SECRET));
    }

    #[tokio::test]
    async fn without_profile_or_credential_entries_every_request_is_refused() -> Result<()> {
        let (mut harness, _root) = harness(Injection::Bearer, ok_response("", b"")).await?;
        harness.broker.allowed.clear();
        let url = format!("http://127.0.0.1:{}/x", harness.port);
        let error = harness
            .broker
            .request(get(&url), harness.scope)
            .await
            .expect_err("empty allowlist");
        assert_refused_by_allowlist(&error);
        let mut with_credential = get(&url);
        with_credential.credential = Some(harness.credential);
        let error = harness
            .broker
            .request(with_credential, harness.scope)
            .await
            .expect_err("credential without domains");
        assert_refused_by_allowlist(&error);
        Ok(())
    }

    #[tokio::test]
    async fn a_profile_entry_in_the_allowlist_file_allows_the_request() -> Result<()> {
        let (harness, root) = harness(Injection::Bearer, ok_response("", b"fine")).await?;
        crate::allowlist::save(
            root.path(),
            harness.scope.profile,
            &[format!("http://127.0.0.1:{}", harness.port)],
        )?;
        let broker =
            Broker::with_secrets(root.path(), harness.scope.profile, SecretStore::memory())?;
        let reply = broker
            .request(
                get(&format!("http://127.0.0.1:{}/x", harness.port)),
                harness.scope,
            )
            .await?;
        assert_eq!(reply.body, b"fine");
        let other = Broker::with_secrets(root.path(), Uuid::new_v4(), SecretStore::memory())?;
        let error = other
            .request(
                get(&format!("http://127.0.0.1:{}/x", harness.port)),
                Scope {
                    profile: other.profile,
                    workspace: harness.scope.workspace,
                },
            )
            .await
            .expect_err("another profile has no entry");
        assert_refused_by_allowlist(&error);
        Ok(())
    }

    #[tokio::test]
    async fn credential_domains_apply_only_to_requests_using_that_credential() -> Result<()> {
        let (mut harness, _root) = harness(Injection::Bearer, ok_response("", b"ok")).await?;
        harness.broker.allowed.clear();
        let url = format!("http://127.0.0.1:{}/x", harness.port);
        let scoped =
            credential_with_domains(&harness, vec![format!("HTTP://127.0.0.1:{}", harness.port)])
                .await?;

        let error = harness
            .broker
            .request(get(&url), harness.scope)
            .await
            .expect_err("no credential");
        assert_refused_by_allowlist(&error);
        let mut other = get(&url);
        other.credential = Some(harness.credential);
        let error = harness
            .broker
            .request(other, harness.scope)
            .await
            .expect_err("a different credential");
        assert_refused_by_allowlist(&error);

        let mut request = get(&url);
        request.credential = Some(scoped);
        let reply = harness.broker.request(request, harness.scope).await?;
        assert_eq!(reply.body, b"ok");
        let seen = harness.server.await?;
        assert!(
            seen.to_ascii_lowercase()
                .contains(&format!("authorization: bearer {SECRET}").to_ascii_lowercase())
        );
        Ok(())
    }

    #[tokio::test]
    async fn another_profiles_credential_domains_do_not_apply() -> Result<()> {
        let (mut harness, _root) = harness(Injection::Bearer, ok_response("", b"")).await?;
        harness.broker.allowed.clear();
        let foreign = Credential {
            id: Uuid::new_v4(),
            profile: Uuid::new_v4(),
            kind: "api".into(),
            values: BTreeMap::from([("token".into(), SECRET.into())]),
            allowed_domains: vec![format!("http://127.0.0.1:{}", harness.port)],
        };
        harness.broker.credentials.put(&foreign).await?;
        let mut request = get(&format!("http://127.0.0.1:{}/x", harness.port));
        request.credential = Some(foreign.id);
        let error = harness
            .broker
            .request(request, harness.scope)
            .await
            .expect_err("foreign credential");
        assert_refused_by_allowlist(&error);
        Ok(())
    }

    #[tokio::test]
    async fn a_malformed_allowlist_file_leaves_the_broker_closed() -> Result<()> {
        let (harness, root) = harness(Injection::Bearer, ok_response("", b"")).await?;
        let file = crate::allowlist::path(root.path(), harness.scope.profile);
        std::fs::create_dir_all(file.parent().context("directory")?)?;
        std::fs::write(&file, "{\"endpoints\": \"*\"")?;
        let broker =
            Broker::with_secrets(root.path(), harness.scope.profile, SecretStore::memory())?;
        let error = broker
            .request(
                get(&format!("http://127.0.0.1:{}/x", harness.port)),
                harness.scope,
            )
            .await
            .expect_err("malformed file");
        assert_refused_by_allowlist(&error);
        Ok(())
    }

    #[test]
    fn endpoint_entries_are_exact_and_normalized() -> Result<()> {
        assert_eq!(
            AllowedEndpoint::parse(" HTTPS://API.Example.com ")?.to_string(),
            "https://api.example.com:443"
        );
        assert_eq!(AllowedEndpoint::parse("http://127.0.0.1:8080")?.port, 8080);
        for bad in [
            "https://*.example.com",
            "*",
            "https://user:pw@example.com",
            "https://user@example.com",
            "https://example.com/v1",
            "https://example.com/?a=1",
            "ws://example.com",
            "example.com",
            "",
        ] {
            assert!(AllowedEndpoint::parse(bad).is_err(), "{bad:?}");
        }
        Ok(())
    }

    const LINKED_KEY: &str = "sk-linked-fixture-key-424242";

    struct Linked {
        harness: Harness,
        root: tempfile::TempDir,
        _home: tempfile::TempDir,
        sources: Sources,
        id: Uuid,
    }

    fn write_store(path: &Path, content: &str) -> Result<()> {
        std::fs::create_dir_all(path.parent().context("directory")?)?;
        std::fs::write(path, content)?;
        Ok(())
    }

    fn codex_link() -> Link {
        Link {
            harness: agent_harness::HarnessId::Codex,
            provider: "openai".into(),
        }
    }

    async fn linked_fixture(auth: &str) -> Result<Linked> {
        let (mut harness, root) = harness(
            Injection::Bearer,
            ok_response("Set-Cookie: s=1\r\n", b"fine"),
        )
        .await?;
        let home = tempfile::tempdir()?;
        let sources = Sources {
            claude_config_file: home.path().join(".claude.json"),
            claude_credentials_file: home.path().join(".claude").join(".credentials.json"),
            codex_auth_file: home.path().join(".codex").join("auth.json"),
            opencode_auth_file: home.path().join("opencode").join("auth.json"),
            env: std::sync::Arc::new(|_| None),
        };
        write_store(&sources.codex_auth_file, auth)?;
        harness.broker.linked = Some(sources.clone());
        // Production defaults are real provider hosts; tests point them at the local server.
        harness.broker.linked_domain_override = Some(std::mem::take(&mut harness.broker.allowed));
        let id = crate::linked::id(&codex_link());
        Ok(Linked {
            harness,
            root,
            _home: home,
            sources,
            id,
        })
    }

    fn linked_request(fixture: &Linked) -> BrokerRequest {
        let mut request = get(&format!("http://127.0.0.1:{}/x", fixture.harness.port));
        request.credential = Some(fixture.id);
        request
    }

    fn assert_secret_free(error: &anyhow::Error) {
        let rendered = format!("{error:#} {error:?}");
        assert!(!rendered.contains(LINKED_KEY), "{rendered}");
    }

    #[tokio::test]
    async fn a_linked_credential_is_refused_until_the_profile_allows_the_tool() -> Result<()> {
        let fixture = linked_fixture(&format!(r#"{{"OPENAI_API_KEY":"{LINKED_KEY}"}}"#)).await?;
        let scope = fixture.harness.scope;
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("no consent yet");
        assert!(
            error
                .to_string()
                .contains("permission to read Codex's credentials"),
            "{error:#}"
        );
        assert_secret_free(&error);

        crate::linked::allow(fixture.root.path(), Uuid::new_v4(), "codex")?;
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("another profile's consent does not apply");
        assert!(error.to_string().contains("permission"), "{error:#}");

        crate::linked::allow(fixture.root.path(), scope.profile, "claude-code")?;
        assert!(
            fixture
                .harness
                .broker
                .request(linked_request(&fixture), scope)
                .await
                .is_err(),
            "consent for another tool does not apply"
        );
        Ok(())
    }

    #[tokio::test]
    async fn after_consent_the_key_reaches_the_server_and_nowhere_else() -> Result<()> {
        let fixture = linked_fixture(&format!(r#"{{"OPENAI_API_KEY":"{LINKED_KEY}"}}"#)).await?;
        let scope = fixture.harness.scope;
        crate::linked::allow(fixture.root.path(), scope.profile, "codex")?;
        let reply = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await?;
        let seen = fixture.harness.server.await?;
        assert!(
            seen.to_ascii_lowercase()
                .contains(&format!("authorization: bearer {LINKED_KEY}").to_ascii_lowercase())
        );
        assert_eq!(reply.body, b"fine");
        assert!(!format!("{reply:?}").contains(LINKED_KEY));
        assert!(!format!("{:?}", fixture.harness.broker).contains(LINKED_KEY));
        assert!(!format!("{:?}", fixture.sources).contains(LINKED_KEY));
        for entry in crate::linked::list(&fixture.sources, fixture.root.path(), scope.profile) {
            assert!(!format!("{entry:?}").contains(LINKED_KEY));
        }

        let mut pending = vec![fixture.root.path().to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let bytes = std::fs::read(&path)?;
                    assert!(
                        !bytes
                            .windows(LINKED_KEY.len())
                            .any(|window| window == LINKED_KEY.as_bytes()),
                        "the key reached {}",
                        path.display()
                    );
                }
            }
        }
        assert!(
            !fixture
                .harness
                .broker
                .credentials()
                .list(scope.profile)
                .await?
                .iter()
                .any(|credential| credential.id == fixture.id)
        );
        Ok(())
    }

    #[tokio::test]
    async fn oauth_only_or_changed_stores_fail_closed_without_a_secret() -> Result<()> {
        let fixture = linked_fixture(
            r#"{"OPENAI_API_KEY":null,"tokens":{"access_token":"chatgpt-oauth-fixture"}}"#,
        )
        .await?;
        let scope = fixture.harness.scope;
        crate::linked::allow(fixture.root.path(), scope.profile, "codex")?;
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("oauth only");
        assert!(error.to_string().contains("no API key"), "{error:#}");
        assert!(!format!("{error:#}").contains("chatgpt-oauth-fixture"));

        std::fs::remove_file(&fixture.sources.codex_auth_file)?;
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("store removed");
        assert_refused_by_allowlist(&error);
        Ok(())
    }

    #[tokio::test]
    async fn linked_credentials_bring_their_provider_host_and_nothing_wider() -> Result<()> {
        let mut fixture =
            linked_fixture(&format!(r#"{{"OPENAI_API_KEY":"{LINKED_KEY}"}}"#)).await?;
        fixture.harness.broker.linked_domain_override = None;
        let scope = fixture.harness.scope;
        let mut other_host = get("https://evil.example/v1");
        other_host.credential = Some(fixture.id);
        let error = fixture
            .harness
            .broker
            .request(other_host, scope)
            .await
            .expect_err("host outside the provider");
        assert_refused_by_allowlist(&error);
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("local server is not the provider host");
        assert_refused_by_allowlist(&error);

        let mut provider_host = get("https://api.openai.com/v1/models");
        provider_host.credential = Some(fixture.id);
        let error = fixture
            .harness
            .broker
            .request(provider_host, scope)
            .await
            .expect_err("allowlist passes, consent is still missing");
        assert!(error.to_string().contains("permission"), "{error:#}");
        Ok(())
    }

    #[tokio::test]
    async fn the_profile_allowlist_never_widens_where_a_linked_key_goes() -> Result<()> {
        let mut fixture =
            linked_fixture(&format!(r#"{{"OPENAI_API_KEY":"{LINKED_KEY}"}}"#)).await?;
        let scope = fixture.harness.scope;
        crate::linked::allow(fixture.root.path(), scope.profile, "codex")?;
        let other = TcpListener::bind("127.0.0.1:0").await?;
        let other_port = other.local_addr()?.port();
        fixture.harness.broker.allowed.push(AllowedEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: other_port,
        });
        let mut request = get(&format!("http://127.0.0.1:{other_port}/x"));
        request.credential = Some(fixture.id);
        let error = fixture
            .harness
            .broker
            .request(request, scope)
            .await
            .expect_err("allowlisted host that is not the provider's");
        assert_refused_by_allowlist(&error);
        assert_secret_free(&error);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), other.accept())
                .await
                .is_err(),
            "the other host was contacted"
        );
        // The provider's own host still works.
        let reply = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await?;
        assert_eq!(reply.body, b"fine");
        fixture.harness.server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_provider_without_a_known_host_cannot_receive_its_key() -> Result<()> {
        let mut fixture = linked_fixture("{}").await?;
        write_store(
            &fixture.sources.opencode_auth_file,
            &format!(r#"{{"openrouter":{{"type":"api","key":"{LINKED_KEY}"}}}}"#),
        )?;
        let link = Link {
            harness: agent_harness::HarnessId::Opencode,
            provider: "openrouter".into(),
        };
        fixture.id = crate::linked::id(&link);
        fixture.harness.broker.linked_domain_override = None;
        let scope = fixture.harness.scope;
        crate::linked::allow(fixture.root.path(), scope.profile, "opencode")?;
        fixture.harness.broker.allowed.push(AllowedEndpoint {
            scheme: "http".into(),
            host: "127.0.0.1".into(),
            port: fixture.harness.port,
        });
        let error = fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await
            .expect_err("no provider host");
        assert!(error.to_string().contains("no known API host"), "{error:#}");
        assert_secret_free(&error);
        Ok(())
    }

    #[tokio::test]
    async fn an_anthropic_key_is_sent_as_x_api_key() -> Result<()> {
        let mut fixture = linked_fixture("{}").await?;
        write_store(
            &fixture.sources.claude_config_file,
            &format!(r#"{{"primaryApiKey":"{LINKED_KEY}"}}"#),
        )?;
        let link = Link {
            harness: agent_harness::HarnessId::ClaudeCode,
            provider: "anthropic".into(),
        };
        fixture.id = crate::linked::id(&link);
        let scope = fixture.harness.scope;
        crate::linked::allow(fixture.root.path(), scope.profile, "claude-code")?;
        fixture
            .harness
            .broker
            .request(linked_request(&fixture), scope)
            .await?;
        let seen = fixture.harness.server.await?.to_ascii_lowercase();
        assert!(seen.contains(&format!("x-api-key: {LINKED_KEY}")), "{seen}");
        Ok(())
    }

    #[tokio::test]
    async fn caps_request_and_response_bodies() -> Result<()> {
        let oversized = vec![b'a'; MAX_BODY + 1];
        let (harness, _root) = harness(Injection::Bearer, ok_response("", &oversized)).await?;
        let url = format!("http://127.0.0.1:{}/x", harness.port);
        let mut request = get(&url);
        request.method = "POST".into();
        request.body = Some(oversized.clone());
        let error = harness
            .broker
            .request(request, harness.scope)
            .await
            .expect_err("request cap");
        assert!(error.to_string().contains("request body"));
        let error = harness
            .broker
            .request(get(&url), harness.scope)
            .await
            .expect_err("response cap");
        assert!(error.to_string().contains("response body"));
        Ok(())
    }

    #[tokio::test]
    async fn debug_redacts_secrets() -> Result<()> {
        let (harness, _root) = harness(Injection::Bearer, Vec::new()).await?;
        let stored = harness
            .broker
            .credentials()
            .list(harness.scope.profile)
            .await?;
        assert_eq!(stored.len(), 1);
        assert!(!format!("{:?}", harness.broker).contains(SECRET));
        assert!(!format!("{stored:?}").contains(SECRET));
        Ok(())
    }
}
