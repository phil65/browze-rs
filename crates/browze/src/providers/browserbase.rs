//! Browserbase (`api.browserbase.com`).
//!
//! Browserbase publishes no standalone OpenAPI file, only one OpenAPI fragment per endpoint in
//! its API reference (`docs.browserbase.com/reference/api/*.md`). The fragments of the endpoints
//! used here are merged into `tests/fixtures/specs/browserbase.json`.

use std::time::Duration;

use async_trait::async_trait;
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

pub const DEFAULT_BASE_URL: &str = "https://api.browserbase.com";
pub const API_KEY_ENV: &str = "BROWSERBASE_API_KEY";
pub const PROJECT_ID_ENV: &str = "BROWSERBASE_PROJECT_ID";
const MIN_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TIMEOUT: Duration = Duration::from_secs(21_600);
const MAX_METADATA_KEYS: usize = 20;

pub static CAPABILITIES: Capabilities = Capabilities {
    live_view: LiveViewSupport::Interactive,
    recording: Some(RecordingFormat::Video),
    regions: &["us-west-2", "us-east-1", "eu-central-1", "ap-southeast-1"],
    list_sessions: true,
    labels: true,
    label_filter: true,
    max_duration: true,
    idle_timeout: false,
    extend: false,
    keep_alive_flag: true,
    profiles: true,
    profile_by_name: false,
    profile_create: true,
    profile_list: false,
    profile_from_session: false,
    managed_proxy_geo: true,
    custom_proxy: true,
    stealth: true,
    captcha_solving: true,
    headless_choice: false,
    viewport: true,
    extensions: true,
    start_url: false,
};

#[derive(Debug)]
pub struct BrowserbaseProvider {
    http: HttpClient,
    project_id: Option<String>,
}

