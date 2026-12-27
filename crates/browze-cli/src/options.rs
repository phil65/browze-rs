//! Session options as CLI flags and as MCP tool parameters (one struct for both).

use std::collections::BTreeMap;
use std::time::Duration;

use browze::{Error, ProfileUse, Proxy, SessionOptions, Viewport};
use clap::Args;
use schemars::JsonSchema;
use serde::Deserialize;

/// Options of a new session. Unset = provider default; an option the provider cannot honour is
/// an error (nothing is started).
#[derive(Args, Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SessionArgs {
    /// Hard maximum lifetime in seconds (default 300 where the provider has a maximum).
    #[arg(long, value_name = "SECS")]
    pub max_duration: Option<f64>,
    /// End the session after this many seconds without activity.
    #[arg(long, value_name = "SECS")]
    pub idle_timeout: Option<f64>,
    /// Keep the session when the CDP client disconnects (true/false).
    #[arg(long, value_name = "BOOL")]
    pub keep_alive: Option<bool>,
    /// Viewport / window size, e.g. 1280x720.
    #[arg(long, value_name = "WxH")]
    pub viewport: Option<String>,
    /// Headless browser (true/false).
    #[arg(long, value_name = "BOOL")]
    pub headless: Option<bool>,
    /// Provider region, e.g. us-east.
    #[arg(long)]
    pub region: Option<String>,
    /// Use the provider's managed proxy (optionally with --proxy-country/-state/-city).
    #[arg(long)]
    pub managed_proxy: bool,
    /// Managed proxy country (ISO code; implies --managed-proxy).
    #[arg(long)]
    pub proxy_country: Option<String>,
    #[arg(long)]
    pub proxy_state: Option<String>,
    #[arg(long)]
    pub proxy_city: Option<String>,
    /// Your own proxy, e.g. http://host:port.
    #[arg(long, value_name = "URL", conflicts_with_all = ["managed_proxy", "proxy_country", "no_proxy"])]
    pub proxy_server: Option<String>,
    #[arg(long, requires = "proxy_server")]
    pub proxy_username: Option<String>,
    #[arg(long, requires = "proxy_server", hide_env_values = true)]
    pub proxy_password: Option<String>,
    /// Force direct egress (no proxy).
    #[arg(long, conflicts_with_all = ["managed_proxy", "proxy_country"])]
    pub no_proxy: bool,
    /// Stealth / fingerprinting (true/false). Left to the provider by default.
    #[arg(long, value_name = "BOOL")]
    pub stealth: Option<bool>,
    /// Captcha solving (true/false). Never on by default.
    #[arg(long, value_name = "BOOL")]
    pub solve_captchas: Option<bool>,
    /// Load the profile with this id.
    #[arg(long, conflicts_with = "profile")]
    pub profile_id: Option<String>,
    /// Load the profile with this name (where the provider supports names).
    #[arg(long)]
    pub profile: Option<String>,
    /// Write the session's state back to the profile (or, without a profile, save it as a new
    /// one where supported).
    #[arg(long)]
    pub persist_profile: bool,
    /// Record the session (true/false).
    #[arg(long, value_name = "BOOL")]
    pub record: Option<bool>,
    /// Extension id to load (repeatable).
    #[arg(long = "extension", value_name = "ID")]
    pub extensions: Vec<String>,
    /// Label key=value (repeatable).
    #[arg(long = "label", value_name = "KEY=VALUE")]
    pub labels: Vec<String>,
    /// URL to open at start.
    #[arg(long)]
    pub start_url: Option<String>,
    /// Provider-specific JSON object, merged into the request body last.
    #[arg(long, value_name = "JSON", value_parser = parse_json)]
    pub extra: Option<serde_json::Value>,
}

fn parse_json(s: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(s).map_err(|e| format!("invalid JSON: {e}"))
}

fn seconds(name: &str, secs: Option<f64>) -> Result<Option<Duration>, Error> {
    secs.map(|s| {
        Duration::try_from_secs_f64(s)
            .map_err(|_| Error::invalid(name, "must be a non-negative number of seconds"))
    })
    .transpose()
}

/// `key=value` strings to a map.
pub fn parse_labels(labels: &[String]) -> Result<BTreeMap<String, String>, Error> {
    labels
        .iter()
        .map(|l| match l.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.to_string())),
            _ => Err(Error::invalid(
                "label",
                format!("'{l}' (expected key=value)"),
            )),
        })
        .collect()
}

fn parse_viewport(s: &str) -> Result<Viewport, Error> {
    let bad = || Error::invalid("viewport", format!("'{s}' (expected WIDTHxHEIGHT)"));
    let (w, h) = s
        .to_ascii_lowercase()
        .split_once('x')
        .map(|(w, h)| (w.trim().to_string(), h.trim().to_string()))
        .ok_or_else(bad)?;
    Ok(Viewport::new(
        w.parse().map_err(|_| bad())?,
        h.parse().map_err(|_| bad())?,
    ))
}

impl SessionArgs {
    pub fn to_options(&self) -> Result<SessionOptions, Error> {
        let mut o = SessionOptions::default();
        o.max_duration = seconds("max_duration", self.max_duration)?;
        o.idle_timeout = seconds("idle_timeout", self.idle_timeout)?;
        o.keep_alive = self.keep_alive;
        o.viewport = self.viewport.as_deref().map(parse_viewport).transpose()?;
        o.headless = self.headless;
        o.region = self.region.clone();
        let managed = self.managed_proxy
            || self.proxy_country.is_some()
            || self.proxy_state.is_some()
            || self.proxy_city.is_some();
        let choices = usize::from(managed)
            + usize::from(self.proxy_server.is_some())
            + usize::from(self.no_proxy);
        if choices > 1 {
            return Err(Error::invalid(
                "proxy",
                "choose one of a managed proxy, a proxy server or no proxy",
            ));
        }
        if self.proxy_server.is_none()
            && (self.proxy_username.is_some() || self.proxy_password.is_some())
        {
            return Err(Error::invalid(
                "proxy",
                "proxy_username and proxy_password require proxy_server",
            ));
        }
        o.proxy = if let Some(server) = &self.proxy_server {
            Some(Proxy::Custom {
                server: server.clone(),
                username: self.proxy_username.clone(),
                password: self.proxy_password.clone().map(Into::into),
            })
        } else if managed {
            Some(Proxy::Managed {
                country: self.proxy_country.clone(),
                state: self.proxy_state.clone(),
                city: self.proxy_city.clone(),
            })
        } else if self.no_proxy {
            Some(Proxy::Off)
        } else {
            None
        };
        o.stealth = self.stealth;
        o.solve_captchas = self.solve_captchas;
        o.profile = match (&self.profile_id, &self.profile) {
            (Some(_), Some(_)) => {
                return Err(Error::invalid(
                    "profile",
                    "give either a profile id or a name",
                ));
            }
            (Some(id), None) => Some(ProfileUse::id(id.clone(), self.persist_profile)),
            (None, Some(name)) => Some(ProfileUse::name(name.clone(), self.persist_profile)),
            (None, None) if self.persist_profile => Some(ProfileUse::new_from_session()),
            (None, None) => None,
        };
        o.record = self.record;
        o.extension_ids = self.extensions.clone();
        o.labels = parse_labels(&self.labels)?;
        o.start_url = self.start_url.clone();
        o.extra = self.extra.clone().unwrap_or(serde_json::Value::Null);
        Ok(o)
    }
}
