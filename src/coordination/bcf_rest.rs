//! SSRF-hardened buildingSMART BCF 3.0 Foundations/Topics REST client.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use super::bcf::{BcfComment, BcfTopic, BcfViewpoint, validate_png_bytes};
use super::error::CoordinationError;

/// TCP/TLS connect timeout for outbound BCF 3.0 REST requests.
pub const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default per-request timeout for BCF 3.0 REST calls.
pub const DEFAULT_BCF_REST_TIMEOUT: Duration = Duration::from_secs(30);

/// Hard upper bound on HTTP response body size (8 MiB) accepted from a BCF 3.0 server.
pub const MAX_BCF_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Bearer token wrapper that always masks its value in `Debug` and `Display` output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RedactedToken(String);

impl RedactedToken {
    /// Wraps a token string so it is never formatted into logs or error messages.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// Exposes the raw token string solely for constructing outbound authorization headers.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the underlying token string is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for RedactedToken {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RedactedToken {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for RedactedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Returns `true` when `host` (with or without brackets on `::1`) is an allowed loopback target.
fn is_loopback_endpoint_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "[::1]"
        || host == "::1"
}

/// Validates and normalizes a BCF 3.0 REST base URL with strict SSRF protection.
///
/// Requires `https://` for remote hosts and permits `http://` strictly for loopback hosts
/// (`localhost`, `127.0.0.1`, `[::1]`, `::1`). Rejects empty strings, malformed URLs, embedded
/// userinfo credentials, query strings, fragments, and non-HTTP(S) schemes.
pub fn validate_bcf_base_url(raw: &str) -> Result<Url, CoordinationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoordinationError::InvalidInput(
            "BCF base_url must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|err| {
        CoordinationError::InvalidInput(format!("malformed BCF base_url `{trimmed}`: {err}"))
    })?;

    if parsed.cannot_be_a_base() {
        return Err(CoordinationError::InvalidInput(format!(
            "BCF base_url `{trimmed}` is missing a host authority"
        )));
    }

    let scheme = parsed.scheme();
    if scheme != "https" && scheme != "http" {
        return Err(CoordinationError::InvalidInput(format!(
            "unsupported BCF base_url scheme `{scheme}`: only https:// (or loopback http://) is allowed"
        )));
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoordinationError::InvalidInput(
            "BCF base_url must not contain embedded userinfo credentials".to_owned(),
        ));
    }

    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoordinationError::InvalidInput(
            "BCF base_url must not contain query parameters or fragments".to_owned(),
        ));
    }

    let host = parsed.host_str().filter(|h| !h.is_empty()).ok_or_else(|| {
        CoordinationError::InvalidInput("BCF base_url is missing a valid host".to_owned())
    })?;

    if scheme == "http" && !is_loopback_endpoint_host(host) {
        return Err(CoordinationError::InvalidInput(format!(
            "insecure http:// base_url is only allowed for loopback hosts (localhost, 127.0.0.1, [::1]), got `{host}`"
        )));
    }

    let normalized_raw = trimmed.trim_end_matches('/');
    if normalized_raw.len() == trimmed.len() {
        return Ok(parsed);
    }
    Url::parse(normalized_raw).map_err(|err| {
        CoordinationError::InvalidInput(format!("malformed BCF base_url `{trimmed}`: {err}"))
    })
}

/// Validates a single URL path segment (project ID, topic GUID, or viewpoint GUID).
fn validate_path_segment<'a>(label: &str, value: &'a str) -> Result<&'a str, CoordinationError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoordinationError::InvalidInput(format!(
            "BCF {label} must not be empty"
        )));
    }
    if trimmed != value
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('%')
        || trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(CoordinationError::InvalidInput(format!(
            "BCF {label} contains invalid URL path characters: `{value}`"
        )));
    }
    Ok(trimmed)
}

