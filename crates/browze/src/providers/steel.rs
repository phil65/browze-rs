//! Steel (`api.steel.dev`) and self-hosted `steel-browser`.
//!
//! Endpoints and fields follow `openapi.json` of `github.com/steel-dev/sdk` (see the Specs table
//! in AGENTS.md); a copy lives in `tests/fixtures/specs/steel.json`.

use async_trait::async_trait;
use chrono::Duration as ChronoDuration;
use reqwest::Method;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};

use crate::browsers::DEFAULT_MAX_DURATION;
use crate::error::{Error, Result};
use crate::http::{AuthStyle, HttpClient, resolve_key, segment};
use crate::model::{
    Capabilities, ClientOptions, ListFilter, LiveViewMode, LiveViewSupport, Profile, ProfileRef,
    ProviderKind, Proxy, RecordingFormat, Session, SessionOptions, SessionStatus,
};
use crate::provider::{
    BrowserProvider, ceil_units, labels_from, merge_extra, required_id, secret_field, str_field,
    time_field, validate_common,
};

pub const DEFAULT_BASE_URL: &str = "https://api.steel.dev";
pub const API_KEY_ENV: &str = "STEEL_API_KEY";
const PAGE_SIZE: usize = 50;
const MAX_PAGES: usize = 20;

pub static CAPABILITIES: Capabilities = Capabilities {
    live_view: LiveViewSupport::InteractiveAndReadOnly,
    recording: Some(RecordingFormat::Both),
    regions: &[
        "us-east",
        "us-west",
        "us-central",
        "eu-west",
        "eu-central",
        "ap-northeast",
        "ap-southeast",
        "sa-east",
    ],
    list_sessions: true,
    labels: true,
    label_filter: true,
    max_duration: true,
    idle_timeout: true,
    extend: false,
    keep_alive_flag: false,
    profiles: true,
    profile_by_name: false,
    profile_create: false,
    profile_list: true,
    profile_from_session: true,
    managed_proxy_geo: true,
    custom_proxy: true,
    stealth: true,
    captcha_solving: true,
    headless_choice: true,
    viewport: true,
    extensions: true,
    start_url: false,
};

/// Steel provider. Without an API key (self-hosted `base_url`) no auth header is sent.
#[derive(Debug)]
pub struct SteelProvider {
    http: HttpClient,
}

impl SteelProvider {
    pub fn new(opts: &ClientOptions) -> Result<Self> {
        let key = resolve_key(opts, API_KEY_ENV);
        if key.is_none() && opts.base_url.is_none() {
            return Err(Error::Config(format!(
                "Steel needs an API key: set {API_KEY_ENV} or pass api_key (or a self-hosted base_url)"
            )));
        }
        let auth = key.map(|k| (AuthStyle::Header("steel-api-key"), k));
        Ok(Self {
            http: HttpClient::new(ProviderKind::Steel, DEFAULT_BASE_URL, opts, auth)?,
        })
    }

    /// The JSON body of `POST /v1/sessions` (after validation).
    pub fn session_body(opts: &SessionOptions) -> Result<Value> {
        let mut body = Map::new();
        let max = opts.max_duration.unwrap_or(DEFAULT_MAX_DURATION);
        body.insert("timeout".into(), json!(ceil_units(max, MILLI)));
        if let Some(idle) = opts.idle_timeout {
            body.insert("inactivityTimeout".into(), json!(ceil_units(idle, MILLI)));
        }
        if let Some(v) = opts.viewport {
            body.insert(
                "dimensions".into(),
                json!({"width": v.width, "height": v.height}),
            );
        }
        if let Some(headless) = opts.headless {
            body.insert("headless".into(), json!(headless));
        }
        if let Some(region) = &opts.region {
            body.insert("region".into(), json!(region));
        }
        match &opts.proxy {
            Some(Proxy::Managed {
                country,
                state,
                city,
            }) => {
                let value = match country {
                    None if state.is_some() || city.is_some() => {
                        return Err(Error::invalid(
                            "proxy",
                            "Steel needs a country when state or city is given",
                        ));
                    }
                    None => json!(true),
                    Some(country) => {
                        let mut geo = Map::new();
                        geo.insert("country".into(), json!(country.to_ascii_uppercase()));
                        if let Some(state) = state {
                            geo.insert("state".into(), json!(state.to_ascii_uppercase()));
                        }
                        if let Some(city) = city {
                            geo.insert("city".into(), json!(city.to_ascii_uppercase()));
                        }
                        json!({"geolocation": geo})
                    }
                };
                body.insert("useProxy".into(), value);
            }
            Some(Proxy::Custom {
                server,
                username,
                password,
            }) => {
                body.insert(
                    "proxyUrl".into(),
                    json!(proxy_url(server, username.as_deref(), password.as_ref())?),
                );
            }
            Some(Proxy::Off) => {
                body.insert("useProxy".into(), json!(false));
            }
            None => {}
        }
        if let Some(stealth) = opts.stealth {
            body.insert("stealth".into(), json!(stealth));
        }
        if let Some(solve) = opts.solve_captchas {
            body.insert("solveCaptcha".into(), json!(solve));
        }
        if let Some(profile) = &opts.profile {
            if let Some(ProfileRef::Id(id)) = &profile.profile {
                body.insert("profileId".into(), json!(id));
            }
            if profile.persist {
                body.insert("persistProfile".into(), json!(true));
            }
        }
        if let Some(record) = opts.record {
            body.insert("recording".into(), json!(record));
        }
        if !opts.extension_ids.is_empty() {
            body.insert("extensionIds".into(), json!(opts.extension_ids));
        }
        if !opts.labels.is_empty() {
            body.insert("metadata".into(), json!(opts.labels));
        }
        let mut body = Value::Object(body);
        merge_extra(&mut body, &opts.extra);
        Ok(body)
    }

