use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PercentEncodingMode, SignableBody, SignableRequest, SigningParams, SigningSettings,
    UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use http::Method;
use quick_xml::Reader;
use quick_xml::events::Event;
use sha2::{Digest, Sha256};
use url::Url;

use crate::connection::ConnectionConfig;
use crate::driver::{
    BrowserNode, BrowserNodeKind, DatabaseDriver, ObjectEntry, QueryExecution, QueryResult,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PREVIEW_BYTES: usize = 1024 * 1024;
const BROWSER_MAX_KEYS: usize = 200;
const HEX_SUMMARY_PREVIEW_BYTES: usize = 256;

#[derive(Debug, Clone)]
struct S3Credentials {
    access_key_id: String,
    secret_access_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BucketInfo {
    name: String,
    creation_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListObjectsResponse {
    common_prefixes: Vec<String>,
    contents: Vec<ObjectEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum S3Command {
    ListBuckets,
    ListObjects {
        bucket: String,
        prefix: Option<String>,
    },
    GetObject {
        bucket: String,
        key: String,
    },
    HeadObject {
        bucket: String,
        key: String,
    },
    DeleteObject {
        bucket: String,
        key: String,
    },
}

pub struct S3Driver {
    client: reqwest::Client,
    base_url: Url,
    region: String,
    path_style: bool,
    default_bucket: Option<String>,
    credentials: Option<S3Credentials>,
}

impl S3Driver {
    pub fn new(config: &ConnectionConfig) -> Result<Self> {
        let region = config
            .region
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("us-east-1")
            .to_string();

        let custom_endpoint = config
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let base_url = build_base_url(custom_endpoint, &region, config.use_tls)?;
        let path_style = config.path_style || custom_endpoint.is_some();

        let default_bucket = {
            let trimmed = config.database.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };

        let access_key_id = config.username.trim();
        let secret_access_key = config.password.trim();
        let credentials = match (access_key_id.is_empty(), secret_access_key.is_empty()) {
            (true, true) => None,
            (false, false) => Some(S3Credentials {
                access_key_id: access_key_id.to_string(),
                secret_access_key: secret_access_key.to_string(),
            }),
            _ => bail!(
                "Both Access Key ID and Secret Access Key must be provided for signed S3 requests (or leave both empty for anonymous access)"
            ),
        };

        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("failed to build S3 HTTP client")?;

        Ok(Self {
            client,
            base_url,
            region,
            path_style,
            default_bucket,
            credentials,
        })
    }

    fn build_url(
        &self,
        bucket: Option<&str>,
        key: Option<&str>,
        query_parameters: &[(&str, &str)],
    ) -> Result<Url> {
        build_request_url(
            &self.base_url,
            self.path_style,
            bucket,
            key,
            query_parameters,
        )
    }

    async fn send_request(
        &self,
        method: Method,
        url: &Url,
        body: &[u8],
    ) -> Result<reqwest::Response> {
        let payload_hash = sha256_hex(body);
        let host_header = format_host_header(url)?;

        let mut http_request = http::Request::builder()
            .method(method.clone())
            .uri(url.as_str())
            .header("host", &host_header)
            .header("x-amz-content-sha256", &payload_hash)
            .body(())
            .context("failed to build HTTP request for S3")?;

        if let Some(credentials) = &self.credentials {
            let aws_credentials = Credentials::new(
                &credentials.access_key_id,
                &credentials.secret_access_key,
                None,
                None,
                "db_client_s3",
            );
            let identity = aws_credentials.into();

            // S3 requires single percent-encoding and disabled URI path normalization.
            let mut signing_settings = SigningSettings::default();
            signing_settings.percent_encoding_mode = PercentEncodingMode::Single;
            signing_settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;

            let v4_params = v4::SigningParams::builder()
                .identity(&identity)
                .region(&self.region)
                .name("s3")
                .time(SystemTime::now())
                .settings(signing_settings)
                .build()
                .map_err(|error| anyhow!("failed to build AWS SigV4 parameters: {error}"))?;
            let signing_params = SigningParams::from(v4_params);

            let signable_headers = [
                ("host", host_header.as_str()),
                ("x-amz-content-sha256", payload_hash.as_str()),
            ];
            let signable_request = SignableRequest::new(
                method.as_str(),
                url.as_str(),
                signable_headers.into_iter(),
                SignableBody::Bytes(body),
            )
            .map_err(|error| anyhow!("failed to build signable S3 request: {error}"))?;

            let (signing_instructions, _signature) = sign(signable_request, &signing_params)
                .map_err(|error| anyhow!("failed to sign S3 request: {error}"))?
                .into_parts();
            signing_instructions.apply_to_request_http1x(&mut http_request);
        }

        let reqwest_method = reqwest::Method::from_bytes(http_request.method().as_str().as_bytes())
            .context("invalid HTTP method for S3 request")?;
        let mut request_builder = self.client.request(reqwest_method, url.as_str());

        for (header_name, header_value) in http_request.headers() {
            // Let reqwest derive Host / :authority from the URL for HTTP/2 compatibility.
            if header_name.as_str().eq_ignore_ascii_case("host") {
                continue;
            }
            request_builder = request_builder.header(header_name.as_str(), header_value.as_bytes());
        }

        if !body.is_empty() {
            request_builder = request_builder.body(body.to_vec());
        }

        let response = request_builder
            .send()
            .await
            .with_context(|| format!("S3 request failed: {method} {url}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let error_body = response.text().await.unwrap_or_default();
            let detail = extract_s3_error_message(&error_body);
            if detail.is_empty() {
                bail!("S3 request failed with HTTP {status}");
            } else {
                bail!("S3 request failed with HTTP {status}: {detail}");
            }
        }

        Ok(response)
    }

    async fn list_buckets(&self) -> Result<Vec<BucketInfo>> {
        let url = self.build_url(None, None, &[])?;
        let response = self.send_request(Method::GET, &url, &[]).await?;
        let body = response
            .text()
            .await
            .context("failed to read S3 ListBuckets response")?;
        parse_list_buckets_xml(&body)
    }

    async fn list_objects_v2(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: usize,
        delimiter: Option<&str>,
    ) -> Result<ListObjectsResponse> {
        let max_keys_string = max_keys.clamp(1, 1000).to_string();
        let mut query_parameters = vec![("list-type", "2"), ("max-keys", max_keys_string.as_str())];
        if let Some(delimiter_value) = delimiter {
            query_parameters.push(("delimiter", delimiter_value));
        }
        if let Some(prefix_value) = prefix.filter(|value| !value.is_empty()) {
            query_parameters.push(("prefix", prefix_value));
        }

        let url = self.build_url(Some(bucket), None, &query_parameters)?;
        let response = self.send_request(Method::GET, &url, &[]).await?;
        let body = response
            .text()
            .await
            .context("failed to read S3 ListObjectsV2 response")?;
        parse_list_objects_v2_xml(&body)
    }
}

#[async_trait]
impl DatabaseDriver for S3Driver {
    async fn test_connection(&self) -> Result<()> {
        if let Some(bucket) = &self.default_bucket {
            self.list_objects_v2(bucket, None, 1, None).await?;
        } else {
            self.list_buckets().await?;
        }
        Ok(())
    }

    async fn list_children(&self, parent: Option<&BrowserNode>) -> Result<Vec<BrowserNode>> {
        match parent {
            None => {
                if let Some(bucket) = &self.default_bucket {
                    return Ok(vec![BrowserNode {
                        id: format!("bucket:{bucket}"),
                        label: bucket.clone(),
                        kind: BrowserNodeKind::Bucket,
                        expandable: true,
                        metadata: None,
                        default_query: Some(format!("LIST {bucket}")),
                    }]);
                }

                let buckets = self.list_buckets().await?;
                Ok(buckets
                    .into_iter()
                    .map(|bucket| {
                        let metadata = if bucket.creation_date.is_empty() {
                            None
                        } else {
                            Some(bucket.creation_date)
                        };
                        BrowserNode {
                            id: format!("bucket:{}", bucket.name),
                            label: bucket.name.clone(),
                            kind: BrowserNodeKind::Bucket,
                            expandable: true,
                            metadata,
                            default_query: Some(format!("LIST {}", bucket.name)),
                        }
                    })
                    .collect())
            }
            Some(node) if node.kind == BrowserNodeKind::Bucket => {
                let bucket = node.id.strip_prefix("bucket:").unwrap_or(&node.label);
                let listing = self
                    .list_objects_v2(bucket, None, BROWSER_MAX_KEYS, Some("/"))
                    .await?;
                Ok(listing_to_browser_nodes(bucket, "", listing))
            }
            Some(node) if node.kind == BrowserNodeKind::Prefix => {
                let Some(rest) = node.id.strip_prefix("prefix:") else {
                    return Ok(Vec::new());
                };
                let Some((bucket, prefix)) = rest.split_once(':') else {
                    return Ok(Vec::new());
                };
                let listing = self
                    .list_objects_v2(bucket, Some(prefix), BROWSER_MAX_KEYS, Some("/"))
                    .await?;
                Ok(listing_to_browser_nodes(bucket, prefix, listing))
            }
            Some(_) => Ok(Vec::new()),
        }
    }

    async fn execute(&self, query: &str, max_rows: usize) -> Result<QueryExecution> {
        let started_at = Instant::now();
        let command = parse_command(query)?;

        let result = match command {
            S3Command::ListBuckets => {
                let buckets = self.list_buckets().await?;
                let rows = buckets
                    .into_iter()
                    .map(|bucket| vec![bucket.name, bucket.creation_date])
                    .collect();
                QueryResult::Table {
                    columns: vec!["Bucket".to_string(), "Creation Date".to_string()],
                    rows,
                    truncated: false,
                }
            }
            S3Command::ListObjects { bucket, prefix } => {
                let listing = self
                    .list_objects_v2(&bucket, prefix.as_deref(), max_rows.min(1000), Some("/"))
                    .await?;
                let mut entries =
                    Vec::with_capacity(listing.common_prefixes.len() + listing.contents.len());
                for common_prefix in listing.common_prefixes {
                    entries.push(ObjectEntry {
                        key: common_prefix,
                        size: 0,
                        last_modified: String::new(),
                        etag: String::new(),
                        is_prefix: true,
                    });
                }
                entries.extend(listing.contents);
                QueryResult::Objects(entries)
            }
            S3Command::GetObject { bucket, key } => {
                let url = self.build_url(Some(&bucket), Some(&key), &[])?;
                let mut response = self.send_request(Method::GET, &url, &[]).await?;
                let content_type = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned);
                let content_length = response.content_length();

                let mut bytes = Vec::new();
                let mut truncated = false;
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .context("failed to read S3 object body")?
                {
                    let remaining = MAX_PREVIEW_BYTES.saturating_sub(bytes.len());
                    if chunk.len() > remaining {
                        if let Some(prefix_slice) = chunk.get(..remaining) {
                            bytes.extend_from_slice(prefix_slice);
                        }
                        truncated = true;
                        break;
                    }
                    bytes.extend_from_slice(&chunk);
                }

                if !truncated {
                    if let Ok(json_value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        return Ok(QueryExecution {
                            result: QueryResult::Json(json_value),
                            elapsed: started_at.elapsed(),
                        });
                    }
                }

                match std::str::from_utf8(&bytes) {
                    Ok(text) => {
                        let mut output = text.to_string();
                        if truncated {
                            output.push_str("\n\n... [truncated at 1 MiB preview limit]");
                        }
                        QueryResult::Text(output)
                    }
                    Err(_) => QueryResult::Text(format_binary_preview(
                        &bytes,
                        content_length,
                        content_type.as_deref(),
                        truncated,
                    )),
                }
            }
            S3Command::HeadObject { bucket, key } => {
                let url = self.build_url(Some(&bucket), Some(&key), &[])?;
                let response = self.send_request(Method::HEAD, &url, &[]).await?;

                let mut object = serde_json::Map::new();
                object.insert(
                    "status".to_string(),
                    serde_json::json!(response.status().as_u16()),
                );
                object.insert("bucket".to_string(), serde_json::json!(bucket));
                object.insert("key".to_string(), serde_json::json!(key));

                let tracked_headers = ["content-type", "content-length", "etag", "last-modified"];
                let mut headers_map = serde_json::Map::new();
                for header_name in tracked_headers {
                    if let Some(value) = response
                        .headers()
                        .get(header_name)
                        .and_then(|header| header.to_str().ok())
                    {
                        headers_map.insert(header_name.to_string(), serde_json::json!(value));
                    }
                }
                for (name, value) in response.headers() {
                    if name.as_str().starts_with("x-amz-meta-") {
                        if let Ok(text) = value.to_str() {
                            headers_map.insert(name.as_str().to_string(), serde_json::json!(text));
                        }
                    }
                }
                object.insert(
                    "headers".to_string(),
                    serde_json::Value::Object(headers_map),
                );

                QueryResult::Json(serde_json::Value::Object(object))
            }
            S3Command::DeleteObject { bucket, key } => {
                let url = self.build_url(Some(&bucket), Some(&key), &[])?;
                self.send_request(Method::DELETE, &url, &[]).await?;
                QueryResult::Text(format!("Deleted {bucket}/{key}"))
            }
        };

        Ok(QueryExecution {
            result,
            elapsed: started_at.elapsed(),
        })
    }

    async fn disconnect(&self) -> Result<()> {
        Ok(())
    }
}

fn build_base_url(custom_endpoint: Option<&str>, region: &str, use_tls: bool) -> Result<Url> {
    let scheme = if use_tls { "https" } else { "http" };
    let raw_url = match custom_endpoint {
        Some(endpoint) => {
            if endpoint.contains("://") {
                endpoint.to_string()
            } else {
                format!("{scheme}://{endpoint}")
            }
        }
        None => format!("{scheme}://s3.{region}.amazonaws.com"),
    };

    let mut url =
        Url::parse(&raw_url).with_context(|| format!("invalid S3 endpoint URL: {raw_url}"))?;
    if url.host_str().is_none() {
        bail!("S3 endpoint URL must include a host: {raw_url}");
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn build_request_url(
    base_url: &Url,
    path_style: bool,
    bucket: Option<&str>,
    key: Option<&str>,
    query_parameters: &[(&str, &str)],
) -> Result<Url> {
    let mut url = base_url.clone();

    if let Some(bucket_name) = bucket {
        if path_style {
            let mut segments = url
                .path_segments_mut()
                .map_err(|()| anyhow!("S3 base URL cannot be a base: {base_url}"))?;
            segments.pop_if_empty();
            segments.push(bucket_name);
            if let Some(object_key) = key {
                push_key_segments(&mut segments, object_key);
            }
        } else {
            let host = url
                .host_str()
                .ok_or_else(|| anyhow!("S3 base URL is missing a host: {base_url}"))?;
            let virtual_host = format!("{bucket_name}.{host}");
            url.set_host(Some(&virtual_host))
                .with_context(|| format!("invalid virtual-hosted S3 host: {virtual_host}"))?;
            if let Some(object_key) = key {
                let url_display = url.to_string();
                let mut segments = url
                    .path_segments_mut()
                    .map_err(|()| anyhow!("S3 URL cannot be a base: {url_display}"))?;
                segments.pop_if_empty();
                push_key_segments(&mut segments, object_key);
            }
        }
    }

    if !query_parameters.is_empty() {
        let mut sorted_parameters = query_parameters.to_vec();
        sorted_parameters.sort_by_key(|(name, _)| *name);
        let mut query_pairs = url.query_pairs_mut();
        for (name, value) in sorted_parameters {
            query_pairs.append_pair(name, value);
        }
    }

    Ok(url)
}

fn push_key_segments(segments: &mut url::PathSegmentsMut<'_>, object_key: &str) {
    let trimmed = object_key.trim_start_matches('/');
    if trimmed.is_empty() {
        return;
    }
    for segment in trimmed.split('/') {
        segments.push(segment);
    }
}

fn format_host_header(url: &Url) -> Result<String> {
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("S3 request URL is missing a host: {url}"))?;
    match url.port() {
        Some(port) => Ok(format!("{host}:{port}")),
        None => Ok(host.to_string()),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn listing_to_browser_nodes(
    bucket: &str,
    parent_prefix: &str,
    listing: ListObjectsResponse,
) -> Vec<BrowserNode> {
    let mut nodes = Vec::with_capacity(listing.common_prefixes.len() + listing.contents.len());

    for prefix in listing.common_prefixes {
        let display_label = prefix
            .strip_prefix(parent_prefix)
            .filter(|value| !value.is_empty())
            .unwrap_or(&prefix)
            .to_string();
        nodes.push(BrowserNode {
            id: format!("prefix:{bucket}:{prefix}"),
            label: display_label,
            kind: BrowserNodeKind::Prefix,
            expandable: true,
            metadata: None,
            default_query: Some(format!("LIST {bucket} {prefix}")),
        });
    }

    for object in listing.contents {
        if !parent_prefix.is_empty() && object.key == parent_prefix && object.size == 0 {
            continue;
        }
        let display_label = object
            .key
            .strip_prefix(parent_prefix)
            .filter(|value| !value.is_empty())
            .unwrap_or(&object.key)
            .to_string();
        nodes.push(BrowserNode {
            id: format!("object:{bucket}:{}", object.key),
            label: display_label,
            kind: BrowserNodeKind::Object,
            expandable: false,
            metadata: Some(format_human_size(object.size)),
            default_query: Some(format!("GET {bucket}/{}", object.key)),
        });
    }

    nodes
}

fn parse_command(query: &str) -> Result<S3Command> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        bail!("{}", usage_message());
    }

    let (verb, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((verb, remainder)) => (verb, remainder.trim()),
        None => (trimmed, ""),
    };

    match verb.to_ascii_uppercase().as_str() {
        "LIST" => {
            if rest.is_empty() {
                return Ok(S3Command::ListBuckets);
            }
            let (bucket_part, prefix_part) = match rest.split_once(char::is_whitespace) {
                Some((bucket, prefix)) => (bucket.trim(), Some(prefix.trim())),
                None => (rest, None),
            };
            if let Some((bucket, embedded_prefix)) = bucket_part.split_once('/') {
                if bucket.is_empty() {
                    bail!("Bucket name cannot be empty.\n{}", usage_message());
                }
                let prefix = if embedded_prefix.is_empty() {
                    prefix_part
                        .filter(|value| !value.is_empty())
                        .map(ToOwned::to_owned)
                } else {
                    Some(embedded_prefix.to_string())
                };
                Ok(S3Command::ListObjects {
                    bucket: bucket.to_string(),
                    prefix,
                })
            } else {
                Ok(S3Command::ListObjects {
                    bucket: bucket_part.to_string(),
                    prefix: prefix_part
                        .filter(|value| !value.is_empty())
                        .map(ToOwned::to_owned),
                })
            }
        }
        "GET" => {
            let (bucket, key) = parse_bucket_and_key(rest, "GET")?;
            Ok(S3Command::GetObject { bucket, key })
        }
        "HEAD" => {
            let (bucket, key) = parse_bucket_and_key(rest, "HEAD")?;
            Ok(S3Command::HeadObject { bucket, key })
        }
        "DELETE" => {
            let (bucket, key) = parse_bucket_and_key(rest, "DELETE")?;
            Ok(S3Command::DeleteObject { bucket, key })
        }
        other => bail!("Unrecognized S3 command '{other}'.\n{}", usage_message()),
    }
}

fn parse_bucket_and_key(argument: &str, verb: &str) -> Result<(String, String)> {
    let trimmed = argument.trim().trim_start_matches("s3://");
    let Some((bucket, key)) = trimmed.split_once('/') else {
        bail!("{verb} requires '<bucket>/<key>'.\n{}", usage_message());
    };
    let bucket = bucket.trim();
    let key = key.trim_start_matches('/');
    if bucket.is_empty() || key.is_empty() {
        bail!(
            "{verb} requires a non-empty '<bucket>/<key>'.\n{}",
            usage_message()
        );
    }
    Ok((bucket.to_string(), key.to_string()))
}

fn usage_message() -> &'static str {
    "Supported S3 commands:\n  LIST\n  LIST <bucket> [prefix]\n  GET <bucket>/<key>\n  HEAD <bucket>/<key>\n  DELETE <bucket>/<key>"
}

fn parse_list_buckets_xml(xml: &str) -> Result<Vec<BucketInfo>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut buckets = Vec::new();
    let mut in_bucket = false;
    let mut current_tag: Option<Vec<u8>> = None;
    let mut current_name = String::new();
    let mut current_creation_date = String::new();
    let mut current_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let local_name = element.local_name().as_ref().to_vec();
                if local_name == b"Bucket" {
                    in_bucket = true;
                    current_name.clear();
                    current_creation_date.clear();
                } else if in_bucket {
                    current_tag = Some(local_name);
                    current_text.clear();
                }
            }
            Ok(Event::End(element)) => {
                let local_name = element.local_name();
                if local_name.as_ref() == b"Bucket" {
                    if !current_name.is_empty() {
                        buckets.push(BucketInfo {
                            name: std::mem::take(&mut current_name),
                            creation_date: std::mem::take(&mut current_creation_date),
                        });
                    }
                    in_bucket = false;
                    current_tag = None;
                } else if in_bucket {
                    if let Some(tag) = current_tag.take() {
                        match tag.as_slice() {
                            b"Name" => current_name = std::mem::take(&mut current_text),
                            b"CreationDate" => {
                                current_creation_date = std::mem::take(&mut current_text);
                            }
                            _ => current_text.clear(),
                        }
                    }
                }
            }
            Ok(Event::Text(text)) if current_tag.is_some() => {
                let decoded = text
                    .decode()
                    .context("failed to decode XML text in ListBuckets response")?;
                current_text.push_str(&decoded);
            }
            Ok(Event::CData(cdata)) if current_tag.is_some() => {
                let decoded = cdata
                    .decode()
                    .context("failed to decode XML CDATA in ListBuckets response")?;
                current_text.push_str(&decoded);
            }
            Ok(Event::GeneralRef(reference)) if current_tag.is_some() => {
                append_xml_reference(&mut current_text, &reference)?;
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(anyhow!("failed to parse S3 ListBuckets XML: {error}")),
            _ => {}
        }
    }

    Ok(buckets)
}

fn parse_list_objects_v2_xml(xml: &str) -> Result<ListObjectsResponse> {
    let mut reader = Reader::from_str(xml);

    let mut common_prefixes = Vec::new();
    let mut contents = Vec::new();

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Root,
        CommonPrefixes,
        Contents,
    }

    let mut section = Section::Root;
    let mut current_tag: Option<Vec<u8>> = None;
    let mut current_text = String::new();

    let mut key = String::new();
    let mut size: u64 = 0;
    let mut last_modified = String::new();
    let mut etag = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let local_name = element.local_name().as_ref().to_vec();
                match (section, local_name.as_slice()) {
                    (Section::Root, b"CommonPrefixes") => {
                        section = Section::CommonPrefixes;
                    }
                    (Section::Root, b"Contents") => {
                        section = Section::Contents;
                        key.clear();
                        size = 0;
                        last_modified.clear();
                        etag.clear();
                    }
                    (Section::CommonPrefixes | Section::Contents, _) => {
                        current_tag = Some(local_name);
                        current_text.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::End(element)) => {
                let local_name = element.local_name();
                match (section, local_name.as_ref()) {
                    (Section::CommonPrefixes, b"CommonPrefixes") => {
                        section = Section::Root;
                        current_tag = None;
                    }
                    (Section::CommonPrefixes, _) => {
                        if let Some(tag) = current_tag.take() {
                            if tag.as_slice() == b"Prefix" && !current_text.is_empty() {
                                common_prefixes.push(std::mem::take(&mut current_text));
                            } else {
                                current_text.clear();
                            }
                        }
                    }
                    (Section::Contents, b"Contents") => {
                        if !key.is_empty() {
                            contents.push(ObjectEntry {
                                key: std::mem::take(&mut key),
                                size,
                                last_modified: std::mem::take(&mut last_modified),
                                etag: std::mem::take(&mut etag),
                                is_prefix: false,
                            });
                        }
                        section = Section::Root;
                        current_tag = None;
                    }
                    (Section::Contents, _) => {
                        if let Some(tag) = current_tag.take() {
                            match tag.as_slice() {
                                b"Key" => key = std::mem::take(&mut current_text),
                                b"Size" => {
                                    size = current_text.trim().parse::<u64>().unwrap_or(0);
                                    current_text.clear();
                                }
                                b"LastModified" => {
                                    last_modified = std::mem::take(&mut current_text);
                                }
                                b"ETag" => {
                                    etag = current_text.trim_matches('"').to_string();
                                    current_text.clear();
                                }
                                _ => current_text.clear(),
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(text)) if current_tag.is_some() => {
                let decoded = text
                    .decode()
                    .context("failed to decode XML text in ListObjectsV2 response")?;
                current_text.push_str(&decoded);
            }
            Ok(Event::CData(cdata)) if current_tag.is_some() => {
                let decoded = cdata
                    .decode()
                    .context("failed to decode XML CDATA in ListObjectsV2 response")?;
                current_text.push_str(&decoded);
            }
            Ok(Event::GeneralRef(reference)) if current_tag.is_some() => {
                append_xml_reference(&mut current_text, &reference)?;
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(anyhow!("failed to parse S3 ListObjectsV2 XML: {error}")),
            _ => {}
        }
    }

    Ok(ListObjectsResponse {
        common_prefixes,
        contents,
    })
}

fn append_xml_reference(
    output: &mut String,
    reference: &quick_xml::events::BytesRef<'_>,
) -> Result<()> {
    if let Some(character) = reference
        .resolve_char_ref()
        .context("failed to resolve XML character reference")?
    {
        output.push(character);
    } else {
        let entity = reference
            .decode()
            .context("failed to decode XML entity reference")?;
        match entity.as_ref() {
            "amp" => output.push('&'),
            "lt" => output.push('<'),
            "gt" => output.push('>'),
            "quot" => output.push('"'),
            "apos" => output.push('\''),
            other => {
                output.push('&');
                output.push_str(other);
                output.push(';');
            }
        }
    }
    Ok(())
}

fn extract_s3_error_message(xml: &str) -> String {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut code = String::new();
    let mut message = String::new();
    let mut current_tag: Option<Vec<u8>> = None;
    let mut current_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let local_name = element.local_name().as_ref().to_vec();
                if matches!(local_name.as_slice(), b"Code" | b"Message") {
                    current_tag = Some(local_name);
                    current_text.clear();
                }
            }
            Ok(Event::End(_)) => {
                if let Some(tag) = current_tag.take() {
                    match tag.as_slice() {
                        b"Code" => code = std::mem::take(&mut current_text),
                        b"Message" => message = std::mem::take(&mut current_text),
                        _ => current_text.clear(),
                    }
                }
            }
            Ok(Event::Text(text)) if current_tag.is_some() => {
                if let Ok(decoded) = text.decode() {
                    current_text.push_str(&decoded);
                }
            }
            Ok(Event::GeneralRef(reference)) if current_tag.is_some() => {
                if append_xml_reference(&mut current_text, &reference).is_err() {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    match (code.is_empty(), message.is_empty()) {
        (false, false) => format!("{code}: {message}"),
        (false, true) => code,
        (true, false) => message,
        (true, true) => xml.trim().chars().take(200).collect(),
    }
}

fn format_human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit_index = 0;
    while value >= 1024.0 && unit_index + 1 < UNITS.len() {
        value /= 1024.0;
        unit_index += 1;
    }
    let unit = UNITS.get(unit_index).copied().unwrap_or("TiB");
    format!("{value:.1} {unit}")
}

fn format_binary_preview(
    bytes: &[u8],
    content_length: Option<u64>,
    content_type: Option<&str>,
    truncated: bool,
) -> String {
    let mut output = String::new();
    let total_size = content_length.unwrap_or(bytes.len() as u64);
    output.push_str(&format!(
        "Binary object ({}, {} bytes previewed{})\n",
        format_human_size(total_size),
        bytes.len(),
        if truncated {
            ", truncated at 1 MiB"
        } else {
            ""
        }
    ));
    if let Some(mime_type) = content_type {
        output.push_str(&format!("Content-Type: {mime_type}\n"));
    }
    output.push('\n');

    let preview_len = bytes.len().min(HEX_SUMMARY_PREVIEW_BYTES);
    let preview_slice = bytes.get(..preview_len).unwrap_or(bytes);
    for (row_index, chunk) in preview_slice.chunks(16).enumerate() {
        let offset = row_index * 16;
        output.push_str(&format!("{offset:08x}  "));
        for byte_index in 0..16 {
            if let Some(byte) = chunk.get(byte_index) {
                output.push_str(&format!("{byte:02x} "));
            } else {
                output.push_str("   ");
            }
        }
        output.push(' ');
        for byte in chunk {
            let character = if byte.is_ascii_graphic() || *byte == b' ' {
                *byte as char
            } else {
                '.'
            };
            output.push(character);
        }
        output.push('\n');
    }

    if bytes.len() > HEX_SUMMARY_PREVIEW_BYTES {
        output.push_str(&format!(
            "... ({} more bytes omitted from hex preview)\n",
            bytes.len() - HEX_SUMMARY_PREVIEW_BYTES
        ));
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::DatabaseKind;

    #[test]
    fn parses_list_buckets_xml() -> Result<()> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Owner>
    <ID>owner-id</ID>
    <DisplayName>admin</DisplayName>
  </Owner>
  <Buckets>
    <Bucket>
      <Name>analytics-data</Name>
      <CreationDate>2024-01-15T10:30:00.000Z</CreationDate>
    </Bucket>
    <Bucket>
      <Name>backups-prod</Name>
      <CreationDate>2025-06-01T00:00:00.000Z</CreationDate>
    </Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#;

        let buckets = parse_list_buckets_xml(xml)?;
        assert_eq!(
            buckets,
            vec![
                BucketInfo {
                    name: "analytics-data".to_string(),
                    creation_date: "2024-01-15T10:30:00.000Z".to_string(),
                },
                BucketInfo {
                    name: "backups-prod".to_string(),
                    creation_date: "2025-06-01T00:00:00.000Z".to_string(),
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn parses_list_objects_v2_xml_with_prefixes_and_contents() -> Result<()> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>my-bucket</Name>
  <Prefix>logs/</Prefix>
  <KeyCount>3</KeyCount>
  <MaxKeys>200</MaxKeys>
  <Delimiter>/</Delimiter>
  <CommonPrefixes>
    <Prefix>logs/2025/</Prefix>
  </CommonPrefixes>
  <CommonPrefixes>
    <Prefix>logs/2026 &amp; archive/</Prefix>
  </CommonPrefixes>
  <Contents>
    <Key>logs/app.json</Key>
    <LastModified>2026-03-10T12:00:00.000Z</LastModified>
    <ETag>&quot;abc123def456&quot;</ETag>
    <Size>2048</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
</ListBucketResult>"#;

        let parsed = parse_list_objects_v2_xml(xml)?;
        assert_eq!(
            parsed.common_prefixes,
            vec!["logs/2025/".to_string(), "logs/2026 & archive/".to_string(),]
        );
        assert_eq!(
            parsed.contents,
            vec![ObjectEntry {
                key: "logs/app.json".to_string(),
                size: 2048,
                last_modified: "2026-03-10T12:00:00.000Z".to_string(),
                etag: "abc123def456".to_string(),
                is_prefix: false,
            }]
        );
        Ok(())
    }

    #[test]
    fn parses_s3_commands() -> Result<()> {
        assert_eq!(parse_command("LIST")?, S3Command::ListBuckets);
        assert_eq!(parse_command("  list  ")?, S3Command::ListBuckets);

        assert_eq!(
            parse_command("LIST my-bucket")?,
            S3Command::ListObjects {
                bucket: "my-bucket".to_string(),
                prefix: None,
            }
        );
        assert_eq!(
            parse_command("list my-bucket logs/2026/")?,
            S3Command::ListObjects {
                bucket: "my-bucket".to_string(),
                prefix: Some("logs/2026/".to_string()),
            }
        );
        assert_eq!(
            parse_command("LIST my-bucket/logs/2026/")?,
            S3Command::ListObjects {
                bucket: "my-bucket".to_string(),
                prefix: Some("logs/2026/".to_string()),
            }
        );

        assert_eq!(
            parse_command("GET my-bucket/path/to/file.json")?,
            S3Command::GetObject {
                bucket: "my-bucket".to_string(),
                key: "path/to/file.json".to_string(),
            }
        );
        assert_eq!(
            parse_command("head my-bucket/image.png")?,
            S3Command::HeadObject {
                bucket: "my-bucket".to_string(),
                key: "image.png".to_string(),
            }
        );
        assert_eq!(
            parse_command("DELETE my-bucket/tmp/old.log")?,
            S3Command::DeleteObject {
                bucket: "my-bucket".to_string(),
                key: "tmp/old.log".to_string(),
            }
        );

        assert!(parse_command("").is_err());
        assert!(parse_command("PUT my-bucket/file.txt").is_err());
        assert!(parse_command("GET my-bucket-without-key").is_err());
        assert!(parse_command("HEAD my-bucket/").is_err());
        assert!(parse_command("DELETE /only-key").is_err());
        Ok(())
    }

    #[test]
    fn builds_virtual_hosted_and_path_style_urls() -> Result<()> {
        let mut aws_config = ConnectionConfig::new("AWS S3", DatabaseKind::S3);
        aws_config.region = Some("us-west-2".to_string());
        aws_config.path_style = false;
        let aws_driver = S3Driver::new(&aws_config)?;

        let aws_service_url = aws_driver.build_url(None, None, &[])?;
        assert_eq!(
            aws_service_url.as_str(),
            "https://s3.us-west-2.amazonaws.com/"
        );

        let aws_list_url = aws_driver.build_url(
            Some("my-bucket"),
            None,
            &[("list-type", "2"), ("delimiter", "/"), ("prefix", "logs/")],
        )?;
        assert_eq!(
            aws_list_url.as_str(),
            "https://my-bucket.s3.us-west-2.amazonaws.com/?delimiter=%2F&list-type=2&prefix=logs%2F"
        );

        let aws_object_url =
            aws_driver.build_url(Some("my-bucket"), Some("dir/my file.json"), &[])?;
        assert_eq!(
            aws_object_url.as_str(),
            "https://my-bucket.s3.us-west-2.amazonaws.com/dir/my%20file.json"
        );

        let mut minio_config = ConnectionConfig::new("MinIO", DatabaseKind::S3);
        minio_config.endpoint = Some("http://127.0.0.1:9000".to_string());
        minio_config.path_style = true;
        let minio_driver = S3Driver::new(&minio_config)?;

        let minio_object_url =
            minio_driver.build_url(Some("uploads"), Some("2026/report.csv"), &[])?;
        assert_eq!(
            minio_object_url.as_str(),
            "http://127.0.0.1:9000/uploads/2026/report.csv"
        );

        let mut r2_config = ConnectionConfig::new("Cloudflare R2", DatabaseKind::S3);
        r2_config.endpoint = Some("https://account123.r2.cloudflarestorage.com".to_string());
        r2_config.region = Some("auto".to_string());
        r2_config.path_style = false;
        let r2_driver = S3Driver::new(&r2_config)?;

        let r2_list_url = r2_driver.build_url(Some("assets"), None, &[("list-type", "2")])?;
        assert_eq!(
            r2_list_url.as_str(),
            "https://account123.r2.cloudflarestorage.com/assets?list-type=2"
        );

        Ok(())
    }
}
