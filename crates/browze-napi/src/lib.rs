//! TypeScript / Bun / Node bindings (napi-rs).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use browze::{
    Browsers, ClientOptions, Error, ExposeSecret, ListFilter, LiveViewMode, LocalEngine,
    LocalOptions, Method, Profile, ProfileRef, ProfileUse, ProviderKind, Session, SessionGuard,
    SessionOptions, Viewport,
};
use napi::bindgen_prelude::{Error as NapiError, FromNapiValue, Object, Status};
use napi::sys;
use napi_derive::napi;

/// Errors carry the variant in their message prefix (`[unsupported] ...`) and as `code`.
fn to_napi(err: Error) -> NapiError {
    let status = match err {
        Error::Unsupported { .. } | Error::InvalidOption { .. } | Error::Config(_) => {
            Status::InvalidArg
        }
        _ => Status::GenericFailure,
    };
    NapiError::new(status, format!("[{}] {err}", err.kind()))
}

fn invalid(msg: impl Into<String>) -> NapiError {
    NapiError::new(Status::InvalidArg, msg.into())
}

fn secs(name: &str, value: Option<f64>) -> napi::Result<Option<Duration>> {
    value
        .map(|s| {
            Duration::try_from_secs_f64(s)
                .map_err(|_| invalid(format!("{name} must be a non-negative number of seconds")))
        })
        .transpose()
}

/// An option object: its keys, as in `index.d.ts`.
pub trait Options: FromNapiValue {
    const KEYS: &'static [&'static str];
}

/// Rejects unknown keys. Napi ignores them, so a misspelled option would be dropped silently.
pub struct Checked<T>(T);

impl<T: Options> FromNapiValue for Checked<T> {
    unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> napi::Result<Self> {
        // SAFETY: the caller passes a valid env and value.
        let object = unsafe { Object::from_napi_value(env, value)? };
        for key in Object::keys(&object)? {
            if !T::KEYS.contains(&key.as_str()) {
                return Err(invalid(format!(
                    "unknown option '{key}' (expected one of: {})",
                    T::KEYS.join(", ")
                )));
            }
        }
        // SAFETY: as above.
        unsafe { T::from_napi_value(env, value) }.map(Self)
    }
}

impl Options for JsClientOptions {
    const KEYS: &'static [&'static str] = &[
        "apiKey",
        "baseUrl",
        "projectId",
        "httpTimeout",
        "clientId",
        "chrome",
        "engine",
        "noSandbox",
        "profilesDir",
        "browserArgs",
        "launchTimeout",
    ];
}

impl Options for JsSessionOptions {
    const KEYS: &'static [&'static str] = &[
        "maxDuration",
        "idleTimeout",
        "keepAlive",
        "viewport",
        "headless",
        "region",
        "proxy",
        "stealth",
        "solveCaptchas",
        "profile",
        "profileId",
        "persistProfile",
        "record",
        "extensionIds",
        "labels",
        "startUrl",
        "extra",
    ];
}

impl Options for JsListFilter {
    const KEYS: &'static [&'static str] = &["all", "labels", "limit"];
}

#[napi(object, js_name = "ClientOptions")]
#[derive(Default)]
pub struct JsClientOptions {
    /// API key (default: the provider's environment variable; never sent to a custom baseUrl).
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    /// Browserbase project id (optional).
    pub project_id: Option<String>,
    /// HTTP timeout in seconds (default 30).
    pub http_timeout: Option<f64>,
    /// Value of the label every session gets (default "default").
    pub client_id: Option<String>,
    /// Local provider: browser executable.
    pub chrome: Option<String>,
    /// Local provider: "chromium" (default) or "lightpanda".
    pub engine: Option<String>,
    /// Local provider: pass --no-sandbox.
    pub no_sandbox: Option<bool>,
    /// Local provider: directory of named profiles.
    pub profiles_dir: Option<String>,
    /// Local provider: extra browser arguments.
    pub browser_args: Option<Vec<String>>,
    /// Local provider: seconds to wait for the CDP endpoint (default 20).
    pub launch_timeout: Option<f64>,
}