    /// Normalize a Steel session object.
    pub fn map_session(v: Value) -> Result<Session> {
        let id = required_id(&v, "id", "Steel session")?;
        let status = match v.get("status").and_then(Value::as_str) {
            Some("live") => SessionStatus::Running,
            Some("released") => match v.get("releaseReason").and_then(Value::as_str) {
                Some("timeout" | "inactivity_timeout" | "creation_timeout") => {
                    SessionStatus::TimedOut
                }
                _ => SessionStatus::Stopped,
            },
            Some("failed") => SessionStatus::Failed,
            Some(other) => SessionStatus::Unknown(other.to_string()),
            None => SessionStatus::Unknown(String::new()),
        };
        let created_at = time_field(&v, "createdAt");
        let expires_at = match (created_at, v.get("timeout").and_then(Value::as_i64)) {
            (Some(created), Some(ms)) if ms > 0 && status.is_active() => {
                Some(created + ChronoDuration::milliseconds(ms))
            }
            _ => None,
        };
        let mut session = Session::new(ProviderKind::Steel, id, status);
        session.cdp_url = secret_field(&v, "websocketUrl");
        session.live_view_url = secret_field(&v, "debugUrl");
        session.created_at = created_at;
        session.expires_at = expires_at;
        session.profile_id = str_field(&v, "profileId");
        session.labels = labels_from(v.get("metadata"));
        session.raw = v;
        Ok(session)
    }

    fn map_profile(v: Value) -> Result<Profile> {
        let mut profile =
            Profile::new(ProviderKind::Steel, required_id(&v, "id", "Steel profile")?);
        profile.created_at = time_field(&v, "createdAt");
        profile.raw = v;
        Ok(profile)
    }

    fn profile_id(profile: &ProfileRef) -> Result<&str> {
        match profile {
            ProfileRef::Id(id) => Ok(id),
            ProfileRef::Name(_) => Err(Error::unsupported(
                ProviderKind::Steel,
                "profile by name (Steel profiles have ids only)",
            )),
        }
    }
}

const MILLI: std::time::Duration = std::time::Duration::from_millis(1);

/// `scheme://user:pass@host:port` for Steel's single `proxyUrl` field.
fn proxy_url(
    server: &str,
    username: Option<&str>,
    password: Option<&SecretString>,
) -> Result<String> {
    let mut url = url::Url::parse(server)
        .map_err(|e| Error::invalid("proxy.server", format!("'{server}': {e}")))?;
    // The setters encode everything but '%': '%41' in a password would arrive as 'A'.
    let escaped = |value: &str| value.replace('%', "%25");
    if let Some(user) = username {
        url.set_username(&escaped(user))
            .map_err(|()| Error::invalid("proxy.username", "cannot be set on this URL"))?;
    }
    if let Some(pass) = password {
        url.set_password(Some(&escaped(pass.expose_secret())))
            .map_err(|()| Error::invalid("proxy.password", "cannot be set on this URL"))?;
    }
    Ok(url.to_string())
}

