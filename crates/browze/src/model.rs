//! Normalized, provider-independent models.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};

use crate::error::Error;

/// Built-in browser providers and implementations supplied by library users.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub enum ProviderKind {
    /// A Chromium-family browser (or Lightpanda) started on this machine.
    Local,
    /// Steel cloud (`api.steel.dev`) or self-hosted `steel-browser`.
    Steel,
    /// Browserbase.
    Browserbase,
    /// Kernel (`api.onkernel.com`).
    Kernel,
    /// A provider supplied through [`Browsers::from_provider`](crate::Browsers::from_provider).
    External,
}

impl ProviderKind {
    /// Every built-in provider kind, in the documented order.
    pub const ALL: [ProviderKind; 4] = [Self::Local, Self::Steel, Self::Browserbase, Self::Kernel];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Steel => "steel",
            Self::Browserbase => "browserbase",
            Self::Kernel => "kernel",
            Self::External => "external",
        }
    }

    /// Whether support for this provider was compiled in (its Cargo feature is enabled).
    pub fn is_enabled(self) -> bool {
        match self {
            Self::Local => cfg!(feature = "local"),
            Self::Steel => cfg!(feature = "steel"),
            Self::Browserbase => cfg!(feature = "browserbase"),
            Self::Kernel => cfg!(feature = "kernel"),
            Self::External => false,
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProviderKind {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            "steel" => Ok(Self::Steel),
            "browserbase" | "bb" => Ok(Self::Browserbase),
            "kernel" => Ok(Self::Kernel),
            "external" => Ok(Self::External),
            other => Err(Error::Config(format!(
                "unknown provider '{other}' (expected one of: local, steel, browserbase, kernel)"
            ))),
        }
    }
}

/// Whether and how a human can watch (and take over) a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LiveViewSupport {
    #[default]
    None,
    ReadOnly,
    Interactive,
    InteractiveAndReadOnly,
}

/// What a provider records when recording is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RecordingFormat {
    Rrweb,
    Video,
    Both,
}

/// Static description of what a provider can do. Plan limits are not modelled: the provider's
/// 402 / 403 maps to [`Error::Plan`]. The default declares no optional capabilities.
#[derive(Debug, Clone, Default, Serialize)]
#[non_exhaustive]
pub struct Capabilities {
    pub live_view: LiveViewSupport,
    pub recording: Option<RecordingFormat>,
    /// Accepted values for [`SessionOptions::region`]; empty = no region choice.
    pub regions: &'static [&'static str],
    pub list_sessions: bool,
    /// Sessions carry labels ([`SessionOptions::labels`]).
    pub labels: bool,
    /// The provider filters lists by label server-side (otherwise the filter runs client-side).
    pub label_filter: bool,
    /// A hard maximum lifetime ([`SessionOptions::max_duration`]).
    pub max_duration: bool,
    /// An inactivity timeout ([`SessionOptions::idle_timeout`]).
    pub idle_timeout: bool,
    /// A running session can be extended.
    pub extend: bool,
    /// The session needs an explicit flag to survive a CDP disconnect
    /// ([`SessionOptions::keep_alive`]); otherwise sessions always survive it.
    pub keep_alive_flag: bool,
    pub profiles: bool,
    pub profile_by_name: bool,
    /// An empty profile can be created by API (`create_profile`).
    pub profile_create: bool,
    pub profile_list: bool,
    /// A session started without a profile can save its state as a new one (persist only).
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

/// Browser window / viewport size in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

impl Viewport {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Proxy choice for a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Proxy {
    /// The provider's own proxy network, optionally pinned to a location.
    Managed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        country: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        city: Option<String>,
    },
    /// Your own proxy (`http://host:port`, `socks5://host:port`).
    Custom {
        server: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        /// Never serialized.
        #[serde(default, skip_serializing)]
        password: Option<SecretString>,
    },
    /// Force direct egress.
    Off,
}

/// A stored browser state (cookies, local storage, ...), referenced by id or by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ProfileRef {
    Id(String),
    Name(String),
}

impl ProfileRef {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Id(s) | Self::Name(s) => s,
        }
    }
}

impl fmt::Display for ProfileRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "id {id}"),
            Self::Name(name) => write!(f, "name {name}"),
        }
    }
}