fn client_options(o: Option<Checked<JsClientOptions>>) -> napi::Result<ClientOptions> {
    let o = o.map(|Checked(o)| o).unwrap_or_default();
    let mut opts = ClientOptions::default();
    opts.api_key = o.api_key.map(Into::into);
    opts.base_url = o.base_url;
    opts.project_id = o.project_id;
    opts.http_timeout = secs("httpTimeout", o.http_timeout)?;
    opts.client_id = o.client_id;
    let mut local = LocalOptions::default();
    local.binary = o.chrome.map(PathBuf::from);
    if let Some(engine) = o.engine {
        local.engine = engine.parse::<LocalEngine>().map_err(to_napi)?;
    }
    local.no_sandbox = o.no_sandbox.unwrap_or(false);
    local.profiles_dir = o.profiles_dir.map(PathBuf::from);
    local.args = o.browser_args.unwrap_or_default();
    local.launch_timeout = secs("launchTimeout", o.launch_timeout)?;
    opts.local = local;
    Ok(opts)
}

/// A whole number. Napi would convert to u32 like JavaScript's `>>> 0`: -1 becomes 4294967295.
fn whole_number(name: &str, value: f64) -> napi::Result<u32> {
    if value.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&value) {
        Ok(value as u32)
    } else {
        Err(invalid(format!(
            "{name} must be a non-negative whole number, got {value}"
        )))
    }
}

#[napi(object, js_name = "Viewport")]
pub struct JsViewport {
    pub width: f64,
    pub height: f64,
}

/// Options of a new session. Unset = provider default; an option the provider cannot honour
/// rejects with an `[unsupported]` error before anything is started.
#[napi(object, js_name = "SessionOptions")]
#[derive(Default)]
pub struct JsSessionOptions {
    /// Hard maximum lifetime in seconds (default 300 where the provider has a maximum).
    pub max_duration: Option<f64>,
    /// End the session after this many seconds without activity.
    pub idle_timeout: Option<f64>,
    pub keep_alive: Option<bool>,
    pub viewport: Option<JsViewport>,
    pub headless: Option<bool>,
    pub region: Option<String>,
    /// `{type: "managed", country?, state?, city?}`, `{type: "custom", server, username?,
    /// password?}` or `{type: "off"}`.
    #[napi(
        ts_type = "{ type: 'managed'; country?: string; state?: string; city?: string } | { type: 'custom'; server: string; username?: string; password?: string } | { type: 'off' }"
    )]
    pub proxy: Option<serde_json::Value>,
    pub stealth: Option<bool>,
    pub solve_captchas: Option<bool>,
    /// Profile name (providers with named profiles).
    pub profile: Option<String>,
    pub profile_id: Option<String>,
    /// Write the state back to the profile (without a profile: save it as a new one where
    /// supported).
    pub persist_profile: Option<bool>,
    pub record: Option<bool>,
    pub extension_ids: Option<Vec<String>>,
    pub labels: Option<HashMap<String, String>>,
    pub start_url: Option<String>,
    /// Provider-specific fields, merged into the request body last (not validated).
    #[napi(ts_type = "Record<string, unknown>")]
    pub extra: Option<serde_json::Value>,
}

fn session_options(o: Option<Checked<JsSessionOptions>>) -> napi::Result<SessionOptions> {
    let a = o.map(|Checked(o)| o).unwrap_or_default();
    let mut o = SessionOptions::default();
    o.max_duration = secs("maxDuration", a.max_duration)?;
    o.idle_timeout = secs("idleTimeout", a.idle_timeout)?;
    o.keep_alive = a.keep_alive;
    if let Some(v) = a.viewport {
        o.viewport = Some(Viewport::new(
            whole_number("viewport.width", v.width)?,
            whole_number("viewport.height", v.height)?,
        ));
    }
    o.headless = a.headless;
    o.region = a.region;
    if let Some(proxy) = a.proxy {
        o.proxy = Some(serde_json::from_value(proxy).map_err(|e| {
            invalid(format!(
                "proxy: {e} (expected {{type: 'managed' | 'custom' | 'off', ...}})"
            ))
        })?);
    }
    o.stealth = a.stealth;
    o.solve_captchas = a.solve_captchas;
    let persist = a.persist_profile.unwrap_or(false);
    o.profile = match (a.profile_id, a.profile) {
        (Some(_), Some(_)) => return Err(invalid("give either profile or profileId")),
        (Some(id), None) => Some(ProfileUse::id(id, persist)),
        (None, Some(name)) => Some(ProfileUse::name(name, persist)),
        (None, None) if persist => Some(ProfileUse::new_from_session()),
        (None, None) => None,
    };
    o.record = a.record;
    o.extension_ids = a.extension_ids.unwrap_or_default();
    o.labels = a.labels.unwrap_or_default().into_iter().collect();
    o.start_url = a.start_url;
    o.extra = a.extra.unwrap_or(serde_json::Value::Null);
    Ok(o)
}

