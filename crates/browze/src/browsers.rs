//! The public handle ([`Browsers`]) and the owning session guard ([`SessionGuard`]).

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::Method;
use secrecy::SecretString;
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::Instrument;

use crate::error::{Error, Result};
use crate::model::{
    Capabilities, ClientOptions, ListFilter, LiveViewMode, Profile, ProfileRef, ProviderKind,
    Session, SessionOptions, SessionStatus,
};
use crate::provider::BrowserProvider;

/// The project name (the core crate's name); also the CLI's command name.
pub const NAME: &str = env!("CARGO_PKG_NAME");

/// Key of the label every session created through [`Browsers`] carries (the project name).
pub const LABEL_KEY: &str = NAME;

/// Default value of the [`LABEL_KEY`] label when [`ClientOptions::client_id`] is not set.
pub const DEFAULT_CLIENT_ID: &str = "default";

/// Lifetime sent when [`SessionOptions::max_duration`] is not set and the provider has a hard
/// maximum. Leaked sessions cost money, so the default is short.
pub const DEFAULT_MAX_DURATION: Duration = Duration::from_secs(5 * 60);

/// Environment variables checked by [`Browsers::open_auto`], in order.
pub const AUTO_ENV_VARS: [(&str, ProviderKind); 3] = [
    ("STEEL_API_KEY", ProviderKind::Steel),
    ("BROWSERBASE_API_KEY", ProviderKind::Browserbase),
    ("KERNEL_API_KEY", ProviderKind::Kernel),
];

/// A configured provider. Cheap to clone (an `Arc` inside), `Send + Sync`.
#[derive(Clone)]
pub struct Browsers {
    inner: Arc<dyn BrowserProvider>,
    client_id: String,
}

impl fmt::Debug for Browsers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Browsers")
            .field("provider", &self.inner.kind())
            .field("client_id", &self.client_id)
            .finish()
    }
}

/// Open a provider (shorthand for [`Browsers::open`]).
pub fn open(kind: ProviderKind, opts: ClientOptions) -> Result<Browsers> {
    Browsers::open(kind, opts)
}

/// Open the first configured provider (shorthand for [`Browsers::open_auto`]).
pub fn open_auto(opts: ClientOptions) -> Result<Browsers> {
    Browsers::open_auto(opts)
}