/// Which profile a session loads and whether it writes changes back.
///
/// `profile: None` with `persist: true` asks the provider to save the session's state as a new
/// profile (only where [`Capabilities::profile_from_session`] is set).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProfileUse {
    #[serde(default)]
    pub profile: Option<ProfileRef>,
    #[serde(default)]
    pub persist: bool,
}

impl ProfileUse {
    pub fn id(id: impl Into<String>, persist: bool) -> Self {
        Self {
            profile: Some(ProfileRef::Id(id.into())),
            persist,
        }
    }

    pub fn name(name: impl Into<String>, persist: bool) -> Self {
        Self {
            profile: Some(ProfileRef::Name(name.into())),
            persist,
        }
    }

    /// Start without a profile and save the session's state as a new profile.
    pub fn new_from_session() -> Self {
        Self {
            profile: None,
            persist: true,
        }
    }
}

/// Options for a new session. `None` / empty = the provider's default (except the library-wide
/// default lifetime, see [`DEFAULT_MAX_DURATION`](crate::DEFAULT_MAX_DURATION)). Setting an
/// option the provider cannot honour fails with [`Error::Unsupported`] before any request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct SessionOptions {
    /// Hard maximum lifetime.
    #[serde(rename = "max_duration_secs", with = "opt_secs")]
    pub max_duration: Option<Duration>,
    /// End the session after this long without activity.
    #[serde(rename = "idle_timeout_secs", with = "opt_secs")]
    pub idle_timeout: Option<Duration>,
    /// Keep the session running when the CDP client disconnects.
    pub keep_alive: Option<bool>,
    pub viewport: Option<Viewport>,
    pub headless: Option<bool>,
    pub region: Option<String>,
    pub proxy: Option<Proxy>,
    pub stealth: Option<bool>,
    pub solve_captchas: Option<bool>,
    pub profile: Option<ProfileUse>,
    pub record: Option<bool>,
    pub extension_ids: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub start_url: Option<String>,
    /// Provider-specific fields, deep-merged into the provider's JSON request body last. Must be
    /// a JSON object (or null). Not validated: this is the escape hatch for knobs only one
    /// provider has.
    pub extra: serde_json::Value,
}

macro_rules! setter {
    ($name:ident, $field:ident, $ty:ty) => {
        #[must_use]
        pub fn $name(mut self, value: $ty) -> Self {
            self.$field = Some(value);
            self
        }
    };
}

impl SessionOptions {
    pub fn new() -> Self {
        Self::default()
    }

    setter!(with_max_duration, max_duration, Duration);
    setter!(with_idle_timeout, idle_timeout, Duration);
    setter!(with_keep_alive, keep_alive, bool);
    setter!(with_viewport, viewport, Viewport);
    setter!(with_headless, headless, bool);
    setter!(with_proxy, proxy, Proxy);
    setter!(with_stealth, stealth, bool);
    setter!(with_solve_captchas, solve_captchas, bool);
    setter!(with_profile, profile, ProfileUse);
    setter!(with_record, record, bool);

    #[must_use]
    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    #[must_use]
    pub fn with_start_url(mut self, url: impl Into<String>) -> Self {
        self.start_url = Some(url.into());
        self
    }

    #[must_use]
    pub fn with_label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_extension(mut self, id: impl Into<String>) -> Self {
        self.extension_ids.push(id.into());
        self
    }

    #[must_use]
    pub fn with_extra(mut self, extra: serde_json::Value) -> Self {
        self.extra = extra;
        self
    }
}

/// Normalized session state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionStatus {
    Starting,
    Running,
    Stopped,
    Failed,
    TimedOut,
    /// A status this crate does not know (raw provider value).
    Unknown(String),
}

impl SessionStatus {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Unknown(raw) => raw,
        }
    }

    /// Starting or running: the session may still cost money.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

impl fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for SessionStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Keys of provider responses that hold URLs or keys with tokens in them. They are blanked out
/// of [`Session::raw`] in redacted output.
pub(crate) const SECRET_KEYS: &[&str] = &[
    "connectUrl",
    "seleniumRemoteUrl",
    "signingKey",
    "websocketUrl",
    "debugUrl",
    "debuggerUrl",
    "sessionViewerUrl",
    "debuggerFullscreenUrl",
    "wsUrl",
    "cdp_ws_url",
    "webdriver_ws_url",
    "browser_live_view_url",
    "base_url",
    "replay_view_url",
    "webSocketDebuggerUrl",
    "devtoolsFrontendUrl",
];