#[napi(object, js_name = "ListFilter")]
#[derive(Default)]
pub struct JsListFilter {
    /// Include stopped sessions.
    pub all: Option<bool>,
    pub labels: Option<HashMap<String, String>>,
    pub limit: Option<f64>,
}

#[napi(object, js_name = "ProfileSelector")]
#[derive(Default)]
pub struct JsProfileSelector {
    pub id: Option<String>,
    pub name: Option<String>,
}

fn profile_ref(sel: JsProfileSelector) -> napi::Result<ProfileRef> {
    match (sel.id, sel.name) {
        (Some(id), None) => Ok(ProfileRef::Id(id)),
        (None, Some(name)) => Ok(ProfileRef::Name(name)),
        _ => Err(invalid("give exactly one of id or name")),
    }
}

#[napi(object, js_name = "Profile")]
pub struct JsProfile {
    pub provider: String,
    pub id: String,
    pub name: Option<String>,
    /// RFC 3339.
    pub created_at: Option<String>,
}

impl From<Profile> for JsProfile {
    fn from(p: Profile) -> Self {
        Self {
            provider: p.provider.to_string(),
            id: p.id,
            name: p.name,
            created_at: p.created_at.map(|t| t.to_rfc3339()),
        }
    }
}

/// Static capability flags of a provider.
#[napi(object, js_name = "Capabilities")]
pub struct JsCapabilities {
    /// "none", "read_only", "interactive" or "interactive_and_read_only".
    pub live_view: String,
    /// "rrweb", "video", "both" or null.
    pub recording: Option<String>,
    pub regions: Vec<String>,
    pub list_sessions: bool,
    pub labels: bool,
    pub label_filter: bool,
    pub max_duration: bool,
    pub idle_timeout: bool,
    pub extend: bool,
    pub keep_alive_flag: bool,
    pub profiles: bool,
    pub profile_by_name: bool,
    pub profile_create: bool,
    pub profile_list: bool,
    pub profile_from_session: bool,
    pub managed_proxy_geo: bool,
    pub custom_proxy: bool,
    pub stealth: bool,
    pub captcha_solving: bool,
    pub headless_choice: bool,
    pub viewport: bool,
    pub extensions: bool,
    pub start_url: bool,
}

fn enum_name<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl From<&browze::Capabilities> for JsCapabilities {
    fn from(c: &browze::Capabilities) -> Self {
        Self {
            live_view: enum_name(&c.live_view),
            recording: c.recording.as_ref().map(enum_name),
            regions: c.regions.iter().map(|r| (*r).to_string()).collect(),
            list_sessions: c.list_sessions,
            labels: c.labels,
            label_filter: c.label_filter,
            max_duration: c.max_duration,
            idle_timeout: c.idle_timeout,
            extend: c.extend,
            keep_alive_flag: c.keep_alive_flag,
            profiles: c.profiles,
            profile_by_name: c.profile_by_name,
            profile_create: c.profile_create,
            profile_list: c.profile_list,
            profile_from_session: c.profile_from_session,
            managed_proxy_geo: c.managed_proxy_geo,
            custom_proxy: c.custom_proxy,
            stealth: c.stealth,
            captcha_solving: c.captcha_solving,
            headless_choice: c.headless_choice,
            viewport: c.viewport,
            extensions: c.extensions,
            start_url: c.start_url,
        }
    }
}