impl BrowserbaseProvider {
    pub fn new(opts: &ClientOptions) -> Result<Self> {
        let key = resolve_key(opts, API_KEY_ENV).ok_or_else(|| {
            Error::Config(format!(
                "Browserbase needs an API key: set {API_KEY_ENV} or pass api_key"
            ))
        })?;
        let project_id = opts.project_id.clone().or_else(|| {
            std::env::var(PROJECT_ID_ENV)
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
        Ok(Self {
            http: HttpClient::new(
                ProviderKind::Browserbase,
                DEFAULT_BASE_URL,
                opts,
                Some((AuthStyle::Header("x-bb-api-key"), key)),
            )?,
            project_id,
        })
    }

    /// The JSON body of `POST /v1/sessions` (after validation).
    pub fn session_body(opts: &SessionOptions, project_id: Option<&str>) -> Result<Value> {
        let mut body = Map::new();
        if let Some(project) = project_id {
            body.insert("projectId".into(), json!(project));
        }
        let timeout = opts.max_duration.unwrap_or(DEFAULT_MAX_DURATION);
        if !(MIN_TIMEOUT..=MAX_TIMEOUT).contains(&timeout) {
            return Err(Error::invalid(
                "max_duration",
                "Browserbase accepts 60 to 21600 seconds",
            ));
        }
        body.insert(
            "timeout".into(),
            json!(ceil_units(timeout, Duration::from_secs(1))),
        );
        if let Some(keep_alive) = opts.keep_alive {
            body.insert("keepAlive".into(), json!(keep_alive));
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
                            "Browserbase needs a country when state or city is given",
                        ));
                    }
                    None => json!(true),
                    Some(country) => {
                        let country = country.to_ascii_uppercase();
                        if state.is_some() && country != "US" {
                            return Err(Error::invalid(
                                "proxy.state",
                                "Browserbase accepts a state only with country US",
                            ));
                        }
                        let mut geo = Map::new();
                        geo.insert("country".into(), json!(country));
                        if let Some(state) = state {
                            geo.insert("state".into(), json!(state.to_ascii_uppercase()));
                        }
                        if let Some(city) = city {
                            geo.insert("city".into(), json!(city));
                        }
                        json!([{"type": "browserbase", "geolocation": geo}])
                    }
                };
                body.insert("proxies".into(), value);
            }
            Some(Proxy::Custom {
                server,
                username,
                password,
            }) => {
                let mut proxy = Map::new();
                proxy.insert("type".into(), json!("external"));
                proxy.insert("server".into(), json!(server));
                if let Some(user) = username {
                    proxy.insert("username".into(), json!(user));
                }
                if let Some(pass) = password {
                    proxy.insert("password".into(), json!(pass.expose_secret()));
                }
                body.insert("proxies".into(), json!([proxy]));
            }
            Some(Proxy::Off) => {
                body.insert("proxies".into(), json!(false));
            }
            None => {}
        }
        let mut settings = Map::new();
        // Browserbase solves captchas by default; never turn that on implicitly.
        settings.insert(
            "solveCaptchas".into(),
            json!(opts.solve_captchas.unwrap_or(false)),
        );
        if let Some(v) = opts.viewport {
            settings.insert(
                "viewport".into(),
                json!({"width": v.width, "height": v.height}),
            );
        }
        if let Some(record) = opts.record {
            settings.insert("recordSession".into(), json!(record));
        }
        if let Some(stealth) = opts.stealth {
            settings.insert("verified".into(), json!(stealth));
        }
        if let Some(profile) = &opts.profile
            && let Some(ProfileRef::Id(id)) = &profile.profile
        {
            settings.insert(
                "context".into(),
                json!({"id": id, "persist": profile.persist}),
            );
        }
        body.insert("browserSettings".into(), Value::Object(settings));
        match opts.extension_ids.as_slice() {
            [] => {}
            [one] => {
                body.insert("extensionId".into(), json!(one));
            }
            _ => {
                return Err(Error::invalid(
                    "extension_ids",
                    "Browserbase loads at most one extension per session",
                ));
            }
        }
        if !opts.labels.is_empty() {
            if opts.labels.len() > MAX_METADATA_KEYS {
                return Err(Error::invalid(
                    "labels",
                    format!("Browserbase accepts at most {MAX_METADATA_KEYS} keys"),
                ));
            }
            body.insert("userMetadata".into(), json!(opts.labels));
        }
        let mut body = Value::Object(body);
        merge_extra(&mut body, &opts.extra);
        Ok(body)
    }

    /// Normalize a Browserbase session object.
    pub fn map_session(v: Value) -> Result<Session> {
        let id = required_id(&v, "id", "Browserbase session")?;
        let status = match v.get("status").and_then(Value::as_str) {
            Some("PENDING") => SessionStatus::Starting,
            Some("RUNNING") => SessionStatus::Running,
            Some("ERROR") => SessionStatus::Failed,
            Some("TIMED_OUT") => SessionStatus::TimedOut,
            Some("COMPLETED") => SessionStatus::Stopped,
            Some(other) => SessionStatus::Unknown(other.to_string()),
            None => SessionStatus::Unknown(String::new()),
        };
        let mut session = Session::new(ProviderKind::Browserbase, id, status);
        session.cdp_url = secret_field(&v, "connectUrl");
        session.created_at = time_field(&v, "createdAt");
        session.expires_at = time_field(&v, "expiresAt");
        session.profile_id = str_field(&v, "contextId");
        session.labels = labels_from(v.get("userMetadata"));
        session.raw = v;
        Ok(session)
    }

    fn map_profile(v: Value) -> Result<Profile> {
        let mut profile = Profile::new(
            ProviderKind::Browserbase,
            required_id(&v, "id", "Browserbase context")?,
        );
        profile.name = str_field(&v, "name");
        profile.created_at = time_field(&v, "createdAt");
        profile.raw = v;
        Ok(profile)
    }

    fn context_id(profile: &ProfileRef) -> Result<&str> {
        match profile {
            ProfileRef::Id(id) => Ok(id),
            ProfileRef::Name(_) => Err(Error::unsupported(
                ProviderKind::Browserbase,
                "profile by name (Browserbase contexts are addressed by id)",
            )),
        }
    }

    /// The `q` metadata query for one label, if the value can be quoted safely.
    fn metadata_query(key: &str, value: &str) -> Option<String> {
        let safe = |s: &str| !s.contains(['\'', '\\']);
        (safe(key) && safe(value)).then(|| format!("user_metadata['{key}']:'{value}'"))
    }
}