/// Reads an HTTP response body while enforcing an upper `max_bytes` cap (at most
/// [`MAX_BCF_RESPONSE_BYTES`]).
pub async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CoordinationError> {
    let limit = max_bytes.min(MAX_BCF_RESPONSE_BYTES);
    if let Some(content_len) = resp.content_length()
        && content_len > limit as u64
    {
        return Err(CoordinationError::Http(format!(
            "HTTP response body exceeds {limit} byte limit (Content-Length: {content_len})"
        )));
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| CoordinationError::Http(format!("failed to read HTTP body: {err}")))?
    {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(CoordinationError::Http(format!(
                "HTTP response body exceeds {limit} byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

/// Configuration for [`BcfRestClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BcfRestConfig {
    /// Base URL of the BCF 3.0 server (without `/bcf/3.0/...`).
    pub base_url: String,
    /// BCF project identifier used in `/bcf/3.0/projects/{project_id}/...` routes.
    pub project_id: String,
    /// Optional OAuth2 / Bearer access token sent in `Authorization: Bearer <token>`.
    pub bearer_token: Option<RedactedToken>,
    /// Per-request total timeout.
    pub timeout: Duration,
    /// Maximum HTTP response body size in bytes (clamped to [`MAX_BCF_RESPONSE_BYTES`]).
    pub max_body_bytes: usize,
}

impl BcfRestConfig {
    /// Creates a [`BcfRestConfig`] with default timeout (30 s) and 8 MiB response body cap.
    #[must_use]
    pub fn new(base_url: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            project_id: project_id.into(),
            bearer_token: None,
            timeout: DEFAULT_BCF_REST_TIMEOUT,
            max_body_bytes: MAX_BCF_RESPONSE_BYTES,
        }
    }

    /// Attaches a [`RedactedToken`] bearer credential to this configuration.
    #[must_use]
    pub fn with_bearer_token(mut self, token: RedactedToken) -> Self {
        self.bearer_token = Some(token);
        self
    }

    /// Sets the per-request timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the maximum HTTP response body size in bytes (capped at [`MAX_BCF_RESPONSE_BYTES`]).
    #[must_use]
    pub const fn with_max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.max_body_bytes = max_body_bytes;
        self
    }
}

/// Hardened HTTP client for the buildingSMART BCF 3.0 Foundations/Topics REST API.
#[derive(Debug, Clone)]
pub struct BcfRestClient {
    base_url: Url,
    project_id: String,
    bearer_token: Option<RedactedToken>,
    max_body_bytes: usize,
    client: reqwest::Client,
}

impl BcfRestClient {
    /// Validates `cfg` and constructs a redirect-free, timeout-bounded [`BcfRestClient`].
    pub fn new(cfg: BcfRestConfig) -> Result<Self, CoordinationError> {
        let base_url = validate_bcf_base_url(&cfg.base_url)?;
        let project_id = validate_path_segment("project_id", &cfg.project_id)?.to_owned();
        if cfg.timeout.is_zero() {
            return Err(CoordinationError::InvalidInput(
                "BCF REST timeout must be greater than zero".to_owned(),
            ));
        }
        if cfg.max_body_bytes == 0 {
            return Err(CoordinationError::InvalidInput(
                "BCF REST max_body_bytes must be greater than zero".to_owned(),
            ));
        }
        let max_body_bytes = cfg.max_body_bytes.min(MAX_BCF_RESPONSE_BYTES);

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(cfg.timeout)
            .build()
            .map_err(|err| {
                CoordinationError::Http(format!("failed to build BCF HTTP client: {err}"))
            })?;

        Ok(Self {
            base_url,
            project_id,
            bearer_token: cfg.bearer_token,
            max_body_bytes,
            client,
        })
    }

    /// Returns the validated, normalized BCF server base URL.
    #[must_use]
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Returns the configured BCF project identifier.
    #[must_use]
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Lists all BCF 3.0 topics for the configured project
    /// (`GET {base}/bcf/3.0/projects/{project_id}/topics`).
    pub async fn list_topics(&self) -> Result<Vec<BcfTopic>, CoordinationError> {
        let url = self.project_endpoint(format_args!("topics"));
        self.get_json(url, "list_topics").await
    }

    /// Creates a BCF 3.0 topic in the configured project
    /// (`POST {base}/bcf/3.0/projects/{project_id}/topics`).
    pub async fn create_topic(&self, topic: &BcfTopic) -> Result<BcfTopic, CoordinationError> {
        let url = self.project_endpoint(format_args!("topics"));
        self.post_json(url, topic, "create_topic").await
    }

    /// Lists comments attached to `topic_guid`
    /// (`GET {base}/bcf/3.0/projects/{project_id}/topics/{topic_guid}/comments`).
    pub async fn list_comments(
        &self,
        topic_guid: &str,
    ) -> Result<Vec<BcfComment>, CoordinationError> {
        let topic_guid = validate_path_segment("topic_guid", topic_guid)?;
        let url = self.project_endpoint(format_args!("topics/{topic_guid}/comments"));
        self.get_json(url, "list_comments").await
    }

    /// Creates a comment on `topic_guid`
    /// (`POST {base}/bcf/3.0/projects/{project_id}/topics/{topic_guid}/comments`).
    pub async fn create_comment(
        &self,
        topic_guid: &str,
        comment: &BcfComment,
    ) -> Result<BcfComment, CoordinationError> {
        let topic_guid = validate_path_segment("topic_guid", topic_guid)?;
        let url = self.project_endpoint(format_args!("topics/{topic_guid}/comments"));
        self.post_json(url, comment, "create_comment").await
    }

    /// Lists viewpoints attached to `topic_guid`
    /// (`GET {base}/bcf/3.0/projects/{project_id}/topics/{topic_guid}/viewpoints`).
    pub async fn list_viewpoints(
        &self,
        topic_guid: &str,
    ) -> Result<Vec<BcfViewpoint>, CoordinationError> {
        let topic_guid = validate_path_segment("topic_guid", topic_guid)?;
        let url = self.project_endpoint(format_args!("topics/{topic_guid}/viewpoints"));
        self.get_json(url, "list_viewpoints").await
    }

    /// Creates a viewpoint on `topic_guid`
    /// (`POST {base}/bcf/3.0/projects/{project_id}/topics/{topic_guid}/viewpoints`).
    pub async fn create_viewpoint(
        &self,
        topic_guid: &str,
        viewpoint: &BcfViewpoint,
    ) -> Result<BcfViewpoint, CoordinationError> {
        let topic_guid = validate_path_segment("topic_guid", topic_guid)?;
        let url = self.project_endpoint(format_args!("topics/{topic_guid}/viewpoints"));
        self.post_json(url, viewpoint, "create_viewpoint").await
    }

    /// Fetches and PNG-validates a viewpoint snapshot image
    /// (`GET {base}/bcf/3.0/projects/{project_id}/topics/{topic_guid}/viewpoints/{vp_guid}/snapshot`).
    pub async fn fetch_viewpoint_snapshot(
        &self,
        topic_guid: &str,
        vp_guid: &str,
    ) -> Result<Vec<u8>, CoordinationError> {
        let topic_guid = validate_path_segment("topic_guid", topic_guid)?;
        let vp_guid = validate_path_segment("vp_guid", vp_guid)?;
        let url = self.project_endpoint(format_args!(
            "topics/{topic_guid}/viewpoints/{vp_guid}/snapshot"
        ));
        let req = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, "image/png");
        let bytes = self.send_and_read(req).await?;
        validate_png_bytes(&bytes)?;
        Ok(bytes)
    }

    fn project_endpoint(&self, rel: fmt::Arguments<'_>) -> String {
        let base = self.base_url.as_str().trim_end_matches('/');
        format!("{base}/bcf/3.0/projects/{}/{rel}", self.project_id)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: String,
        op: &str,
    ) -> Result<T, CoordinationError> {
        let req = self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json");
        let bytes = self.send_and_read(req).await?;
        parse_json_body(&bytes, op)
    }

    async fn post_json<B: Serialize + ?Sized, T: serde::de::DeserializeOwned>(
        &self,
        url: String,
        body: &B,
        op: &str,
    ) -> Result<T, CoordinationError> {
        let req = self
            .client
            .post(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(body);
        let bytes = self.send_and_read(req).await?;
        parse_json_body(&bytes, op)
    }

    fn bearer_token(&self) -> Option<&str> {
        self.bearer_token
            .as_ref()
            .map(|token| token.expose().trim())
            .filter(|s| !s.is_empty())
    }

    async fn send_and_read(
        &self,
        mut req: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, CoordinationError> {
        if let Some(token) = self.bearer_token() {
            req = req.bearer_auth(token);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| CoordinationError::Http(format!("BCF REST request failed: {err}")))?;
        let status = resp.status();

        if status.as_u16() == 401 || status.as_u16() == 403 {
            let detail = read_error_snippet(resp, self.max_body_bytes).await;
            return Err(CoordinationError::Auth(format!(
                "BCF REST authentication failed ({status}): {detail}"
            )));
        }

        if status.is_redirection() {
            return Err(CoordinationError::Http(format!(
                "BCF REST server returned redirect ({status}); redirects are disabled"
            )));
        }

        if !status.is_success() {
            let detail = read_error_snippet(resp, self.max_body_bytes).await;
            return Err(CoordinationError::Http(format!(
                "BCF REST server returned HTTP {status}: {detail}"
            )));
        }

        read_bounded_body(resp, self.max_body_bytes).await
    }
}

async fn read_error_snippet(resp: reqwest::Response, max_bytes: usize) -> String {
    let cap = max_bytes.min(4096);
    match read_bounded_body(resp, cap).await {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                "empty response body".to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        Err(err) => err.to_string(),
    }
}

fn parse_json_body<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    op: &str,
) -> Result<T, CoordinationError> {
    serde_json::from_slice(bytes).map_err(|err| {
        CoordinationError::Http(format!(
            "failed to parse BCF REST {op} JSON response: {err}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use aecr_pig::ElementGuid;

    use super::*;
    use crate::coordination::bcf::PNG_MAGIC;

    #[test]
    fn validate_bcf_base_url_ssrf_guards() -> Result<(), CoordinationError> {
        let https_url = validate_bcf_base_url("https://bcf.example.com:8443/api/")?;
        assert_eq!(https_url.as_str(), "https://bcf.example.com:8443/api");

        let loopback_ip = validate_bcf_base_url("http://127.0.0.1:8080/")?;
        assert_eq!(loopback_ip.as_str(), "http://127.0.0.1:8080/");

        let loopback_name = validate_bcf_base_url("http://localhost:9000")?;
        assert_eq!(loopback_name.host_str(), Some("localhost"));

        let loopback_v6 = validate_bcf_base_url("http://[::1]:8080")?;
        assert_eq!(loopback_v6.host_str(), Some("[::1]"));

        let rejected = [
            "",
            "   ",
            "http://bcf.example.com",
            "http://169.254.169.254/latest",
            "ftp://bcf.example.com",
            "https://user:pass@bcf.example.com",
            "https://user@bcf.example.com",
            "https://bcf.example.com?token=abc",
            "https://bcf.example.com#section",
            "not-a-url",
        ];
        for bad in rejected {
            let res = validate_bcf_base_url(bad);
            assert!(
                matches!(res, Err(CoordinationError::InvalidInput(_))),
                "expected InvalidInput for `{bad}`, got {res:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn redacted_token_masks_debug_and_display() {
        let raw = "bcf-secret-token-9999";
        let token = RedactedToken::new(raw);
        assert_eq!(format!("{token:?}"), "[REDACTED]");
        assert_eq!(format!("{token}"), "[REDACTED]");
        assert_eq!(token.expose(), raw);
        assert!(!token.is_empty());

        let cfg = BcfRestConfig::new("https://bcf.example.com", "proj-1").with_bearer_token(token);
        let dbg = format!("{cfg:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(raw));
    }

    #[test]
    fn path_segment_validation_rejects_traversal() {
        for bad_id in ["", " ", "../other", "a/b", "a?b=1", "a#frag", "a%2fb"] {
            let cfg = BcfRestConfig::new("http://127.0.0.1:8080", bad_id);
            let res = BcfRestClient::new(cfg);
            assert!(
                matches!(res, Err(CoordinationError::InvalidInput(_))),
                "expected InvalidInput for project_id `{bad_id}`"
            );
        }
    }

    fn minimal_valid_png() -> Vec<u8> {
        let mut png = Vec::from(PNG_MAGIC);
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0_u8; 13]);
        png.extend_from_slice(&[0_u8; 4]);
        png.extend_from_slice(&0_u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        png
    }

    #[derive(Default)]
    struct MockBcfState {
        topics: Vec<BcfTopic>,
        comments: Vec<BcfComment>,
        viewpoints: Vec<BcfViewpoint>,
        snapshot_png: Vec<u8>,
    }

    fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, String, Vec<u8>)> {
        let mut raw = Vec::new();
        let mut chunk = [0_u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if raw.len() > 64 * 1024 {
                return None;
            }
        };

        let header_text = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let mut lines = header_text.split("\r\n");
        let req_line = lines.next()?;
        let mut parts = req_line.split_whitespace();
        let method = parts.next()?.to_owned();
        let path = parts.next()?.to_owned();

        let mut content_len: usize = 0;
        let mut auth = String::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    content_len = v.trim().parse().unwrap_or(0);
                } else if k.eq_ignore_ascii_case("authorization") {
                    auth = v.trim().to_owned();
                }
            }
        }

        let mut body = raw[header_end..].to_vec();
        while body.len() < content_len {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(content_len);
        Some((method, path, auth, body))
    }

    fn write_http_response(
        stream: &mut TcpStream,
        status: &str,
        content_type: &str,
        extra_headers: &str,
        body: &[u8],
    ) {
        let header = format!(
            "HTTP/1.1 {status}\r\n\
             Content-Type: {content_type}\r\n\
             Content-Length: {}\r\n\
             {extra_headers}\
             Connection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    #[tokio::test]
    async fn bcf_rest_loopback_roundtrip_topics_comments_viewpoints_and_snapshot()
    -> Result<(), CoordinationError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|err| CoordinationError::Http(format!("bind failed: {err}")))?;
        let addr = listener
            .local_addr()
            .map_err(|err| CoordinationError::Http(format!("local_addr failed: {err}")))?;

        let png_bytes = minimal_valid_png();
        let state = Arc::new(Mutex::new(MockBcfState {
            snapshot_png: png_bytes.clone(),
            ..MockBcfState::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let server_handle = thread::spawn(move || {
            for incoming in listener.incoming() {
                if server_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Some((method, path, auth, body)) = read_http_request(&mut stream) else {
                    continue;
                };

                if auth != "Bearer test-bcf-token" {
                    write_http_response(
                        &mut stream,
                        "401 Unauthorized",
                        "text/plain",
                        "",
                        b"invalid bearer token",
                    );
                    continue;
                }

                let Ok(mut guard) = server_state.lock() else {
                    write_http_response(
                        &mut stream,
                        "500 Internal Server Error",
                        "text/plain",
                        "",
                        b"lock poisoned",
                    );
                    continue;
                };

                match (method.as_str(), path.as_str()) {
                    ("POST", "/bcf/3.0/projects/proj-1/topics") => {
                        if let Ok(topic) = serde_json::from_slice::<BcfTopic>(&body) {
                            guard.topics.push(topic.clone());
                            if let Ok(resp) = serde_json::to_vec(&topic) {
                                write_http_response(
                                    &mut stream,
                                    "201 Created",
                                    "application/json",
                                    "",
                                    &resp,
                                );
                            }
                        } else {
                            write_http_response(
                                &mut stream,
                                "400 Bad Request",
                                "text/plain",
                                "",
                                b"bad topic",
                            );
                        }
                    }
                    ("GET", "/bcf/3.0/projects/proj-1/topics") => {
                        if let Ok(resp) = serde_json::to_vec(&guard.topics) {
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                "",
                                &resp,
                            );
                        }
                    }
                    ("POST", "/bcf/3.0/projects/proj-1/topics/topic-1/comments") => {
                        if let Ok(comment) = serde_json::from_slice::<BcfComment>(&body) {
                            guard.comments.push(comment.clone());
                            if let Ok(resp) = serde_json::to_vec(&comment) {
                                write_http_response(
                                    &mut stream,
                                    "201 Created",
                                    "application/json",
                                    "",
                                    &resp,
                                );
                            }
                        }
                    }
                    ("GET", "/bcf/3.0/projects/proj-1/topics/topic-1/comments") => {
                        if let Ok(resp) = serde_json::to_vec(&guard.comments) {
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                "",
                                &resp,
                            );
                        }
                    }
                    ("POST", "/bcf/3.0/projects/proj-1/topics/topic-1/viewpoints") => {
                        if let Ok(vp) = serde_json::from_slice::<BcfViewpoint>(&body) {
                            guard.viewpoints.push(vp.clone());
                            if let Ok(resp) = serde_json::to_vec(&vp) {
                                write_http_response(
                                    &mut stream,
                                    "201 Created",
                                    "application/json",
                                    "",
                                    &resp,
                                );
                            }
                        }
                    }
                    ("GET", "/bcf/3.0/projects/proj-1/topics/topic-1/viewpoints") => {
                        if let Ok(resp) = serde_json::to_vec(&guard.viewpoints) {
                            write_http_response(
                                &mut stream,
                                "200 OK",
                                "application/json",
                                "",
                                &resp,
                            );
                        }
                    }
                    ("GET", "/bcf/3.0/projects/proj-1/topics/topic-1/viewpoints/vp-1/snapshot") => {
                        write_http_response(
                            &mut stream,
                            "200 OK",
                            "image/png",
                            "",
                            &guard.snapshot_png,
                        );
                    }
                    (
                        "GET",
                        "/bcf/3.0/projects/proj-1/topics/topic-1/viewpoints/bad-png/snapshot",
                    ) => {
                        write_http_response(&mut stream, "200 OK", "image/png", "", b"NOT_A_PNG");
                    }
                    ("GET", "/bcf/3.0/projects/proj-1/topics/redir/comments") => {
                        write_http_response(
                            &mut stream,
                            "302 Found",
                            "text/plain",
                            "Location: http://169.254.169.254/\r\n",
                            b"",
                        );
                    }
                    _ => {
                        write_http_response(
                            &mut stream,
                            "404 Not Found",
                            "text/plain",
                            "",
                            b"not found",
                        );
                    }
                }
            }
        });

        let base_url = format!("http://{addr}");
        let cfg = BcfRestConfig::new(&base_url, "proj-1")
            .with_bearer_token(RedactedToken::new("test-bcf-token"))
            .with_timeout(Duration::from_secs(5));
        let client = BcfRestClient::new(cfg)?;

        let elem_guid = ElementGuid::from_seed(b"bcf-rest-elem-1");
        let topic = BcfTopic {
            guid: "topic-1".to_owned(),
            title: "Duct vs Beam Clash".to_owned(),
            description: "Hard clash on Level 2".to_owned(),
            status: "Active".to_owned(),
            priority: "Critical".to_owned(),
            assigned_to: Some("mep@aecr.dev".to_owned()),
            creation_date: "2026-12-09T09:00:00Z".to_owned(),
            creation_author: "coord@aecr.dev".to_owned(),
            clash_point: Some([12.5, 4.0, 3.2]),
            component_guids: vec![elem_guid.clone()],
            comments: Vec::new(),
            snapshot_png: None,
            viewpoints: Vec::new(),
        };

        let created_topic = client.create_topic(&topic).await?;
        assert_eq!(created_topic, topic);

        let listed_topics = client.list_topics().await?;
        assert_eq!(listed_topics, vec![topic]);

        let comment = BcfComment {
            guid: "comment-1".to_owned(),
            date: "2026-12-09T09:05:00Z".to_owned(),
            author: "mep@aecr.dev".to_owned(),
            comment: "Rerouting duct 150mm lower.".to_owned(),
        };
        let created_comment = client.create_comment("topic-1", &comment).await?;
        assert_eq!(created_comment, comment);

        let listed_comments = client.list_comments("topic-1").await?;
        assert_eq!(listed_comments, vec![comment]);

        let viewpoint = BcfViewpoint {
            guid: "vp-1".to_owned(),
            viewpoint_file: "viewpoint.bcfv".to_owned(),
            snapshot_file: Some("snapshot.png".to_owned()),
            clash_point: Some([12.5, 4.0, 3.2]),
            component_guids: vec![elem_guid],
            snapshot_png: None,
        };
        let created_vp = client.create_viewpoint("topic-1", &viewpoint).await?;
        assert_eq!(created_vp, viewpoint);

        let listed_vps = client.list_viewpoints("topic-1").await?;
        assert_eq!(listed_vps, vec![viewpoint]);

        let fetched_png = client.fetch_viewpoint_snapshot("topic-1", "vp-1").await?;
        assert_eq!(fetched_png, png_bytes);

        let bad_png_res = client.fetch_viewpoint_snapshot("topic-1", "bad-png").await;
        assert!(matches!(
            bad_png_res,
            Err(CoordinationError::InvalidArchive(_))
        ));

        let redir_res = client.list_comments("redir").await;
        assert!(matches!(redir_res, Err(CoordinationError::Http(_))));

        let unauth_client = BcfRestClient::new(
            BcfRestConfig::new(&base_url, "proj-1")
                .with_bearer_token(RedactedToken::new("wrong-token")),
        )?;
        let auth_res = unauth_client.list_topics().await;
        assert!(matches!(auth_res, Err(CoordinationError::Auth(_))));

        stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(addr);
        let _ = server_handle.join();
        Ok(())
    }
}