#[async_trait]
impl BrowserProvider for SteelProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Steel
    }

    fn capabilities(&self) -> &Capabilities {
        &CAPABILITIES
    }

    fn validate(&self, opts: &SessionOptions) -> Result<()> {
        validate_common(ProviderKind::Steel, &CAPABILITIES, opts)?;
        Self::session_body(opts).map(|_| ())
    }

    async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        self.validate(opts)?;
        let body = Self::session_body(opts)?;
        let resp = self.http.post("v1/sessions", &body).await?;
        let session = Self::map_session(resp)?;
        if session.cdp_url.is_none() {
            return Err(Error::decode("Steel session", "missing 'websocketUrl'"));
        }
        Ok(session)
    }

    async fn get_session(&self, id: &str) -> Result<Session> {
        let resp = self
            .http
            .get(&format!("v1/sessions/{}", segment(id)), &[])
            .await?;
        Self::map_session(resp)
    }

    async fn list_sessions(&self, filter: &ListFilter) -> Result<Vec<Session>> {
        let wanted = filter.limit.unwrap_or(usize::MAX);
        let mut base_query = vec![("limit".to_string(), PAGE_SIZE.to_string())];
        if filter.active_only {
            base_query.push(("status".into(), "live".into()));
        }
        for (k, v) in &filter.labels {
            base_query.push((format!("metadata[{k}]"), v.clone()));
        }
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = base_query.clone();
            if let Some(c) = &cursor {
                query.push(("cursorId".into(), c.clone()));
            }
            let resp = self.http.get("v1/sessions", &query).await?;
            let items = match &resp {
                Value::Array(items) => items.clone(),
                other => other
                    .get("sessions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            };
            for item in items {
                // Self-hosted steel-browser always lists one entry as `idle`: a placeholder while
                // no session runs, or the session whose browser is still starting.
                if item.get("id").and_then(Value::as_str).is_none()
                    || item.get("status").and_then(Value::as_str) == Some("idle")
                {
                    continue;
                }
                let session = Self::map_session(item)?;
                if filter.matches(&session) {
                    out.push(session);
                }
            }
            cursor = resp
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() || out.len() >= wanted {
                break;
            }
        }
        out.truncate(wanted);
        Ok(out)
    }

    async fn close_session(&self, id: &str) -> Result<()> {
        let path = format!("v1/sessions/{}/release", segment(id));
        let answer = self.http.post(&path, &json!({})).await?;
        if answer.get("success") == Some(&json!(false)) {
            return Err(Error::Api {
                provider: ProviderKind::Steel,
                status: 200,
                message: str_field(&answer, "message")
                    .unwrap_or_else(|| "the session was not released".into()),
            });
        }
        Ok(())
    }

    async fn live_view(&self, id: &str, mode: LiveViewMode) -> Result<SecretString> {
        let session = self.get_session(id).await?;
        let url = session
            .live_view_url()
            .ok_or_else(|| Error::decode("Steel session", "missing 'debugUrl'"))?;
        match mode {
            LiveViewMode::Interactive => Ok(SecretString::from(url.to_string())),
            LiveViewMode::ReadOnly => {
                let mut parsed = url::Url::parse(url)
                    .map_err(|e| Error::decode("Steel debugUrl", e.to_string()))?;
                let kept: Vec<(String, String)> = parsed
                    .query_pairs()
                    .filter(|(k, _)| k != "interactive")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                parsed
                    .query_pairs_mut()
                    .clear()
                    .extend_pairs(kept)
                    .append_pair("interactive", "false");
                Ok(SecretString::from(parsed.to_string()))
            }
        }
    }

    async fn get_profile(&self, profile: &ProfileRef) -> Result<Profile> {
        let id = Self::profile_id(profile)?;
        let resp = self
            .http
            .get(&format!("v1/profiles/{}", segment(id)), &[])
            .await?;
        Self::map_profile(resp)
    }

    async fn list_profiles(&self) -> Result<Vec<Profile>> {
        let resp = self.http.get("v1/profiles", &[]).await?;
        resp.get("profiles")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(Self::map_profile)
            .collect()
    }

    async fn delete_profile(&self, profile: &ProfileRef) -> Result<()> {
        let id = Self::profile_id(profile)?;
        self.http
            .delete(&format!("v1/profiles/{}", segment(id)))
            .await
            .map(|_| ())
    }

    async fn request_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.http.request(method, path, &[], body.as_ref()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_url_embeds_credentials() {
        let url = |user, password: &str| {
            let password = SecretString::from(password.to_string());
            proxy_url("http://proxy.example:8080", Some(user), Some(&password)).unwrap()
        };
        assert_eq!(
            url("user", "p@ss"),
            "http://user:p%40ss@proxy.example:8080/"
        );
        assert_eq!(
            url("50%", "ab%41c"),
            "http://50%25:ab%2541c@proxy.example:8080/"
        );
    }
}
