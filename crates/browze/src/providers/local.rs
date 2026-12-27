//! The local provider: starts a Chromium-family browser with `--remote-debugging-port=0` (or
//! `lightpanda serve`) on this machine.
//!
//! The browser never outlives its owner:
//! - closing or dropping the [`SessionGuard`](crate::SessionGuard) stops it (SIGTERM to the
//!   browser process, then SIGKILL to its process group);
//! - dropping the provider (the last [`Browsers`](crate::Browsers) clone) stops all its browsers;
//! - on Unix a tiny `sh` watchdog per browser waits on a pipe from this process and kills the
//!   browser's process group when the pipe closes, i.e. when this process exits for any reason
//!   (including SIGKILL and Python / Node interpreter exit).
//!
//! On Windows the watchdog is missing (see PLAN.md): the browser is stopped on close, drop and
//! normal exit only.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use secrecy::SecretString;
use tempfile::TempDir;

use crate::error::{Error, Result};
use crate::model::{
    Capabilities, ClientOptions, ListFilter, LiveViewSupport, LocalEngine, LocalOptions, Profile,
    ProfileRef, ProviderKind, Proxy, Session, SessionOptions, SessionStatus,
};
use crate::provider::{BrowserProvider, validate_common};

/// Environment variable naming the browser executable.
pub const CHROME_PATH_ENV: &str = "CHROME_PATH";
const DEFAULT_LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
const GRACEFUL_STOP: Duration = Duration::from_secs(3);
const DROP_STOP: Duration = Duration::from_millis(1000);
/// How long a launch waits for a profile whose browser is being stopped.
const PROFILE_WAIT: Duration = Duration::from_secs(5);
/// The same if that isn't known: a cancelled launch may only just be about to stop its browser.
const PROFILE_WAIT_BUSY: Duration = Duration::from_millis(500);
/// Chromium writes its debugging port and path to this file in the user-data-dir.
const DEVTOOLS_PORT_FILE: &str = "DevToolsActivePort";
/// A link to `<host>-<pid>` of the browser process, in the user-data-dir (Linux and macOS).
#[cfg(unix)]
const LOCK_FILE: &str = "SingletonLock";

pub static CHROMIUM_CAPABILITIES: Capabilities = Capabilities {
    live_view: LiveViewSupport::None,
    recording: None,
    regions: &[],
    list_sessions: true,
    labels: true,
    label_filter: false,
    max_duration: true,
    idle_timeout: false,
    extend: false,
    keep_alive_flag: false,
    profiles: true,
    profile_by_name: true,
    profile_create: true,
    profile_list: true,
    profile_from_session: false,
    managed_proxy_geo: false,
    custom_proxy: true,
    stealth: false,
    captcha_solving: false,
    headless_choice: true,
    viewport: true,
    extensions: false,
    start_url: true,
};

pub static LIGHTPANDA_CAPABILITIES: Capabilities = Capabilities {
    profiles: false,
    profile_by_name: false,
    profile_create: false,
    profile_list: false,
    custom_proxy: false,
    headless_choice: false,
    viewport: false,
    start_url: false,
    ..CHROMIUM_CAPABILITIES
};

const CHROMIUM_NAMES: &[&str] = &[
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "chrome",
    "microsoft-edge-stable",
    "microsoft-edge",
    "brave-browser",
];

