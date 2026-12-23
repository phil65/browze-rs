//! Kernel (`api.onkernel.com`).
//!
//! Endpoints and fields follow `https://api.onkernel.com/spec.json` (see the Specs table in
//! AGENTS.md); a copy lives in `tests/fixtures/specs/kernel.json`.
//!
//! Kernel has no hard maximum lifetime: `timeout_seconds` is the inactivity timeout after the
//! last CDP / live-view connection (default 60 s).

use std::time::Duration;

use async_trait::async_trait;
use reqwest::Method;
use secrecy::SecretString;
use serde_json::{Map, Value, json};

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

pub const DEFAULT_BASE_URL: &str = "https://api.onkernel.com";
pub const API_KEY_ENV: &str = "KERNEL_API_KEY";
const MIN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TIMEOUT: Duration = Duration::from_secs(259_200);
const MAX_TAGS: usize = 50;
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 20;
const NEXT_PAGE_HEADER: &str = "X-Next-Page-Token";

pub static CAPABILITIES: Capabilities = Capabilities {
    live_view: LiveViewSupport::InteractiveAndReadOnly,
    recording: Some(RecordingFormat::Video),
    regions: &["us-east", "us-west", "eu-west", "ap-southeast"],
    list_sessions: true,
    labels: true,
    label_filter: true,
    max_duration: false,
    idle_timeout: true,
    extend: false,
    keep_alive_flag: false,
    profiles: true,
    profile_by_name: true,
    profile_create: true,
    profile_list: true,
    profile_from_session: false,
    managed_proxy_geo: false,
    custom_proxy: false,
    stealth: true,
    captcha_solving: true,
    headless_choice: true,
    viewport: true,
    extensions: true,
    start_url: true,
};

#[derive(Debug)]
pub struct KernelProvider {
    http: HttpClient,
}

impl KernelProvider {
    pub fn new(opts: &ClientOptions) -> Result<Self> {
        let key = resolve_key(opts, API_KEY_ENV).ok_or_else(|| {
            Error::Config(format!(
                "Kernel needs an API key: set {API_KEY_ENV} or pass api_key"
            ))
        })?;
        Ok(Self {
            http: HttpClient::new(
                ProviderKind::Kernel,
                DEFAULT_BASE_URL,
                opts,
                Some((AuthStyle::Bearer, key)),
            )?,
        })
    }

    /// The JSON body of `POST /browsers` (after validation).
    pub fn session_body(opts: &SessionOptions) -> Result<Value> {
        let mut body = Map::new();
        if let Some(idle) = opts.idle_timeout {
            if !(MIN_TIMEOUT..=MAX_TIMEOUT).contains(&idle) {
                return Err(Error::invalid(
                    "idle_timeout",
                    "Kernel accepts 10 to 259200 seconds",
                ));
            }
            body.insert(
                "timeout_seconds".into(),
                json!(ceil_units(idle, Duration::from_secs(1))),
            );
        }
        if let Some(headless) = opts.headless {
            body.insert("headless".into(), json!(headless));
        }
        if let Some(v) = opts.viewport {
            body.insert(
                "viewport".into(),
                json!({"width": v.width, "height": v.height}),
            );
        }
        if let Some(region) = &opts.region {
            body.insert("region".into(), json!(region));
        }
        let stealth = opts.stealth == Some(true);
        if stealth && opts.solve_captchas == Some(false) {
            return Err(Error::invalid(
                "stealth",
                "Kernel's stealth mode includes challenge handling; it cannot be combined with solve_captchas=false",
            ));
        }
        if stealth || opts.solve_captchas.is_some() {
            body.insert(
                "challenge_handling".into(),
                json!({"enabled": stealth || opts.solve_captchas == Some(true)}),
            );
        }
        match (&opts.proxy, stealth) {
            (Some(Proxy::Off), _) => {
                body.insert("proxy".into(), json!({"mode": "direct"}));
            }
            (None, true) => {
                body.insert("proxy".into(), json!({"mode": "auto"}));
            }
            _ => {}
        }
        if let Some(profile) = &opts.profile {
            let reference = match &profile.profile {
                Some(ProfileRef::Id(id)) => json!({"id": id, "save_changes": profile.persist}),
                Some(ProfileRef::Name(name)) => {
                    json!({"name": name, "save_changes": profile.persist})
                }
                None => {
                    return Err(Error::unsupported(
                        ProviderKind::Kernel,
                        "profile.persist without a profile",
                    ));
                }
            };
            body.insert("profile".into(), reference);
        }
        if let Some(record) = opts.record {
            body.insert("start_replay".into(), json!(record));
        }
        if !opts.extension_ids.is_empty() {
            let refs: Vec<Value> = opts
                .extension_ids
                .iter()
                .map(|id| json!({"id": id}))
                .collect();
            body.insert("extensions".into(), Value::Array(refs));
        }
        if !opts.labels.is_empty() {
            if opts.labels.len() > MAX_TAGS {
                return Err(Error::invalid(
                    "labels",
                    format!("Kernel accepts at most {MAX_TAGS} tags"),
                ));
            }
            body.insert("tags".into(), json!(opts.labels));
        }
        if let Some(url) = &opts.start_url {
            body.insert("start_url".into(), json!(url));
        }
        let mut body = Value::Object(body);
        merge_extra(&mut body, &opts.extra);
        Ok(body)
    }