/// Open a provider: "local", "steel", "browserbase" or "kernel".
#[napi(ts_args_type = "provider: string, options?: ClientOptions | undefined | null")]
pub fn open(
    provider: String,
    options: Option<Checked<JsClientOptions>>,
) -> napi::Result<JsBrowsers> {
    let kind: ProviderKind = provider.parse().map_err(to_napi)?;
    let inner = Browsers::open(kind, client_options(options)?).map_err(to_napi)?;
    Ok(JsBrowsers { inner })
}

/// The first provider with an API key in the environment, else the local provider.
#[napi(ts_args_type = "options?: ClientOptions | undefined | null")]
pub fn open_auto(options: Option<Checked<JsClientOptions>>) -> napi::Result<JsBrowsers> {
    if let Some(Checked(o)) = &options
        && (o.api_key.is_some() || o.base_url.is_some())
    {
        return Err(invalid(
            "apiKey / baseUrl need an explicit provider: use open()",
        ));
    }
    let inner = Browsers::open_auto(client_options(options)?).map_err(to_napi)?;
    Ok(JsBrowsers { inner })
}

#[napi]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// A configured provider.
#[napi(js_name = "Browsers")]
pub struct JsBrowsers {
    inner: Browsers,
}

#[napi]
impl JsBrowsers {
    #[napi(getter)]
    pub fn provider(&self) -> String {
        self.inner.kind().to_string()
    }

    #[napi(getter)]
    pub fn client_id(&self) -> String {
        self.inner.client_id().to_string()
    }

    /// Capability flags.
    #[napi(getter)]
    pub fn capabilities(&self) -> JsCapabilities {
        self.inner.capabilities().into()
    }

    /// Check options without starting anything (throws on unsupported or invalid options).
    #[napi(ts_args_type = "options?: SessionOptions | undefined | null")]
    pub fn validate(&self, options: Option<Checked<JsSessionOptions>>) -> napi::Result<()> {
        self.inner
            .validate(&session_options(options)?)
            .map_err(to_napi)
    }

    /// Start an owned session: `await using session = await browsers.launch({...})`.
    #[napi(ts_args_type = "options?: SessionOptions | undefined | null")]
    pub async fn launch(
        &self,
        options: Option<Checked<JsSessionOptions>>,
    ) -> napi::Result<JsSession> {
        let opts = session_options(options)?;
        let guard = self.inner.launch(&opts).await.map_err(to_napi)?;
        Ok(JsSession::new_owned(self.inner.clone(), guard))
    }

    /// Start a session without ownership (not closed when the object goes away).
    #[napi(ts_args_type = "options?: SessionOptions | undefined | null")]
    pub async fn create_session(
        &self,
        options: Option<Checked<JsSessionOptions>>,
    ) -> napi::Result<JsSession> {
        let opts = session_options(options)?;
        let s = self.inner.create_session(&opts).await.map_err(to_napi)?;
        Ok(JsSession::view(self.inner.clone(), s))
    }

    #[napi]
    pub async fn get_session(&self, id: String) -> napi::Result<JsSession> {
        let s = self.inner.get_session(&id).await.map_err(to_napi)?;
        Ok(JsSession::view(self.inner.clone(), s))
    }

    /// List sessions (active ones unless `all`).
    #[napi(ts_args_type = "filter?: ListFilter | undefined | null")]
    pub async fn list_sessions(
        &self,
        filter: Option<Checked<JsListFilter>>,
    ) -> napi::Result<Vec<JsSession>> {
        let f = filter.map(|Checked(f)| f).unwrap_or_default();
        let mut filter = if f.all.unwrap_or(false) {
            ListFilter::all()
        } else {
            ListFilter::active()
        };
        filter.labels = f.labels.unwrap_or_default().into_iter().collect();
        if let Some(limit) = f.limit {
            filter.limit = Some(whole_number("limit", limit)? as usize);
        }
        let list = self.inner.list_sessions(&filter).await.map_err(to_napi)?;
        Ok(list
            .into_iter()
            .map(|s| JsSession::view(self.inner.clone(), s))
            .collect())
    }

    #[napi]
    pub async fn close_session(&self, id: String) -> napi::Result<()> {
        self.inner.close_session(&id).await.map_err(to_napi)
    }