/// Find the browser executable: `opts.binary`, then `$CHROME_PATH`, then well-known names on
/// `PATH` and install locations (`lightpanda` on `PATH` for the Lightpanda engine).
pub fn find_binary(opts: &LocalOptions) -> Result<PathBuf> {
    if let Some(binary) = &opts.binary {
        if binary.components().count() == 1
            && let Some(found) = which(&binary.to_string_lossy())
        {
            return Ok(found);
        }
        if binary.is_file() {
            return Ok(binary.clone());
        }
        return Err(Error::Launch(format!(
            "browser binary not found: {}",
            binary.display()
        )));
    }
    match opts.engine {
        LocalEngine::Lightpanda => {
            which("lightpanda").ok_or_else(|| Error::Launch("lightpanda not found on PATH".into()))
        }
        LocalEngine::Chromium => {
            if let Some(path) = std::env::var_os(CHROME_PATH_ENV).map(PathBuf::from)
                && path.is_file()
            {
                return Ok(path);
            }
            CHROMIUM_NAMES
                .iter()
                .find_map(|name| which(name))
                .or_else(|| install_locations().into_iter().find(|p| p.is_file()))
                .ok_or_else(|| {
                    Error::Launch(format!(
                        "no Chrome/Chromium found: install one, or set {CHROME_PATH_ENV} or the binary option"
                    ))
                })
        }
    }
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        None
    })
}

fn install_locations() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        for app in [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Chromium.app/Contents/MacOS/Chromium",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Brave Browser.app/Contents/MacOS/Brave Browser",
        ] {
            out.push(Path::new("/Applications").join(app));
        }
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
                out.push(base.join(r"Google\Chrome\Application\chrome.exe"));
                out.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
                out.push(base.join(r"Chromium\Application\chrome.exe"));
            }
        }
    }
    out
}

/// Default directory of named profiles: `<data dir>/<crate name>/profiles`.
pub fn default_profiles_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let data = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local/share")))
    };
    data.unwrap_or_else(std::env::temp_dir)
        .join(env!("CARGO_PKG_NAME"))
        .join("profiles")
}

fn check_local_proxy(
    server: &str,
    username: &Option<String>,
    password: &Option<SecretString>,
) -> Result<()> {
    let url = url::Url::parse(server).map_err(|_| {
        Error::invalid(
            "proxy.server",
            format!("'{server}' is not a URL (expected scheme://host:port)"),
        )
    })?;
    if username.is_some()
        || password.is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::invalid(
            "proxy",
            "Chromium's --proxy-server takes no credentials",
        ));
    }
    Ok(())
}

fn check_profile_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(
            "profile name",
            format!("'{name}' (use letters, digits, '-', '_' and '.')"),
        ))
    }
}

/// One running browser process.
struct LocalBrowser {
    child: Child,
    /// Write end of the watchdog's pipe (Unix): closing it makes the watchdog kill the browser.
    watchdog: Option<(Child, ChildStdin)>,
    session: Session,
    user_data_dir: Option<PathBuf>,
    /// Keeps other sessions off the profile (persistent sessions only) until the browser stopped.
    profile: Option<ProfileReservation>,
    /// Run directory (stderr log, ephemeral user-data-dir); removed after the process is gone.
    _run_dir: TempDir,
}

impl LocalBrowser {
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// The browser process: our child, or a child of it if that is a wrapper script.
    #[cfg(unix)]
    fn browser_pid(&self) -> libc::pid_t {
        let group = self.child.id() as libc::pid_t;
        let locked_by = || {
            let lock = fs::read_link(self.user_data_dir.as_ref()?.join(LOCK_FILE)).ok()?;
            let pid = lock.to_str()?.rsplit_once('-')?.1.parse().ok()?;
            // SAFETY: getpgid(2) only reads. Another group: the lock of an earlier browser.
            (pid > 0 && unsafe { libc::getpgid(pid) } == group).then_some(pid)
        };
        locked_by().unwrap_or(group)
    }