    /// Normalize a Kernel browser object.
    pub fn map_session(v: Value) -> Result<Session> {
        let id = required_id(&v, "session_id", "Kernel browser")?;
        let deleted = v.get("deleted_at").is_some_and(|d| !d.is_null());
        let status = if deleted {
            SessionStatus::Stopped
        } else {
            SessionStatus::Running
        };
        let mut session = Session::new(ProviderKind::Kernel, id, status);
        session.cdp_url = secret_field(&v, "cdp_ws_url");
        session.live_view_url = secret_field(&v, "browser_live_view_url");
        session.created_at = time_field(&v, "created_at");
        session.profile_id = v.get("profile").and_then(|p| str_field(p, "id"));
        session.labels = labels_from(v.get("tags"));
        session.raw = v;
        Ok(session)
    }

    fn map_profile(v: Value) -> Result<Profile> {
        let mut profile = Profile::new(
            ProviderKind::Kernel,
            required_id(&v, "id", "Kernel profile")?,
        );
        profile.name = str_field(&v, "name");
        profile.created_at = time_field(&v, "created_at");
        profile.raw = v;
        Ok(profile)
    }
}

#[async_trait]
impl BrowserProvider for KernelProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Kernel
    }

    fn capabilities(&self) -> &Capabilities {
        &CAPABILITIES
    }

    fn validate(&self, opts: &SessionOptions) -> Result<()> {
        validate_common(ProviderKind::Kernel, &CAPABILITIES, opts)?;
        Self::session_body(opts).map(|_| ())
    }

    async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        self.validate(opts)?;
        let body = Self::session_body(opts)?;
        let resp = self.http.post("browsers", &body).await?;
        let session = Self::map_session(resp)?;
        if session.cdp_url.is_none() {
            return Err(Error::decode("Kernel browser", "missing 'cdp_ws_url'"));
        }
        Ok(session)
    }

    async fn get_session(&self, id: &str) -> Result<Session> {
        let resp = self
            .http
            .get(&format!("browsers/{}", segment(id)), &[])
            .await?;
        Self::map_session(resp)
    }

    async fn list_sessions(&self, filter: &ListFilter) -> Result<Vec<Session>> {
        let wanted = filter.limit.unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![
                (
                    "status".to_string(),
                    if filter.active_only { "active" } else { "all" }.to_string(),
                ),
                ("limit".into(), PAGE_SIZE.to_string()),
            ];
            for (k, v) in &filter.labels {
                query.push((format!("tags[{k}]"), v.clone()));
            }
            if let Some(token) = token.take() {
                query.push(("page_token".into(), token));
            }
            let (resp, next) = self
                .http
                .get_with_header("browsers", &query, NEXT_PAGE_HEADER)
                .await?;
            for item in resp.as_array().cloned().unwrap_or_default() {
                let session = Self::map_session(item)?;
                if filter.matches(&session) {
                    out.push(session);
                }
            }
            if next.is_none() || out.len() >= wanted {
                break;
            }
            token = next;
        }
        out.truncate(wanted);
        Ok(out)
    }

    async fn close_session(&self, id: &str) -> Result<()> {
        self.http
            .delete(&format!("browsers/{}", segment(id)))
            .await
            .map(|_| ())
    }

    async fn live_view(&self, id: &str, mode: LiveViewMode) -> Result<SecretString> {
        let scope = match mode {
            LiveViewMode::Interactive => "control",
            LiveViewMode::ReadOnly => "read",
        };
        let resp = self
            .http
            .post(
                &format!("browsers/{}/live_view", segment(id)),
                &json!({"scope": scope}),
            )
            .await?;
        secret_field(&resp, "url").ok_or_else(|| Error::decode("Kernel live view", "missing 'url'"))
    }

    async fn create_profile(&self, name: Option<&str>) -> Result<Profile> {
        let body = match name {
            Some(name) => json!({"name": name}),
            None => json!({}),
        };
        Self::map_profile(self.http.post("profiles", &body).await?)
    }

    async fn get_profile(&self, profile: &ProfileRef) -> Result<Profile> {
        let resp = self
            .http
            .get(&format!("profiles/{}", segment(profile.as_str())), &[])
            .await?;
        Self::map_profile(resp)
    }

    async fn list_profiles(&self) -> Result<Vec<Profile>> {
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let query = [
                ("limit".to_string(), PAGE_SIZE.to_string()),
                ("offset".to_string(), (page * PAGE_SIZE).to_string()),
            ];
            let items = self
                .http
                .get("profiles", &query)
                .await?
                .as_array()
                .cloned()
                .unwrap_or_default();
            let count = items.len();
            for item in items {
                out.push(Self::map_profile(item)?);
            }
            if count < PAGE_SIZE {
                break;
            }
        }
        Ok(out)
    }

    async fn delete_profile(&self, profile: &ProfileRef) -> Result<()> {
        self.http
            .delete(&format!("profiles/{}", segment(profile.as_str())))
            .await
            .map(|_| ())
    }

    async fn request_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        self.http.request(method, path, &[], body.as_ref()).await
    }
}