pub(crate) const REDACTED: &str = "[redacted]";

/// A browser session.
///
/// `cdp_url` and `live_view_url` carry access tokens: `Debug` and the default `Serialize` output
/// redact them (and the matching fields of `raw`). Use [`Session::cdp_url`] or
/// [`Session::to_json`]`(true)` when you need them.
#[derive(Clone)]
#[non_exhaustive]
pub struct Session {
    pub provider: ProviderKind,
    pub id: String,
    /// CDP websocket URL. `None` when the provider does not return it in this response (for
    /// example Browserbase's session list).
    pub cdp_url: Option<SecretString>,
    pub live_view_url: Option<SecretString>,
    pub status: SessionStatus,
    pub created_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub profile_id: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// The untouched provider response.
    pub raw: serde_json::Value,
}

impl Session {
    /// A session with the given id and status and nothing else (for custom providers).
    pub fn new(provider: ProviderKind, id: impl Into<String>, status: SessionStatus) -> Self {
        Self {
            provider,
            id: id.into(),
            cdp_url: None,
            live_view_url: None,
            status,
            created_at: None,
            expires_at: None,
            profile_id: None,
            labels: BTreeMap::new(),
            raw: serde_json::Value::Null,
        }
    }

    /// The CDP websocket URL (exposes the token).
    pub fn cdp_url(&self) -> Option<&str> {
        self.cdp_url.as_ref().map(ExposeSecret::expose_secret)
    }

    /// The live-view URL (exposes the token).
    pub fn live_view_url(&self) -> Option<&str> {
        self.live_view_url.as_ref().map(ExposeSecret::expose_secret)
    }

    /// JSON view of the session. With `reveal = false` the URLs and the secret fields of `raw`
    /// are replaced by `"[redacted]"`.
    pub fn to_json(&self, reveal: bool) -> serde_json::Value {
        let url = |u: &Option<SecretString>| match u {
            Some(s) if reveal => serde_json::Value::String(s.expose_secret().to_string()),
            Some(_) => serde_json::Value::String(REDACTED.to_string()),
            None => serde_json::Value::Null,
        };
        let raw = if reveal {
            self.raw.clone()
        } else {
            let mut raw = self.raw.clone();
            let secrets: Vec<&str> = [self.cdp_url(), self.live_view_url()]
                .into_iter()
                .flatten()
                .collect();
            scrub(&mut raw, &secrets);
            raw
        };
        serde_json::json!({
            "provider": self.provider,
            "id": self.id,
            "cdp_url": url(&self.cdp_url),
            "live_view_url": url(&self.live_view_url),
            "status": self.status,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
            "profile_id": self.profile_id,
            "labels": self.labels,
            "raw": raw,
        })
    }
}

/// Blank out secret-bearing keys and any string equal to one of `secrets`.
pub(crate) fn scrub(value: &mut serde_json::Value, secrets: &[&str]) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if SECRET_KEYS.contains(&key.as_str()) && v.is_string() {
                    *v = serde_json::Value::String(REDACTED.to_string());
                } else {
                    scrub(v, secrets);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| scrub(v, secrets)),
        serde_json::Value::String(s)
            if secrets
                .iter()
                .any(|secret| !secret.is_empty() && s.contains(secret)) =>
        {
            *s = REDACTED.to_string();
        }
        _ => {}
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redact = |u: &Option<SecretString>| u.as_ref().map(|_| REDACTED);
        f.debug_struct("Session")
            .field("provider", &self.provider)
            .field("id", &self.id)
            .field("cdp_url", &redact(&self.cdp_url))
            .field("live_view_url", &redact(&self.live_view_url))
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("profile_id", &self.profile_id)
            .field("labels", &self.labels)
            .finish_non_exhaustive()
    }
}

/// Serializes the redacted view (`to_json(false)`).
impl Serialize for Session {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json(false).serialize(serializer)
    }
}

/// A stored profile (Browserbase calls it a context; locally it is a user-data-dir).
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct Profile {
    pub provider: ProviderKind,
    pub id: String,
    pub name: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub raw: serde_json::Value,
}

impl Profile {
    pub fn new(provider: ProviderKind, id: impl Into<String>) -> Self {
        Self {
            provider,
            id: id.into(),
            name: None,
            created_at: None,
            raw: serde_json::Value::Null,
        }
    }
}