    fn signal(&mut self, sig: Signal) {
        #[cfg(unix)]
        {
            let pid = self.child.id() as libc::pid_t;
            let (target, raw) = match sig {
                // Only the browser process: it ends its helpers itself, after the network
                // service has written the cookies.
                Signal::Term => (self.browser_pid(), libc::SIGTERM),
                Signal::Kill => (-pid, libc::SIGKILL),
            };
            // SAFETY: plain kill(2) on the browser or its own process group (created with
            // process_group(0), so pgid == pid of the browser).
            unsafe {
                libc::kill(target, raw);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = sig;
            let _ = self.child.kill();
        }
    }

    fn announce_stop(&self) {
        if let Some(profile) = &self.profile {
            profile.announce_stop();
        }
    }

    fn stop_watchdog(&mut self) {
        if let Some((mut child, stdin)) = self.watchdog.take() {
            let _ = child.kill();
            let _ = child.wait();
            drop(stdin);
        }
    }

    /// Synchronous stop: SIGTERM, wait up to `grace`, then SIGKILL. Used from `Drop`.
    fn stop_blocking(&mut self, grace: Duration) {
        self.announce_stop();
        if self.is_running() {
            self.signal(Signal::Term);
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline && self.is_running() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.signal(Signal::Kill);
        let _ = self.child.wait();
        self.stop_watchdog();
    }

    /// Asynchronous stop: SIGTERM (lets Chromium write its profile), then SIGKILL.
    async fn stop(mut self) {
        self.announce_stop();
        if self.is_running() {
            self.signal(Signal::Term);
            let deadline = Instant::now() + GRACEFUL_STOP;
            while Instant::now() < deadline && self.is_running() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        // Kill whatever is left of the process group, even if the main process exited.
        self.signal(Signal::Kill);
        let _ = self.child.wait();
        self.stop_watchdog();
    }
}

impl Drop for LocalBrowser {
    fn drop(&mut self) {
        if self.watchdog.is_some() || self.is_running() {
            self.stop_blocking(DROP_STOP);
        }
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

type Registry = Arc<Mutex<HashMap<String, LocalBrowser>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The profile directories in use, and whether their browser is being stopped.
type ProfilesInUse = Arc<Mutex<HashMap<PathBuf, bool>>>;

/// A profile directory that a launching or running browser (or a deletion) uses; released on
/// drop.
struct ProfileReservation {
    dir: PathBuf,
    in_use: ProfilesInUse,
}

impl ProfileReservation {
    /// Fails if another session uses the profile. If that one is being stopped, e.g. because its
    /// launch was cancelled, this waits for the end of its browser.
    async fn new(profiles: &ProfilesInUse, dir: &Path, name: &str) -> Result<Self> {
        let start = Instant::now();
        loop {
            let limit = match lock(profiles).entry(dir.to_path_buf()) {
                Entry::Vacant(entry) => {
                    entry.insert(false);
                    break;
                }
                Entry::Occupied(stopping) if *stopping.get() => PROFILE_WAIT,
                Entry::Occupied(_) => PROFILE_WAIT_BUSY,
            };
            if start.elapsed() >= limit {
                return Err(Error::invalid(
                    "profile",
                    format!("'{name}' is in use by another session"),
                ));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            in_use: profiles.clone(),
        })
    }

    fn announce_stop(&self) {
        lock(&self.in_use).insert(self.dir.clone(), true);
    }
}

impl Drop for ProfileReservation {
    fn drop(&mut self) {
        lock(&self.in_use).remove(&self.dir);
    }
}

/// Local browser provider. Dropping it stops every browser it started.
pub struct LocalProvider {
    opts: LocalOptions,
    profiles_dir: PathBuf,
    caps: &'static Capabilities,
    browsers: Registry,
    profiles_in_use: ProfilesInUse,
    counter: AtomicU64,
}

impl std::fmt::Debug for LocalProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalProvider")
            .field("engine", &self.opts.engine)
            .field("profiles_dir", &self.profiles_dir)
            .field("running", &lock(&self.browsers).len())
            .finish()
    }
}

impl LocalProvider {
    pub fn new(opts: &ClientOptions) -> Result<Self> {
        let local = opts.local.clone();
        let caps = match local.engine {
            LocalEngine::Chromium => &CHROMIUM_CAPABILITIES,
            LocalEngine::Lightpanda => &LIGHTPANDA_CAPABILITIES,
        };
        Ok(Self {
            profiles_dir: local
                .profiles_dir
                .clone()
                .unwrap_or_else(default_profiles_dir),
            opts: local,
            caps,
            browsers: Arc::new(Mutex::new(HashMap::new())),
            profiles_in_use: ProfilesInUse::default(),
            counter: AtomicU64::new(0),
        })
    }

    pub fn profiles_dir(&self) -> &Path {
        &self.profiles_dir
    }

    fn profile_path(&self, profile: &ProfileRef) -> Result<PathBuf> {
        let name = profile.as_str();
        check_profile_name(name)?;
        Ok(self.profiles_dir.join(name))
    }

    /// Command-line arguments for Chromium (without the binary).
    pub fn chromium_args(
        &self,
        opts: &SessionOptions,
        user_data_dir: &Path,
    ) -> Result<Vec<String>> {
        let mut args = vec![
            "--remote-debugging-port=0".to_string(),
            format!("--user-data-dir={}", user_data_dir.display()),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "--disable-background-networking".into(),
            "--password-store=basic".into(),
            "--use-mock-keychain".into(),
        ];
        if opts.headless.unwrap_or(true) {
            args.push("--headless=new".into());
        }
        if let Some(v) = opts.viewport {
            args.push(format!("--window-size={},{}", v.width, v.height));
        }
        if let Some(Proxy::Custom {
            server,
            username,
            password,
        }) = &opts.proxy
        {
            check_local_proxy(server, username, password)?;
            args.push(format!("--proxy-server={server}"));
        }
        if self.opts.no_sandbox {
            args.push("--no-sandbox".into());
        }
        args.extend(self.opts.args.iter().cloned());
        args.push(
            opts.start_url
                .clone()
                .unwrap_or_else(|| "about:blank".into()),
        );
        Ok(args)
    }

    fn next_id(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        format!(
            "local-{}-{}-{n}",
            std::process::id(),
            Utc::now().timestamp_millis()
        )
    }

    fn launch_timeout(&self) -> Duration {
        self.opts.launch_timeout.unwrap_or(DEFAULT_LAUNCH_TIMEOUT)
    }

    async fn launch(&self, opts: &SessionOptions) -> Result<LocalBrowser> {
        let binary = find_binary(&self.opts)?;
        let run_dir = tempfile::Builder::new()
            .prefix(concat!(env!("CARGO_PKG_NAME"), "-"))
            .tempdir()?;
        let stderr_path = run_dir.path().join("stderr.log");
        let stderr = fs::File::create(&stderr_path)?;

        let (args, user_data_dir, reservation, port) = match self.opts.engine {
            LocalEngine::Chromium => {
                let (user_data_dir, reservation) = self.user_data_dir(opts, run_dir.path()).await?;
                let args = self.chromium_args(opts, &user_data_dir)?;
                (args, Some(user_data_dir), reservation, None)
            }
            LocalEngine::Lightpanda => {
                let port = free_port()?;
                let mut args = vec![
                    "serve".to_string(),
                    "--host".into(),
                    "127.0.0.1".into(),
                    "--port".into(),
                    port.to_string(),
                ];
                args.extend(self.opts.args.iter().cloned());
                (args, None, None, Some(port))
            }
        };

        let mut cmd = Command::new(&binary);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Own process group: a terminal Ctrl-C does not hit it directly, and close() can
            // signal the browser together with its helper processes.
            cmd.process_group(0);
        }
        // Chromium leaves this file behind when it exits, and a profile that another process uses
        // has that browser's: only what the new browser writes counts.
        let previous_url = user_data_dir.as_deref().and_then(read_devtools_port);
        let child = cmd
            .spawn()
            .map_err(|e| Error::Launch(format!("cannot start {}: {e}", binary.display())))?;
        let watchdog = spawn_watchdog(child.id(), run_dir.path());
        let mut session =
            Session::new(ProviderKind::Local, self.next_id(), SessionStatus::Starting);
        session.created_at = Some(Utc::now());
        session.labels = opts.labels.clone();
        if let Some(profile) = opts.profile.as_ref().and_then(|p| p.profile.as_ref()) {
            session.profile_id = Some(profile.as_str().to_string());
        }
        let mut browser = LocalBrowser {
            child,
            watchdog,
            session,
            user_data_dir,
            profile: reservation,
            _run_dir: run_dir,
        };

        let deadline = Instant::now() + self.launch_timeout();
        let cdp_url = loop {
            if !browser.is_running() {
                let tail = read_tail(&stderr_path);
                return Err(Error::Launch(format!(
                    "{} exited during startup: {tail}",
                    binary.display()
                )));
            }
            let found = match (&browser.user_data_dir, port) {
                (Some(dir), _) => {
                    read_devtools_port(dir).filter(|url| previous_url.as_ref() != Some(url))
                }
                (None, Some(port)) => probe_lightpanda(port).await,
                (None, None) => None,
            };
            if let Some(url) = found {
                break url;
            }
            if Instant::now() >= deadline {
                let tail = read_tail(&stderr_path);
                return Err(Error::Launch(format!(
                    "no CDP endpoint after {:?}: {tail}",
                    self.launch_timeout()
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        browser.session.cdp_url = Some(SecretString::from(cdp_url));
        browser.session.status = SessionStatus::Running;
        browser.session.raw = serde_json::json!({
            "binary": binary.display().to_string(),
            "pid": browser.child.id(),
            "engine": self.opts.engine,
        });
        Ok(browser)
    }

    /// The user-data-dir for a session and, for a persistent one, the reservation of its profile.
    async fn user_data_dir(
        &self,
        opts: &SessionOptions,
        run_dir: &Path,
    ) -> Result<(PathBuf, Option<ProfileReservation>)> {
        let Some(profile) = opts.profile.as_ref().and_then(|p| p.profile.as_ref()) else {
            let dir = run_dir.join("user-data");
            fs::create_dir_all(&dir)?;
            return Ok((dir, None));
        };
        let persist = opts.profile.as_ref().is_some_and(|p| p.persist);
        let source = self.profile_path(profile)?;
        if persist {
            self.free_profiles_of_ended_browsers();
            let reservation =
                ProfileReservation::new(&self.profiles_in_use, &source, profile.as_str()).await?;
            fs::create_dir_all(&source)?;
            Ok((source, Some(reservation)))
        } else {
            // Without persist the session works on a copy, so its changes are thrown away.
            if !source.is_dir() {
                return Err(Error::NotFound(format!(
                    "local profile '{}'",
                    profile.as_str()
                )));
            }
            let dir = run_dir.join("user-data");
            copy_dir(&source, &dir)?;
            Ok((dir, None))
        }
    }

    /// A browser that crashed or was closed by the user stays registered until its session is
    /// closed, but must not keep its profile.
    fn free_profiles_of_ended_browsers(&self) {
        for browser in lock(&self.browsers).values_mut() {
            if !browser.is_running() {
                browser.profile = None;
            }
        }
    }

    fn schedule_max_duration(&self, id: &str, max: Duration) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let registry = Arc::downgrade(&self.browsers);
        let id = id.to_string();
        handle.spawn(async move {
            tokio::time::sleep(max).await;
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let browser = lock(&registry).remove(&id);
            if let Some(browser) = browser {
                tracing::info!(%id, "local session reached max_duration; stopping it");
                browser.stop().await;
            }
        });
    }

    fn snapshot(browser: &mut LocalBrowser) -> Session {
        let mut session = browser.session.clone();
        if !browser.is_running() {
            session.status = SessionStatus::Stopped;
        }
        session
    }
}

impl Drop for LocalProvider {
    fn drop(&mut self) {
        let browsers: Vec<LocalBrowser> = lock(&self.browsers).drain().map(|(_, b)| b).collect();
        for mut browser in browsers {
            browser.stop_blocking(DROP_STOP);
        }
    }
}

#[async_trait]
impl BrowserProvider for LocalProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Local
    }

    fn capabilities(&self) -> &Capabilities {
        self.caps
    }

    fn validate(&self, opts: &SessionOptions) -> Result<()> {
        let mut checked = opts.clone();
        if self.opts.engine == LocalEngine::Lightpanda && opts.headless == Some(true) {
            checked.headless = None;
        }
        validate_common(ProviderKind::Local, self.caps, &checked)?;
        if !opts.extra.is_null() && opts.extra.as_object().is_some_and(|m| !m.is_empty()) {
            return Err(Error::unsupported(
                ProviderKind::Local,
                "extra (use LocalOptions.args for browser flags)",
            ));
        }
        if let Some(Proxy::Custom {
            server,
            username,
            password,
        }) = &opts.proxy
        {
            check_local_proxy(server, username, password)?;
        }
        if let Some(profile) = opts.profile.as_ref().and_then(|p| p.profile.as_ref()) {
            check_profile_name(profile.as_str())?;
        }
        Ok(())
    }

    async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        self.validate(opts)?;
        let browser = self.launch(opts).await?;
        let session = browser.session.clone();
        lock(&self.browsers).insert(session.id.clone(), browser);
        if let Some(max) = opts.max_duration {
            self.schedule_max_duration(&session.id, max);
        }
        Ok(session)
    }

    async fn get_session(&self, id: &str) -> Result<Session> {
        let mut browsers = lock(&self.browsers);
        let browser = browsers
            .get_mut(id)
            .ok_or_else(|| Error::NotFound(format!("local session '{id}'")))?;
        Ok(Self::snapshot(browser))
    }

    async fn list_sessions(&self, filter: &ListFilter) -> Result<Vec<Session>> {
        let mut browsers = lock(&self.browsers);
        let mut out: Vec<Session> = browsers
            .values_mut()
            .map(Self::snapshot)
            .filter(|s| filter.matches(s))
            .collect();
        out.sort_by_key(|s| s.created_at);
        Ok(out)
    }

    async fn close_session(&self, id: &str) -> Result<()> {
        let browser = lock(&self.browsers).remove(id);
        match browser {
            Some(browser) => {
                browser.stop().await;
                Ok(())
            }
            None => Err(Error::NotFound(format!("local session '{id}'"))),
        }
    }

    fn close_now(&self, id: &str) -> bool {
        let browser = lock(&self.browsers).remove(id);
        match browser {
            Some(mut browser) => {
                browser.stop_blocking(DROP_STOP);
                true
            }
            None => true,
        }
    }

    async fn create_profile(&self, name: Option<&str>) -> Result<Profile> {
        self.require_profiles()?;
        let name = name.ok_or_else(|| {
            Error::invalid(
                "profile name",
                "local profiles need a name (their directory)",
            )
        })?;
        let path = self.profile_path(&ProfileRef::Name(name.to_string()))?;
        fs::create_dir_all(&path)?;
        self.get_profile(&ProfileRef::Name(name.to_string())).await
    }

    async fn get_profile(&self, profile: &ProfileRef) -> Result<Profile> {
        self.require_profiles()?;
        let path = self.profile_path(profile)?;
        if !path.is_dir() {
            return Err(Error::NotFound(format!(
                "local profile '{}'",
                profile.as_str()
            )));
        }
        Ok(local_profile(profile.as_str(), &path))
    }

    async fn list_profiles(&self) -> Result<Vec<Profile>> {
        self.require_profiles()?;
        let Ok(entries) = fs::read_dir(&self.profiles_dir) else {
            return Ok(Vec::new());
        };
        let mut out: Vec<Profile> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                check_profile_name(&name).ok()?;
                Some(local_profile(&name, &e.path()))
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    async fn delete_profile(&self, profile: &ProfileRef) -> Result<()> {
        self.require_profiles()?;
        let path = self.profile_path(profile)?;
        self.free_profiles_of_ended_browsers();
        let _reservation =
            ProfileReservation::new(&self.profiles_in_use, &path, profile.as_str()).await?;
        if !path.is_dir() {
            return Err(Error::NotFound(format!(
                "local profile '{}'",
                profile.as_str()
            )));
        }
        fs::remove_dir_all(&path)?;
        Ok(())
    }
}

impl LocalProvider {
    fn require_profiles(&self) -> Result<()> {
        if self.caps.profiles {
            Ok(())
        } else {
            Err(Error::unsupported(
                ProviderKind::Local,
                "profiles (lightpanda)",
            ))
        }
    }
}

fn local_profile(name: &str, path: &Path) -> Profile {
    let mut profile = Profile::new(ProviderKind::Local, name);
    profile.name = Some(name.to_string());
    profile.created_at = fs::metadata(path)
        .and_then(|m| m.created().or_else(|_| m.modified()))
        .ok()
        .map(chrono::DateTime::<Utc>::from);
    profile.raw = serde_json::json!({"path": path.display().to_string()});
    profile
}

/// `ws://127.0.0.1:<port><path>` from Chromium's `DevToolsActivePort` file.
fn read_devtools_port(user_data_dir: &Path) -> Option<String> {
    let content = fs::read_to_string(user_data_dir.join(DEVTOOLS_PORT_FILE)).ok()?;
    let mut lines = content.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    if port == 0 || !path.starts_with("/devtools/browser/") {
        return None;
    }
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

async fn probe_lightpanda(port: u16) -> Option<String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    tokio::task::spawn_blocking(move || {
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).ok()
    })
    .await
    .ok()
    .flatten()
    .map(|_| format!("ws://127.0.0.1:{port}"))
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn read_tail(path: &Path) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return "(no output)".into();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(2000)));
    let mut buf = String::new();
    let _ = file.read_to_string(&mut buf);
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        "(no output)".into()
    } else {
        trimmed.to_string()
    }
}