    /// Close every active session of the account / provider. Resolves to the closed ids.
    #[napi]
    pub async fn close_all(&self) -> napi::Result<Vec<String>> {
        self.inner.close_all().await.map_err(to_napi)
    }

    /// Close the active sessions carrying all `labels` (default: this client's label).
    #[napi]
    pub async fn reap(&self, labels: Option<HashMap<String, String>>) -> napi::Result<Vec<String>> {
        let labels: Option<std::collections::BTreeMap<String, String>> =
            labels.map(|l| l.into_iter().collect());
        self.inner.reap(labels.as_ref()).await.map_err(to_napi)
    }

    #[napi]
    pub async fn live_view(&self, id: String, read_only: Option<bool>) -> napi::Result<String> {
        let mode = if read_only.unwrap_or(false) {
            LiveViewMode::ReadOnly
        } else {
            LiveViewMode::Interactive
        };
        let url = self.inner.live_view(&id, mode).await.map_err(to_napi)?;
        Ok(url.expose_secret().to_string())
    }

    #[napi]
    pub async fn create_profile(&self, name: Option<String>) -> napi::Result<JsProfile> {
        self.inner
            .create_profile(name.as_deref())
            .await
            .map(Into::into)
            .map_err(to_napi)
    }

    #[napi]
    pub async fn get_profile(&self, profile: JsProfileSelector) -> napi::Result<JsProfile> {
        let r = profile_ref(profile)?;
        self.inner
            .get_profile(&r)
            .await
            .map(Into::into)
            .map_err(to_napi)
    }

    #[napi]
    pub async fn list_profiles(&self) -> napi::Result<Vec<JsProfile>> {
        let list = self.inner.list_profiles().await.map_err(to_napi)?;
        Ok(list.into_iter().map(Into::into).collect())
    }

    #[napi]
    pub async fn delete_profile(&self, profile: JsProfileSelector) -> napi::Result<()> {
        let r = profile_ref(profile)?;
        self.inner.delete_profile(&r).await.map_err(to_napi)
    }

    /// The profile called `name`, created if missing (providers with named profiles).
    #[napi]
    pub async fn ensure_profile(&self, name: String) -> napi::Result<JsProfile> {
        self.inner
            .ensure_profile(&name)
            .await
            .map(Into::into)
            .map_err(to_napi)
    }

    /// Raw API call relative to the provider's base URL.
    #[napi]
    pub async fn request_json(
        &self,
        method: String,
        path: String,
        body: Option<serde_json::Value>,
    ) -> napi::Result<serde_json::Value> {
        let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes())
            .map_err(|_| invalid(format!("invalid HTTP method '{method}'")))?;
        self.inner
            .request_json(method, &path, body)
            .await
            .map_err(to_napi)
    }
}

/// A browser session. Sessions from `launch()` are owned: `close()`, `await using`, or (as a
/// fallback, with a warning on stderr) garbage collection closes them.
#[napi(js_name = "Session")]
pub struct JsSession {
    browsers: Browsers,
    session: Session,
    guard: Option<Arc<SessionGuard>>,
    /// The runtime the session was created on, for the fallback close on garbage collection.
    runtime: Option<tokio::runtime::Handle>,
}

impl JsSession {
    fn view(browsers: Browsers, session: Session) -> Self {
        Self {
            browsers,
            session,
            guard: None,
            runtime: None,
        }
    }

