//! Shared HTTP layer of the hosted providers: auth header, timeouts, error mapping and retries
//! for idempotent reads. Requests that can start a browser are never retried.

use std::fmt;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::{ClientOptions, ProviderKind};

pub(crate) const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRIES: u32 = 2;
const MAX_RETRY_WAIT: Duration = Duration::from_secs(5);

/// How the API key is sent.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // each variant is used by some provider features only
pub(crate) enum AuthStyle {
    /// `<header>: <key>`
    Header(&'static str),
    /// `Authorization: Bearer <key>`
    Bearer,
}

/// Resolve the API key: explicit key first, then the environment variable, but the environment
/// variable only when no custom `base_url` is set (a self-hosted or test server never sees it).
pub(crate) fn resolve_key(opts: &ClientOptions, env_var: &str) -> Option<SecretString> {
    if let Some(key) = &opts.api_key {
        return Some(key.clone());
    }
    if opts.base_url.is_some() {
        return None;
    }
    std::env::var(env_var)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(SecretString::from)
}

pub(crate) struct HttpClient {
    provider: ProviderKind,
    client: reqwest::Client,
    base: String,
    auth: Option<(AuthStyle, SecretString)>,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient")
            .field("provider", &self.provider)
            .field("base", &self.base)
            .field("auth", &self.auth.as_ref().map(|(style, _)| style))
            .finish()
    }
}

impl HttpClient {
    pub(crate) fn new(
        provider: ProviderKind,
        default_base: &str,
        opts: &ClientOptions,
        auth: Option<(AuthStyle, SecretString)>,
    ) -> Result<Self> {
        let base = opts
            .base_url
            .as_deref()
            .unwrap_or(default_base)
            .trim_end_matches('/')
            .to_string();
        let parsed = url::Url::parse(&base)
            .map_err(|e| Error::Config(format!("invalid base_url '{base}': {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::Config(format!(
                "base_url must be http(s), got '{base}'"
            )));
        }
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(opts.http_timeout.unwrap_or(DEFAULT_TIMEOUT))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            provider,
            client,
            base,
            auth,
        })
    }

    fn headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some((style, key)) = &self.auth {
            let (name, raw) = match style {
                AuthStyle::Header(name) => (
                    HeaderName::from_static(name),
                    key.expose_secret().to_string(),
                ),
                AuthStyle::Bearer => (
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", key.expose_secret()),
                ),
            };
            let mut value = HeaderValue::from_str(&raw)
                .map_err(|_| Error::Config("API key contains invalid characters".into()))?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }

    /// Send a request and decode the JSON body (`Value::Null` for an empty body).
    ///
    /// `path` is appended to the base URL and must already be percent-encoded.
    pub(crate) async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let (value, _) = self.request_with_headers(method, path, query, body).await?;
        Ok(value)
    }

    /// Like [`Self::request`], with the response headers (some providers paginate there).
    async fn request_with_headers(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<(Value, HeaderMap)> {
        let url = format!("{}/{}", self.base, path.trim_start_matches('/'));
        let retry = method == Method::GET;
        let mut attempt = 0;
        loop {
            let mut req = self
                .client
                .request(method.clone(), &url)
                .headers(self.headers()?)
                .query(query);
            if let Some(body) = body {
                req = req.json(body);
            }
            tracing::debug!(provider = %self.provider, %method, path, "request");
            let resp = req.send().await?;
            let status = resp.status();
            if status.is_success() {
                let headers = resp.headers().clone();
                let text = resp.text().await?;
                if text.trim().is_empty() {
                    return Ok((Value::Null, headers));
                }
                let value = serde_json::from_str(&text).map_err(|e| {
                    Error::decode(format!("{} response of {method} {path}", self.provider), e)
                })?;
                return Ok((value, headers));
            }
            let retry_after = parse_retry_after(resp.headers());
            let transient = matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::BAD_GATEWAY
                    | StatusCode::SERVICE_UNAVAILABLE
                    | StatusCode::GATEWAY_TIMEOUT
            );
            if retry && transient && attempt < MAX_RETRIES {
                attempt += 1;
                let wait = retry_after
                    .unwrap_or(Duration::from_millis(250 * u64::from(attempt)))
                    .min(MAX_RETRY_WAIT);
                tokio::time::sleep(wait).await;
                continue;
            }
            let text = resp.text().await.unwrap_or_default();
            return Err(map_status(self.provider, status, &text, retry_after));
        }
    }

    pub(crate) async fn get(&self, path: &str, query: &[(String, String)]) -> Result<Value> {
        self.request(Method::GET, path, query, None).await
    }

    /// `GET` with the value of the response header `header` (`None` when absent or empty).
    #[allow(dead_code)] // used by some provider features only
    pub(crate) async fn get_with_header(
        &self,
        path: &str,
        query: &[(String, String)],
        header: &str,
    ) -> Result<(Value, Option<String>)> {
        let (value, headers) = self
            .request_with_headers(Method::GET, path, query, None)
            .await?;
        let found = headers
            .get(header)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        Ok((value, found))
    }

    pub(crate) async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.request(Method::POST, path, &[], Some(body)).await
    }

    pub(crate) async fn delete(&self, path: &str) -> Result<Value> {
        self.request(Method::DELETE, path, &[], None).await
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

/// Pull a human-readable message out of an error body.
fn error_message(body: &str) -> String {
    let fallback = || {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            "(empty response body)".to_string()
        } else {
            trimmed.chars().take(500).collect()
        }
    };
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return fallback();
    };
    for key in ["message", "error", "detail"] {
        match json.get(key) {
            Some(Value::String(s)) if !s.is_empty() => return s.clone(),
            Some(Value::Object(inner)) => {
                if let Some(Value::String(s)) = inner.get("message") {
                    return s.clone();
                }
            }
            _ => {}
        }
    }
    fallback()
}

pub(crate) fn map_status(
    provider: ProviderKind,
    status: StatusCode,
    body: &str,
    retry_after: Option<Duration>,
) -> Error {
    let message = error_message(body);
    match status.as_u16() {
        401 => Error::Auth(format!("{provider}: {message}")),
        402 | 403 => Error::Plan(format!("{provider}: {message}")),
        404 => Error::NotFound(format!("{provider}: {message}")),
        429 => Error::RateLimited {
            retry_after,
            message: format!("{provider}: {message}"),
        },
        code => Error::Api {
            provider,
            status: code,
            message,
        },
    }
}

/// Percent-encode one path segment.
pub(crate) fn segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_encodes_slashes_and_spaces() {
        assert_eq!(segment("a b/c"), "a%20b%2Fc");
        assert_eq!(segment("abc-1_2.3~"), "abc-1_2.3~");
    }

    #[test]
    fn error_message_prefers_message_fields() {
        assert_eq!(error_message(r#"{"message":"bad"}"#), "bad");
        assert_eq!(error_message(r#"{"error":{"message":"inner"}}"#), "inner");
        assert_eq!(error_message("plain"), "plain");
        assert_eq!(error_message(""), "(empty response body)");
    }

    #[test]
    fn env_key_is_not_used_for_custom_base_url() {
        let opts = ClientOptions::default().with_base_url("http://localhost:3000");
        assert!(resolve_key(&opts, "PATH").is_none());
        let opts = ClientOptions::default()
            .with_base_url("http://localhost:3000")
            .with_api_key("explicit");
        assert_eq!(
            resolve_key(&opts, "PATH").unwrap().expose_secret(),
            "explicit"
        );
    }
}