/// Copy a profile directory, skipping Chromium's lock files and debugging port. The profile may be in use: what
/// the browser deletes while the copy runs is left out.
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    copy_entries(fs::read_dir(from)?, to)
}

fn copy_entries(entries: fs::ReadDir, to: &Path) -> Result<()> {
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("Singleton") || name == DEVTOOLS_PORT_FILE {
            continue;
        }
        let target = to.join(&name);
        let Some(kind) = unless_gone(entry.file_type())? else {
            continue;
        };
        if kind.is_dir() {
            if let Some(children) = unless_gone(fs::read_dir(entry.path()))? {
                fs::create_dir_all(&target)?;
                copy_entries(children, &target)?;
            }
        } else if kind.is_file() {
            unless_gone(fs::copy(entry.path(), &target))?;
        }
    }
    Ok(())
}

/// `None` when the file or directory no longer exists.
fn unless_gone<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Spawn `sh` waiting on a pipe from this process; when the pipe closes (this process exited),
/// it kills the browser's process group and removes the session's run directory.
#[cfg(unix)]
fn spawn_watchdog(pgid: u32, run_dir: &Path) -> Option<(Child, ChildStdin)> {
    use std::os::unix::process::CommandExt;

    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"read _ignored; kill -s KILL -- -"$1" 2>/dev/null; sleep 1; rm -rf -- "$2""#)
        .arg("sh")
        .arg(pgid.to_string())
        .arg(run_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| tracing::warn!(error = %e, "cannot start the browser watchdog"))
        .ok()?;
    let stdin = child.stdin.take()?;
    Some((child, stdin))
}