impl Browsers {
    /// Open a provider. Fails with [`Error::Config`] if its feature is not compiled in or it
    /// lacks credentials.
    pub fn open(kind: ProviderKind, opts: ClientOptions) -> Result<Self> {
        let client_id = opts
            .client_id
            .clone()
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string());
        let inner = crate::providers::build(kind, &opts)?;
        Ok(Self { inner, client_id })
    }

    /// The first provider whose API key is in the environment ([`AUTO_ENV_VARS`]), else the
    /// local provider if a browser binary is found. An explicit `opts.api_key` needs an explicit
    /// provider and is rejected here.
    pub fn open_auto(opts: ClientOptions) -> Result<Self> {
        if opts.api_key.is_some() {
            return Err(Error::Config(
                "an explicit api_key needs an explicit provider (use open())".into(),
            ));
        }
        for (var, kind) in AUTO_ENV_VARS {
            let set = std::env::var(var).is_ok_and(|v| !v.trim().is_empty());
            if set && kind.is_enabled() {
                return Self::open(kind, opts);
            }
        }
        #[cfg(feature = "local")]
        if crate::providers::local::find_binary(&opts.local).is_ok() {
            return Self::open(ProviderKind::Local, opts);
        }
        Err(Error::Config(format!(
            "no provider configured: set one of {} or install Chrome/Chromium",
            AUTO_ENV_VARS.map(|(v, _)| v).join(", ")
        )))
    }

    /// Wrap a custom provider implementation.
    pub fn from_provider(provider: Arc<dyn BrowserProvider>, client_id: Option<String>) -> Self {
        Self {
            inner: provider,
            client_id: client_id.unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string()),
        }
    }

    pub fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }

    pub fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// The labels [`Browsers::reap`] uses when called without labels.
    pub fn default_labels(&self) -> BTreeMap<String, String> {
        BTreeMap::from([(LABEL_KEY.to_string(), self.client_id.clone())])
    }

    pub fn provider(&self) -> &Arc<dyn BrowserProvider> {
        &self.inner
    }

    /// Check options without starting anything.
    pub fn validate(&self, opts: &SessionOptions) -> Result<()> {
        self.inner.validate(&self.with_default_label(opts))
    }

    fn with_default_label(&self, opts: &SessionOptions) -> SessionOptions {
        let mut opts = opts.clone();
        if self.inner.capabilities().labels {
            opts.labels
                .entry(LABEL_KEY.to_string())
                .or_insert_with(|| self.client_id.clone());
        }
        opts
    }

    /// Start a session and return a guard that closes it when dropped (best effort, with a
    /// warning) and on [`SessionGuard::close`].
    ///
    /// If the future is dropped while the provider starts the browser, the session is closed as
    /// soon as the provider has answered (this needs the Tokio runtime to keep running).
    pub async fn launch(&self, opts: &SessionOptions) -> Result<SessionGuard> {
        let browsers = self.clone();
        let opts = opts.clone();
        let start = async move {
            let session = browsers.create_session(&opts).await?;
            Ok(SessionGuard::new(browsers.inner, session))
        };
        // Dropping a launch of the local provider stops its browser at once.
        if self.kind() == ProviderKind::Local {
            return start.await;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return start.await;
        };
        // A task of its own: it goes on when the caller is cancelled, and the guard that nobody
        // takes then closes the session.
        match runtime.spawn(start.in_current_span()).await {
            Ok(result) => result,
            Err(err) => match err.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(err) => Err(Error::Launch(err.to_string())),
            },
        }
    }

    /// Start a session without a guard: you must close it yourself.
    pub async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        let opts = self.with_default_label(opts);
        self.inner.validate(&opts)?;
        self.inner.create_session(&opts).await
    }

    pub async fn get_session(&self, id: &str) -> Result<Session> {
        self.inner.get_session(id).await
    }

    /// List sessions; the label and status filters are applied client-side as well.
    pub async fn list_sessions(&self, filter: &ListFilter) -> Result<Vec<Session>> {
        let mut sessions = self.inner.list_sessions(filter).await?;
        sessions.retain(|s| filter.matches(s));
        if let Some(limit) = filter.limit {
            sessions.truncate(limit);
        }
        Ok(sessions)
    }

    pub async fn close_session(&self, id: &str) -> Result<()> {
        self.inner.close_session(id).await
    }

    pub async fn live_view(&self, id: &str, mode: LiveViewMode) -> Result<SecretString> {
        self.inner.live_view(id, mode).await
    }

    pub async fn extend_session(&self, id: &str, by: Duration) -> Result<()> {
        self.inner.extend_session(id, by).await
    }

    /// Close every active session of this account / provider, whoever started it. Returns the
    /// ids of the closed sessions.
    pub async fn close_all(&self) -> Result<Vec<String>> {
        self.close_matching(&ListFilter::active()).await
    }

    /// Close every active session carrying all of `labels` (default: this client's label).
    pub async fn reap(&self, labels: Option<&BTreeMap<String, String>>) -> Result<Vec<String>> {
        let mut filter = ListFilter::active();
        filter.labels = match labels {
            Some(l) if !l.is_empty() => l.clone(),
            _ => self.default_labels(),
        };
        self.close_matching(&filter).await
    }

    async fn close_matching(&self, filter: &ListFilter) -> Result<Vec<String>> {
        let sessions = self.list_sessions(filter).await?;
        let mut closed = Vec::with_capacity(sessions.len());
        let mut first_error = None;
        for session in sessions {
            match self.inner.close_session(&session.id).await {
                Ok(()) => closed.push(session.id),
                Err(err) => {
                    tracing::warn!(id = %session.id, error = %err, "failed to close session");
                    first_error.get_or_insert(err);
                }
            }
        }
        match first_error {
            Some(err) if closed.is_empty() => Err(err),
            _ => Ok(closed),
        }
    }

    pub async fn create_profile(&self, name: Option<&str>) -> Result<Profile> {
        self.inner.create_profile(name).await
    }

    pub async fn get_profile(&self, profile: &ProfileRef) -> Result<Profile> {
        self.inner.get_profile(profile).await
    }

    pub async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.inner.list_profiles().await
    }

    pub async fn delete_profile(&self, profile: &ProfileRef) -> Result<()> {
        self.inner.delete_profile(profile).await
    }

    /// The profile called `name`, created if missing (needs profiles by name).
    pub async fn ensure_profile(&self, name: &str) -> Result<Profile> {
        let caps = self.inner.capabilities();
        if !(caps.profile_by_name && caps.profile_create) {
            return Err(Error::unsupported(
                self.kind(),
                "ensure_profile (profiles by name)",
            ));
        }
        match self
            .inner
            .get_profile(&ProfileRef::Name(name.to_string()))
            .await
        {
            Ok(profile) => Ok(profile),
            Err(Error::NotFound(_)) => self.inner.create_profile(Some(name)).await,
            Err(err) => Err(err),
        }
    }

    pub async fn request_json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        self.inner.request_json(method, path, body).await
    }
}