    fn new_owned(browsers: Browsers, guard: SessionGuard) -> Self {
        Self {
            browsers,
            session: guard.session().clone(),
            guard: Some(Arc::new(guard)),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    async fn close_inner(&self) -> napi::Result<()> {
        match &self.guard {
            Some(g) => g.close().await,
            None => self.browsers.close_session(&self.session.id).await,
        }
        .map_err(to_napi)
    }
}

#[napi]
impl JsSession {
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.session.id.clone()
    }

    #[napi(getter)]
    pub fn provider(&self) -> String {
        self.session.provider.to_string()
    }

    /// "starting", "running", "stopped", "failed", "timed_out" or the provider's raw status.
    #[napi(getter)]
    pub fn status(&self) -> String {
        self.session.status.to_string()
    }

    /// CDP websocket URL for Playwright / Puppeteer (contains an access token).
    #[napi(getter)]
    pub fn cdp_url(&self) -> Option<String> {
        self.session.cdp_url().map(str::to_string)
    }

    /// Live-view URL if returned with the session (contains an access token).
    #[napi(getter)]
    pub fn live_view_url(&self) -> Option<String> {
        self.session.live_view_url().map(str::to_string)
    }

    /// RFC 3339.
    #[napi(getter)]
    pub fn created_at(&self) -> Option<String> {
        self.session.created_at.map(|t| t.to_rfc3339())
    }

    /// RFC 3339.
    #[napi(getter)]
    pub fn expires_at(&self) -> Option<String> {
        self.session.expires_at.map(|t| t.to_rfc3339())
    }

    #[napi(getter)]
    pub fn profile_id(&self) -> Option<String> {
        self.session.profile_id.clone()
    }

    #[napi(getter)]
    pub fn labels(&self) -> HashMap<String, String> {
        self.session.labels.clone().into_iter().collect()
    }

    /// The untouched provider response (contains the URLs with their tokens).
    #[napi(getter)]
    pub fn raw(&self) -> serde_json::Value {
        self.session.raw.clone()
    }

    /// Whether this object owns the session (and closes it).
    #[napi(getter)]
    pub fn owned(&self) -> bool {
        self.guard.as_ref().is_some_and(|g| g.is_owned_open())
    }

    #[napi(getter)]
    pub fn closed(&self) -> bool {
        self.guard.as_ref().is_some_and(|g| g.is_closed())
    }

    /// Plain object; URLs redacted unless `reveal`.
    #[napi]
    pub fn to_object(&self, reveal: Option<bool>) -> serde_json::Value {
        self.session.to_json(reveal.unwrap_or(false))
    }

    /// Redacted plain object, used by `JSON.stringify`.
    #[napi(js_name = "toJSON")]
    pub fn to_json(&self) -> serde_json::Value {
        self.session.to_json(false)
    }

    /// Close (stop) the session. Idempotent.
    #[napi]
    pub async fn close(&self) -> napi::Result<()> {
        self.close_inner().await
    }

    /// `await using session = ...` closes the session at the end of the scope.
    #[napi(well_known_symbol = "asyncDispose")]
    pub async fn async_dispose(&self) -> napi::Result<()> {
        self.close_inner().await
    }

    /// Keep the session running after this object goes away.
    #[napi]
    pub fn detach(&self) {
        if let Some(g) = &self.guard {
            g.detach();
        }
    }

    /// Fetch the current state (a new, non-owning Session).
    #[napi]
    pub async fn refresh(&self) -> napi::Result<JsSession> {
        let s = self
            .browsers
            .get_session(&self.session.id)
            .await
            .map_err(to_napi)?;
        Ok(JsSession::view(self.browsers.clone(), s))
    }

    #[napi]
    pub async fn live_view(&self, read_only: Option<bool>) -> napi::Result<String> {
        let mode = if read_only.unwrap_or(false) {
            LiveViewMode::ReadOnly
        } else {
            LiveViewMode::Interactive
        };
        let url = self
            .browsers
            .live_view(&self.session.id, mode)
            .await
            .map_err(to_napi)?;
        Ok(url.expose_secret().to_string())
    }
}

impl Drop for JsSession {
    fn drop(&mut self) {
        let Some(guard) = self.guard.take() else {
            return;
        };
        if Arc::strong_count(&guard) == 1 && guard.is_owned_open() {
            eprintln!(
                "{}: session {} ({}) was garbage-collected while open; closing it. Use `await using` or `await session.close()`.",
                browze::NAME,
                guard.id,
                guard.provider
            );
            // The guard's Drop closes the session (hosted providers: as a task on the runtime;
            // after runtime shutdown, at process exit, the task is dropped and the session runs
            // until its timeout, while a local browser is killed synchronously anyway).
            if let Some(handle) = &self.runtime {
                let _enter = handle.enter();
                drop(guard);
                return;
            }
        }
        drop(guard);
    }
}