#[cfg(not(unix))]
fn spawn_watchdog(_pgid: u32, _run_dir: &Path) -> Option<(Child, ChildStdin)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_dir_skips_what_vanishes_meanwhile() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("from");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("sub/kept"), "kept").unwrap();
        fs::write(from.join("SingletonLock"), "").unwrap();
        fs::write(from.join(DEVTOOLS_PORT_FILE), "").unwrap();
        let done = AtomicBool::new(false);
        let failed = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    for i in 0..20 {
                        let dir = from.join(format!("cache{i}"));
                        fs::create_dir_all(&dir).unwrap();
                        fs::write(dir.join("entry"), "x").unwrap();
                        fs::write(from.join(format!("file{i}")), "x").unwrap();
                    }
                    for i in 0..20 {
                        fs::remove_dir_all(from.join(format!("cache{i}"))).unwrap();
                        fs::remove_file(from.join(format!("file{i}"))).unwrap();
                    }
                }
            });
            let failed = (0..200).find_map(|i| {
                let to = root.path().join(format!("to{i}"));
                copy_dir(&from, &to).err().or_else(|| {
                    assert_eq!(fs::read_to_string(to.join("sub/kept")).unwrap(), "kept");
                    assert!(!to.join("SingletonLock").exists());
                    None
                })
            });
            done.store(true, Ordering::Relaxed);
            failed
        });
        assert!(failed.is_none(), "{failed:?}");
        assert!(!root.path().join("to0").join(DEVTOOLS_PORT_FILE).exists());
        assert!(copy_dir(&root.path().join("missing"), &root.path().join("to")).is_err());
    }

    #[test]
    fn devtools_port_file_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_devtools_port(dir.path()).is_none());
        fs::write(
            dir.path().join("DevToolsActivePort"),
            "9333\n/devtools/browser/abc\n",
        )
        .unwrap();
        assert_eq!(
            read_devtools_port(dir.path()).unwrap(),
            "ws://127.0.0.1:9333/devtools/browser/abc"
        );
        fs::write(dir.path().join("DevToolsActivePort"), "9333\n").unwrap();
        assert!(read_devtools_port(dir.path()).is_none());
    }

    #[test]
    fn profile_names_are_checked() {
        assert!(check_profile_name("work-1.main_x").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "with space"] {
            assert!(check_profile_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn chromium_args_follow_options() {
        let provider = LocalProvider::new(&ClientOptions::default()).unwrap();
        let opts = SessionOptions::default()
            .with_viewport(crate::Viewport::new(800, 600))
            .with_headless(false)
            .with_start_url("https://example.com/");
        let args = provider.chromium_args(&opts, Path::new("/tmp/x")).unwrap();
        assert!(args.contains(&"--window-size=800,600".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("--headless")));
        assert_eq!(args.last().unwrap(), "https://example.com/");
        let args = provider
            .chromium_args(&SessionOptions::default(), Path::new("/tmp/x"))
            .unwrap();
        assert!(args.contains(&"--headless=new".to_string()));
    }

    #[test]
    fn local_proxy_rejects_embedded_and_explicit_credentials() {
        let provider = LocalProvider::new(&ClientOptions::default()).unwrap();
        let ok_opts = SessionOptions::default().with_proxy(Proxy::Custom {
            server: "http://proxy.example:8080".into(),
            username: None,
            password: None,
        });
        assert!(provider.validate(&ok_opts).is_ok());
        let args = provider
            .chromium_args(&ok_opts, Path::new("/tmp/x"))
            .unwrap();
        assert!(args.contains(&"--proxy-server=http://proxy.example:8080".to_string()));

        for server in [
            "http://alice:s3cret@proxy.example:8080",
            "http://alice@proxy.example:8080",
            "http://:s3cret@proxy.example:8080",
            "socks5://alice:s3cret@127.0.0.1:1080",
        ] {
            let opts = SessionOptions::default().with_proxy(Proxy::Custom {
                server: server.into(),
                username: None,
                password: None,
            });
            let err = provider.validate(&opts).unwrap_err();
            assert!(
                matches!(err, Error::InvalidOption { ref option, .. } if option == "proxy"),
                "{server}: {err:?}"
            );
            assert!(
                !err.to_string().contains("s3cret"),
                "error must not leak password: {err}"
            );
            assert!(
                provider.chromium_args(&opts, Path::new("/tmp/x")).is_err(),
                "{server}"
            );
        }

        let explicit = SessionOptions::default().with_proxy(Proxy::Custom {
            server: "http://proxy.example:8080".into(),
            username: Some("alice".into()),
            password: None,
        });
        assert!(provider.validate(&explicit).is_err());
        assert!(
            provider
                .chromium_args(&explicit, Path::new("/tmp/x"))
                .is_err()
        );
    }
}