#[async_trait]
impl BrowserProvider for BrowserbaseProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Browserbase
    }

    fn capabilities(&self) -> &Capabilities {
        &CAPABILITIES
    }

    fn validate(&self, opts: &SessionOptions) -> Result<()> {
        validate_common(ProviderKind::Browserbase, &CAPABILITIES, opts)?;
        Self::session_body(opts, self.project_id.as_deref()).map(|_| ())
    }

    async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        self.validate(opts)?;
        let body = Self::session_body(opts, self.project_id.as_deref())?;
        let resp = self.http.post("v1/sessions", &body).await?;
        let session = Self::map_session(resp)?;
        if session.cdp_url.is_none() {
            return Err(Error::decode("Browserbase session", "missing 'connectUrl'"));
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
        let q = filter
            .labels
            .iter()
            .find_map(|(k, v)| Self::metadata_query(k, v));
        // In the order of a session's life: one that starts running between the two queries is
        // then in both answers, not in neither.
        let statuses: &[Option<&str>] = if filter.active_only {
            &[Some("PENDING"), Some("RUNNING")]
        } else {
            &[None]
        };
        let mut out = Vec::new();
        for status in statuses {
            let mut query = Vec::new();
            if let Some(status) = status {
                query.push(("status".to_string(), (*status).to_string()));
            }
            if let Some(q) = &q {
                query.push(("q".to_string(), q.clone()));
            }
            let resp = self.http.get("v1/sessions", &query).await?;
            let mut found = Vec::new();
            for item in resp.as_array().cloned().unwrap_or_default() {
                let session = Self::map_session(item)?;
                if filter.matches(&session) {
                    found.push(session);
                }
            }
            // The later answer is the current one; it also comes first in the list.
            out.retain(|s: &Session| !found.iter().any(|f| f.id == s.id));
            found.append(&mut out);
            out = found;
        }
        if let Some(limit) = filter.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    async fn close_session(&self, id: &str) -> Result<()> {
        self.http
            .post(
                &format!("v1/sessions/{}", segment(id)),
                &json!({"status": "REQUEST_RELEASE"}),
            )
            .await
            .map(|_| ())
    }

    async fn live_view(&self, id: &str, mode: LiveViewMode) -> Result<SecretString> {
        if mode == LiveViewMode::ReadOnly {
            return Err(Error::unsupported(
                ProviderKind::Browserbase,
                "read-only live view",
            ));
        }
        let resp = self
            .http
            .get(&format!("v1/sessions/{}/debug", segment(id)), &[])
            .await?;
        secret_field(&resp, "debuggerFullscreenUrl").ok_or_else(|| {
            Error::decode("Browserbase live URLs", "missing 'debuggerFullscreenUrl'")
        })
    }

    async fn create_profile(&self, name: Option<&str>) -> Result<Profile> {
        let mut body = Map::new();
        if let Some(project) = &self.project_id {
            body.insert("projectId".into(), json!(project));
        }
        if let Some(name) = name {
            body.insert("name".into(), json!(name));
        }
        let resp = self.http.post("v1/contexts", &Value::Object(body)).await?;
        let mut profile = Self::map_profile(resp)?;
        if profile.name.is_none() {
            profile.name = name.map(str::to_string);
        }
        Ok(profile)
    }

    async fn get_profile(&self, profile: &ProfileRef) -> Result<Profile> {
        let id = Self::context_id(profile)?;
        let resp = self
            .http
            .get(&format!("v1/contexts/{}", segment(id)), &[])
            .await?;
        Self::map_profile(resp)
    }

    async fn delete_profile(&self, profile: &ProfileRef) -> Result<()> {
        let id = Self::context_id(profile)?;
        self.http
            .delete(&format!("v1/contexts/{}", segment(id)))
            .await
            .map(|_| ())
    }

    async fn request_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.http.request(method, path, &[], body.as_ref()).await
    }
}