/// An owned session: closes it on [`close`](Self::close), and on drop as a fallback.
///
/// `Drop` cannot await, so a dropped open guard logs a warning and closes the session in the
/// background (local browsers are killed synchronously; hosted sessions need a running Tokio
/// runtime, otherwise they stay up until their timeout). Call [`detach`](Self::detach) to keep the
/// session running on purpose.
pub struct SessionGuard {
    provider: Arc<dyn BrowserProvider>,
    session: Session,
    closed: AtomicBool,
    /// Held while a close is running: a second caller waits, and only tries itself if that failed.
    closing: Mutex<()>,
    detached: AtomicBool,
}

impl fmt::Debug for SessionGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionGuard")
            .field("session", &self.session)
            .field("closed", &self.is_closed())
            .field("detached", &self.detached.load(Ordering::SeqCst))
            .finish()
    }
}

impl Deref for SessionGuard {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl SessionGuard {
    pub fn new(provider: Arc<dyn BrowserProvider>, session: Session) -> Self {
        Self {
            provider,
            session,
            closed: AtomicBool::new(false),
            closing: Mutex::new(()),
            detached: AtomicBool::new(false),
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Open and not detached: dropping it now would warn.
    pub fn is_owned_open(&self) -> bool {
        !self.is_closed() && !self.detached.load(Ordering::SeqCst)
    }

    /// Close the session. Idempotent; a session that already ended (timed out, released
    /// elsewhere, gone) counts as closed. If the future is dropped before it finishes, the
    /// session still counts as open: close it again, or let the drop of the guard do it.
    ///
    /// Calls at the same time run one after the other: once one has closed the session, the others
    /// return without a request; if it fails, the next one tries again.
    pub async fn close(&self) -> Result<()> {
        let _closing = self.closing.lock().await;
        if self.is_closed() {
            return Ok(());
        }
        self.close_at_provider().await?;
        self.closed.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn close_at_provider(&self) -> Result<()> {
        let Err(err) = self.provider.close_session(&self.session.id).await else {
            return Ok(());
        };
        if matches!(err, Error::NotFound(_)) {
            return Ok(());
        }
        // Providers answer a close of an ended session differently (4xx, or a 2xx); check.
        // A status that this crate doesn't know may be one of a running session.
        match self.provider.get_session(&self.session.id).await {
            Ok(current)
                if matches!(
                    current.status,
                    SessionStatus::Stopped | SessionStatus::TimedOut | SessionStatus::Failed
                ) =>
            {
                Ok(())
            }
            Err(Error::NotFound(_)) => Ok(()),
            _ => Err(err),
        }
    }

    /// Fetch the current state from the provider.
    pub async fn refresh(&self) -> Result<Session> {
        self.provider.get_session(&self.session.id).await
    }

    pub async fn live_view(&self, mode: LiveViewMode) -> Result<SecretString> {
        self.provider.live_view(&self.session.id, mode).await
    }

    /// Keep the session running after the guard is dropped (no warning, no close).
    pub fn detach(&self) {
        self.detached.store(true, Ordering::SeqCst);
    }

    /// Detach and return the session data.
    pub fn into_session(self) -> Session {
        self.detach();
        self.session.clone()
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.is_owned_open() {
            return;
        }
        let id = self.session.id.clone();
        let kind = self.provider.kind();
        tracing::warn!(
            provider = %kind,
            id = %id,
            "session dropped while open; closing it (call close() or detach())"
        );
        self.closed.store(true, Ordering::SeqCst);
        if self.provider.close_now(&id) {
            return;
        }
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let provider = self.provider.clone();
                handle.spawn(async move {
                    if let Err(err) = provider.close_session(&id).await {
                        tracing::warn!(provider = %kind, id = %id, error = %err, "background close failed");
                    }
                });
            }
            Err(_) => tracing::warn!(
                provider = %kind,
                id = %id,
                "no Tokio runtime to close the dropped session; it runs until its timeout"
            ),
        }
    }
}