/// Filter for `list_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ListFilter {
    /// Only starting / running sessions (default `true`).
    pub active_only: bool,
    /// Only sessions carrying all of these labels.
    pub labels: BTreeMap<String, String>,
    pub limit: Option<usize>,
}

impl Default for ListFilter {
    fn default() -> Self {
        Self {
            active_only: true,
            labels: BTreeMap::new(),
            limit: None,
        }
    }
}

impl ListFilter {
    pub fn active() -> Self {
        Self::default()
    }

    pub fn all() -> Self {
        Self {
            active_only: false,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Client-side check, applied after every provider's own filtering.
    pub fn matches(&self, session: &Session) -> bool {
        (!self.active_only || session.status.is_active())
            && self
                .labels
                .iter()
                .all(|(k, v)| session.labels.get(k) == Some(v))
    }
}

/// Interactive (human takeover) or view-only live view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum LiveViewMode {
    #[default]
    Interactive,
    ReadOnly,
}

impl FromStr for LiveViewMode {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "interactive" | "control" => Ok(Self::Interactive),
            "read_only" | "readonly" | "read" | "view_only" => Ok(Self::ReadOnly),
            other => Err(Error::invalid(
                "live_view mode",
                format!("'{other}' (expected 'interactive' or 'read_only')"),
            )),
        }
    }
}

/// Browser engine of the local provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalEngine {
    /// Chrome, Chromium, Edge, Brave (anything with `--remote-debugging-port`).
    #[default]
    Chromium,
    /// `lightpanda serve` (headless only, no profiles).
    Lightpanda,
}

impl FromStr for LocalEngine {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chromium" | "chrome" => Ok(Self::Chromium),
            "lightpanda" => Ok(Self::Lightpanda),
            other => Err(Error::Config(format!(
                "unknown local engine '{other}' (expected 'chromium' or 'lightpanda')"
            ))),
        }
    }
}

/// Options of the local provider.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct LocalOptions {
    pub engine: LocalEngine,
    /// Browser executable. Default: `$CHROME_PATH`, then well-known names and install paths
    /// (`lightpanda` on `PATH` for the Lightpanda engine).
    pub binary: Option<PathBuf>,
    /// Where named profiles live. Default: the platform data dir + `/<crate name>/profiles`.
    pub profiles_dir: Option<PathBuf>,
    /// Pass `--no-sandbox` (needed as root in containers).
    pub no_sandbox: bool,
    /// Extra command-line arguments for the browser.
    pub args: Vec<String>,
    /// How long to wait for the CDP endpoint (default 20 s).
    pub launch_timeout: Option<Duration>,
}

/// Client configuration shared by all providers.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct ClientOptions {
    /// API key. Default: the provider's environment variable, but only for the provider's
    /// default host (never sent to a custom `base_url`).
    pub api_key: Option<SecretString>,
    /// Custom API base URL (self-hosted Steel, tests).
    pub base_url: Option<String>,
    /// Browserbase project id (default: `$BROWSERBASE_PROJECT_ID`; optional, the API infers it
    /// from the key).
    pub project_id: Option<String>,
    /// HTTP request timeout (default 30 s).
    pub http_timeout: Option<Duration>,
    /// Value of the label every session gets (`<crate name>=<client_id>`, default `"default"`).
    /// `reap()` without labels closes the sessions carrying it.
    pub client_id: Option<String>,
    pub local: LocalOptions,
}

impl ClientOptions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(SecretString::from(key.into()));
        self
    }

    #[must_use]
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    #[must_use]
    pub fn with_project_id(mut self, id: impl Into<String>) -> Self {
        self.project_id = Some(id.into());
        self
    }

    #[must_use]
    pub fn with_http_timeout(mut self, timeout: Duration) -> Self {
        self.http_timeout = Some(timeout);
        self
    }

    #[must_use]
    pub fn with_client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }

    #[must_use]
    pub fn with_local(mut self, local: LocalOptions) -> Self {
        self.local = local;
        self
    }
}

mod opt_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(d) => s.serialize_f64(d.as_secs_f64()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        let secs: Option<f64> = Option::deserialize(d)?;
        secs.map(|s| {
            Duration::try_from_secs_f64(s)
                .map_err(|_| serde::de::Error::custom("expected a non-negative number of seconds"))
        })
        .transpose()
    }
}
