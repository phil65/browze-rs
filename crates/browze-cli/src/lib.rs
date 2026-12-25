//! `browze` command line and stdio MCP server.

pub mod mcp;
mod options;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use browze::{
    Browsers, ClientOptions, Error, ListFilter, LiveViewMode, LocalEngine, LocalOptions, Profile,
    ProfileRef, ProviderKind, Session, SessionGuard, SessionStatus,
};
use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use serde_json::Value;

pub use options::{SessionArgs, parse_labels};

/// Like the macro of the standard library, but a reader that has gone (`| head -1`) doesn't
/// panic: `session new` must still keep or close its session.
macro_rules! println {
    ($($arg:tt)*) => { write_line(std::io::stdout(), format_args!($($arg)*)) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { write_line(std::io::stderr(), format_args!($($arg)*)) };
}

fn write_line(mut out: impl std::io::Write, line: std::fmt::Arguments<'_>) {
    match writeln!(out, "{line}") {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => {
            panic!("failed to write output: {err}")
        }
        _ => {}
    }
}

/// The command name (the project name).
const BIN: &str = browze::NAME;

#[derive(Parser, Debug)]
#[command(
    name = BIN,
    version,
    about = "Start, list and close browser sessions on Steel, Browserbase, Kernel or a local Chromium; \
             hand the CDP URL to Playwright, Puppeteer or chromiumoxide"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Command,
}

/// Provider selection and client options.
#[derive(Args, Clone, Default)]
pub struct GlobalArgs {
    /// Provider (local, steel, browserbase, kernel). Default: the first API key found in the
    /// environment (STEEL_API_KEY, BROWSERBASE_API_KEY, KERNEL_API_KEY), else local.
    #[arg(long, short = 'p', global = true)]
    pub provider: Option<String>,

    /// API key (default: the provider's environment variable).
    #[arg(long, global = true, hide_env_values = true)]
    pub api_key: Option<String>,

    /// API base URL (self-hosted Steel, tests). Environment API keys are never sent to it.
    #[arg(long, global = true)]
    pub base_url: Option<String>,

    /// Browserbase project id (default: BROWSERBASE_PROJECT_ID; optional).
    #[arg(long, global = true)]
    pub project_id: Option<String>,

    /// Value of the label every new session gets (default "default"); `session close-all`
    /// closes the sessions carrying it.
    #[arg(long, global = true)]
    pub client_id: Option<String>,

    /// Local provider: browser executable (default: CHROME_PATH, then common install paths).
    #[arg(long, global = true, value_name = "PATH")]
    pub chrome: Option<PathBuf>,

    /// Local provider: engine (chromium or lightpanda).
    #[arg(long, global = true)]
    pub engine: Option<String>,

    /// Local provider: pass --no-sandbox (as root in containers).
    #[arg(long, global = true)]
    pub no_sandbox: bool,

    /// Local provider: directory of named profiles.
    #[arg(long, global = true, value_name = "DIR")]
    pub profiles_dir: Option<PathBuf>,

    /// HTTP timeout in seconds (default 30).
    #[arg(long, global = true, value_name = "SECS")]
    pub http_timeout: Option<f64>,

    /// JSON output.
    #[arg(long, global = true)]
    pub json: bool,
}

impl std::fmt::Debug for GlobalArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalArgs")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("base_url", &self.base_url)
            .field("json", &self.json)
            .finish_non_exhaustive()
    }
}

impl GlobalArgs {
    pub fn client_options(&self) -> Result<ClientOptions, Error> {
        let mut opts = ClientOptions::default();
        if let Some(key) = &self.api_key {
            opts = opts.with_api_key(key.clone());
        }
        if let Some(url) = &self.base_url {
            opts = opts.with_base_url(url.clone());
        }
        if let Some(project) = &self.project_id {
            opts = opts.with_project_id(project.clone());
        }
        if let Some(id) = &self.client_id {
            opts = opts.with_client_id(id.clone());
        }
        if let Some(secs) = self.http_timeout {
            let timeout = std::time::Duration::try_from_secs_f64(secs)
                .map_err(|_| Error::invalid("http_timeout", "must be a positive number"))?;
            opts = opts.with_http_timeout(timeout);
        }
        let mut local = LocalOptions::default();
        local.binary = self.chrome.clone();
        local.no_sandbox = self.no_sandbox;
        local.profiles_dir = self.profiles_dir.clone();
        if let Some(engine) = &self.engine {
            local.engine = engine.parse::<LocalEngine>()?;
        }
        Ok(opts.with_local(local))
    }

    /// Open the selected provider (or the first configured one).
    pub fn open(&self) -> Result<Browsers, Error> {
        let opts = self.client_options()?;
        match &self.provider {
            Some(name) => Browsers::open(name.parse::<ProviderKind>()?, opts),
            None if self.api_key.is_some() || self.base_url.is_some() => Err(Error::Config(
                "--api-key / --base-url need --provider".into(),
            )),
            None => Browsers::open_auto(opts),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Show which providers are compiled in and configured.
    Providers,
    /// Show the capability flags of the selected provider.
    Capabilities,
    /// Manage sessions.
    #[command(subcommand)]
    Session(SessionCommand),
    /// Manage profiles (stored browser state).
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Run the stdio MCP server.
    Mcp,
    /// Print shell completions.
    Completions { shell: Shell },
}

#[derive(Subcommand, Debug)]
pub enum SessionCommand {
    /// Start a session and print its id, CDP URL and live-view URL.
    ///
    /// Hosted sessions keep running after the command exits (until their timeout or `session
    /// close`), unless --wait is given. A local browser lives as long as the command: it waits
    /// for Ctrl-C, or until the browser ends (an error, unless --max-duration ended it).
    New {
        #[command(flatten)]
        options: Box<SessionArgs>,
        /// Wait for Ctrl-C (or SIGTERM), then close the session.
        #[arg(long)]
        wait: bool,
    },
    /// Show one session.
    Get {
        id: String,
        /// Print the CDP and live-view URLs (they contain access tokens).
        #[arg(long)]
        reveal: bool,
    },
    /// List sessions (active ones by default).
    List {
        /// Include stopped sessions.
        #[arg(long)]
        all: bool,
        /// Only sessions with this label (key=value; repeatable).
        #[arg(long = "label", value_name = "KEY=VALUE")]
        labels: Vec<String>,
        #[arg(long)]
        limit: Option<usize>,
        /// Print the CDP and live-view URLs (they contain access tokens).
        #[arg(long)]
        reveal: bool,
    },
    /// Close sessions. One that cannot be closed does not keep the others from being closed.
    Close {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Close active sessions: by default the ones carrying this client's label
    /// (`browze=<client id>`), with --label the ones matching, with --all every one.
    CloseAll {
        /// Close every active session of the account, whoever started it.
        #[arg(long, conflicts_with = "labels")]
        all: bool,
        #[arg(long = "label", value_name = "KEY=VALUE")]
        labels: Vec<String>,
        /// Only print what would be closed.
        #[arg(long)]
        dry_run: bool,
    },
    /// Print a live-view URL.
    LiveView {
        id: String,
        #[arg(long)]
        read_only: bool,
    },
}

#[derive(Args, Debug, Clone)]
#[group(required = true, multiple = false)]
pub struct ProfileSelector {
    /// Profile id.
    #[arg(long)]
    pub id: Option<String>,
    /// Profile name (where the provider supports names).
    #[arg(long)]
    pub name: Option<String>,
}

impl ProfileSelector {
    fn to_ref(&self) -> ProfileRef {
        match (&self.id, &self.name) {
            (Some(id), _) => ProfileRef::Id(id.clone()),
            (None, Some(name)) => ProfileRef::Name(name.clone()),
            (None, None) => unreachable!("clap requires one of --id / --name"),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum ProfileCommand {
    List,
    Get {
        #[command(flatten)]
        profile: ProfileSelector,
    },
    Create {
        #[arg(long)]
        name: Option<String>,
    },
    /// Get the profile called NAME, creating it if missing.
    Ensure {
        name: String,
    },
    Delete {
        #[command(flatten)]
        profile: ProfileSelector,
    },
}

/// Parse `argv` (including the program name) and run; returns the exit code.
pub fn main_from_args<I, T>(argv: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let cli = match Cli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return err.exit_code();
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: cannot start the async runtime: {err}");
            return 1;
        }
    };
    let json = cli.global.json;
    // No global signal handler: one-shot commands keep the default Ctrl-C behaviour (a local
    // browser is still killed by its watchdog); `session new` and `mcp` handle signals themselves.
    let code = runtime.block_on(async move {
        match run(cli).await {
            Ok(()) => 0,
            Err(err) => {
                report_error(&err, json);
                1
            }
        }
    });
    // Give background closes of dropped sessions a moment.
    runtime.shutdown_timeout(std::time::Duration::from_secs(3));
    code
}

fn report_error(err: &Error, json: bool) {
    if json {
        let value = serde_json::json!({"error": {"kind": err.kind(), "message": err.to_string()}});
        eprintln!("{value}");
    } else {
        eprintln!("error: {err}");
    }
}

/// Ctrl-C, or SIGTERM on Unix, with the handlers installed when it is created.
///
/// Create it before the session's CDP URL is printed: a supervisor may send SIGTERM as soon as it
/// has read the URL, and a signal that arrives before the handler exists takes the default action
/// (the process dies without closing the session). A signal received early is kept, so
/// [`ShutdownSignal::recv`] then returns at once. If a handler cannot be installed, that signal
/// is never reported.
pub struct ShutdownSignal {
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
}

impl ShutdownSignal {
    /// Install the handlers. Must be called inside the tokio runtime.
    pub fn new() -> Self {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Self {
                interrupt: signal(SignalKind::interrupt()).ok(),
                terminate: signal(SignalKind::terminate()).ok(),
            }
        }
        #[cfg(windows)]
        {
            Self {
                ctrl_c: tokio::signal::windows::ctrl_c().ok(),
            }
        }
    }

    /// Wait for the first shutdown signal.
    pub async fn recv(&mut self) {
        #[cfg(unix)]
        {
            let interrupt = async {
                match self.interrupt.as_mut() {
                    Some(s) => drop(s.recv().await),
                    None => std::future::pending().await,
                }
            };
            let terminate = async {
                match self.terminate.as_mut() {
                    Some(s) => drop(s.recv().await),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = interrupt => {},
                () = terminate => {},
            }
        }
        #[cfg(windows)]
        {
            match self.ctrl_c.as_mut() {
                Some(s) => drop(s.recv().await),
                None => std::future::pending().await,
            }
        }
    }
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn run(cli: Cli) -> Result<(), Error> {
    let global = cli.global;
    let json = global.json;
    match cli.command {
        Command::Providers => {
            print_providers(json);
            Ok(())
        }
        Command::Capabilities => {
            let browsers = global.open()?;
            let caps = serde_json::to_value(browsers.capabilities()).unwrap_or(Value::Null);
            if json {
                print_json(&serde_json::json!({"provider": browsers.kind(), "capabilities": caps}));
            } else {
                println!("provider: {}", browsers.kind());
                if let Value::Object(map) = caps {
                    for (k, v) in map {
                        println!("  {k}: {v}");
                    }
                }
            }
            Ok(())
        }
        Command::Session(cmd) => run_session(&global, cmd).await,
        Command::Profile(cmd) => run_profile(&global, cmd).await,
        Command::Mcp => {
            let browsers = global.open()?;
            mcp::serve_stdio(browsers)
                .await
                .map_err(|e| Error::Config(format!("MCP server: {e}")))
        }
        Command::Completions { shell } => {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), BIN, &mut script);
            println!("{}", String::from_utf8_lossy(&script).trim_end());
            Ok(())
        }
    }
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Compiled-in providers and whether they look configured.
pub fn providers_json() -> Value {
    let rows: Vec<Value> = ProviderKind::ALL
        .iter()
        .map(|kind| {
            let configured = match kind {
                ProviderKind::Local => {
                    browze::providers::local::find_binary(&LocalOptions::default()).is_ok()
                }
                other => browze::AUTO_ENV_VARS
                    .iter()
                    .filter(|(_, k)| k == other)
                    .any(|(var, _)| std::env::var(var).is_ok_and(|v| !v.trim().is_empty())),
            };
            let env = browze::AUTO_ENV_VARS
                .iter()
                .find(|(_, k)| k == kind)
                .map(|(v, _)| *v);
            serde_json::json!({
                "provider": kind,
                "compiled": kind.is_enabled(),
                "configured": configured,
                "api_key_env": env,
            })
        })
        .collect();
    Value::Array(rows)
}

fn print_providers(json: bool) {
    let rows = providers_json();
    if json {
        print_json(&rows);
        return;
    }
    for row in rows.as_array().into_iter().flatten() {
        let what = match row["api_key_env"].as_str() {
            Some(env) if row["configured"] == true => format!("{env} set"),
            Some(env) => format!("{env} not set"),
            None if row["configured"] == true => "browser found".into(),
            None => "no browser found".into(),
        };
        println!(
            "{:<12} {}",
            row["provider"].as_str().unwrap_or_default(),
            if row["compiled"] == true {
                what
            } else {
                "not compiled in".into()
            }
        );
    }
}

fn print_session(session: &Session, reveal: bool, json: bool) {
    if json {
        print_json(&session.to_json(reveal));
        return;
    }
    let url = |u: Option<&str>| match u {
        Some(u) if reveal => u.to_string(),
        Some(_) => "[redacted: use --reveal]".to_string(),
        None => "-".to_string(),
    };
    println!("id:         {}", session.id);
    println!("provider:   {}", session.provider);
    println!("status:     {}", session.status);
    println!("cdp_url:    {}", url(session.cdp_url()));
    println!("live_view:  {}", url(session.live_view_url()));
    if let Some(expires) = session.expires_at {
        println!("expires_at: {}", expires.to_rfc3339());
    }
    if let Some(profile) = &session.profile_id {
        println!("profile:    {profile}");
    }
    if !session.labels.is_empty() {
        println!("labels:     {}", format_labels(&session.labels));
    }
}

fn format_labels(labels: &BTreeMap<String, String>) -> String {
    labels
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn print_sessions(sessions: &[Session], reveal: bool, json: bool) {
    if json {
        print_json(&Value::Array(
            sessions.iter().map(|s| s.to_json(reveal)).collect(),
        ));
        return;
    }
    if sessions.is_empty() {
        println!("no sessions");
        return;
    }
    for s in sessions {
        let created = s
            .created_at
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| "-".into());
        let mut line = format!(
            "{}  {:<9}  {}  {}",
            s.id,
            s.status,
            created,
            format_labels(&s.labels)
        );
        if reveal && let Some(url) = s.cdp_url() {
            line.push_str("  ");
            line.push_str(url);
        }
        println!("{}", line.trim_end());
    }
}

fn print_profiles(profiles: &[Profile], json: bool) {
    if json {
        print_json(&serde_json::to_value(profiles).unwrap_or(Value::Null));
        return;
    }
    if profiles.is_empty() {
        println!("no profiles");
    }
    for p in profiles {
        let created = p
            .created_at
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| "-".into());
        println!(
            "{}  {}  {}",
            p.id,
            p.name.as_deref().unwrap_or("-"),
            created
        );
    }
}

async fn run_session(global: &GlobalArgs, cmd: SessionCommand) -> Result<(), Error> {
    let json = global.json;
    let browsers = global.open()?;
    match cmd {
        SessionCommand::New { options, wait } => {
            let opts = options.to_options()?;
            let local = browsers.kind() == ProviderKind::Local;
            // Before the launch: a signal during the launch or right after the URL is printed
            // then closes the session instead of killing the process.
            let shutdown = (wait || local).then(ShutdownSignal::new);
            let guard = browsers.launch(&opts).await?;
            print_session(guard.session(), true, json);
            if let Some(shutdown) = shutdown {
                hold_until_signal(guard, shutdown, local, json).await
            } else {
                guard.detach();
                if !json {
                    eprintln!(
                        "the session keeps running until its timeout; close it with: {BIN} -p {} session close {}",
                        browsers.kind(),
                        guard.id
                    );
                }
                Ok(())
            }
        }
        SessionCommand::Get { id, reveal } => {
            print_session(&browsers.get_session(&id).await?, reveal, json);
            Ok(())
        }
        SessionCommand::List {
            all,
            labels,
            limit,
            reveal,
        } => {
            let mut filter = if all {
                ListFilter::all()
            } else {
                ListFilter::active()
            };
            filter.labels = parse_labels(&labels)?;
            filter.limit = limit;
            print_sessions(&browsers.list_sessions(&filter).await?, reveal, json);
            Ok(())
        }
        SessionCommand::Close { ids } => {
            let (mut closed, mut gone, mut failed) = (Vec::new(), Vec::new(), Vec::new());
            let mut first_error = None;
            for id in ids {
                let result = browsers.close_session(&id).await;
                // The providers answer the close of an ended session differently, some with the
                // 404 that a wrong id or address gets too: ask whether they know that it ended.
                let ended = result.is_err()
                    && browsers.get_session(&id).await.is_ok_and(|s| {
                        matches!(
                            s.status,
                            SessionStatus::Stopped
                                | SessionStatus::TimedOut
                                | SessionStatus::Failed
                        )
                    });
                match result {
                    Ok(()) => {
                        if !json {
                            println!("closed {id}");
                        }
                        closed.push(id);
                    }
                    Err(_) if ended => {
                        if !json {
                            println!("{id} is already gone");
                        }
                        gone.push(id);
                    }
                    Err(err) => {
                        if !json {
                            let hint = match err {
                                Error::NotFound(_) => {
                                    " (wrong id, provider or --base-url, or it ended and the provider does not say so)"
                                }
                                _ => "",
                            };
                            eprintln!("cannot close {id}: {err}{hint}");
                        }
                        failed.push(serde_json::json!({
                            "id": id, "kind": err.kind(), "message": err.to_string(),
                        }));
                        first_error.get_or_insert(err);
                    }
                }
            }
            if json {
                let mut out = serde_json::json!({"closed": closed});
                if !gone.is_empty() {
                    out["already_gone"] = gone.into();
                }
                if !failed.is_empty() {
                    out["failed"] = failed.into();
                }
                print_json(&out);
            }
            first_error.map_or(Ok(()), Err)
        }
        SessionCommand::CloseAll {
            all,
            labels,
            dry_run,
        } => {
            let mut filter = ListFilter::active();
            filter.labels = if all {
                BTreeMap::new()
            } else if labels.is_empty() {
                browsers.default_labels()
            } else {
                parse_labels(&labels)?
            };
            let ids: Vec<String> = if dry_run {
                browsers
                    .list_sessions(&filter)
                    .await?
                    .into_iter()
                    .map(|s| s.id)
                    .collect()
            } else if all {
                browsers.close_all().await?
            } else {
                browsers.reap(Some(&filter.labels)).await?
            };
            let key = if dry_run { "would_close" } else { "closed" };
            if json {
                print_json(&serde_json::json!({ key: ids }));
            } else if ids.is_empty() {
                println!("no matching active sessions");
            } else {
                let verb = if dry_run { "would close" } else { "closed" };
                ids.iter().for_each(|id| println!("{verb} {id}"));
            }
            Ok(())
        }
        SessionCommand::LiveView { id, read_only } => {
            let mode = if read_only {
                LiveViewMode::ReadOnly
            } else {
                LiveViewMode::Interactive
            };
            let url = browsers.live_view(&id, mode).await?;
            let url = browze::ExposeSecret::expose_secret(&url);
            if json {
                print_json(&serde_json::json!({"live_view_url": url}));
            } else {
                println!("{url}");
            }
            Ok(())
        }
    }
}

/// Wait until a local browser has ended without a signal to this process. An error, unless its
/// maximum duration ended it: the provider forgets the session then.
async fn local_browser_end(guard: &SessionGuard) -> Result<(), Error> {
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        match guard.refresh().await {
            Ok(session) if session.status.is_active() => {}
            Ok(_) => {
                return Err(Error::Io(std::io::Error::other(
                    "the browser crashed or was closed",
                )));
            }
            Err(Error::NotFound(_)) => return Ok(()),
            Err(err) => return Err(err),
        }
    }
}

async fn hold_until_signal(
    guard: SessionGuard,
    mut shutdown: ShutdownSignal,
    local: bool,
    json: bool,
) -> Result<(), Error> {
    if !json {
        let what = if local {
            "the local browser runs"
        } else {
            "waiting"
        };
        eprintln!("{what} until Ctrl-C (or SIGTERM); then the session is closed");
    }
    let ended = tokio::select! {
        () = shutdown.recv() => None,
        ended = local_browser_end(&guard), if local => Some(ended),
    };
    guard.close().await?;
    if let Some(ended) = ended {
        ended?;
        if !json {
            eprintln!("the browser reached its maximum duration");
        }
    }
    if !json {
        eprintln!("closed {}", guard.id);
    }
    Ok(())
}

async fn run_profile(global: &GlobalArgs, cmd: ProfileCommand) -> Result<(), Error> {
    let json = global.json;
    let browsers = global.open()?;
    match cmd {
        ProfileCommand::List => print_profiles(&browsers.list_profiles().await?, json),
        ProfileCommand::Get { profile } => {
            print_profiles(&[browsers.get_profile(&profile.to_ref()).await?], json);
        }
        ProfileCommand::Create { name } => {
            print_profiles(&[browsers.create_profile(name.as_deref()).await?], json);
        }
        ProfileCommand::Ensure { name } => {
            print_profiles(&[browsers.ensure_profile(&name).await?], json);
        }
        ProfileCommand::Delete { profile } => {
            let r = profile.to_ref();
            browsers.delete_profile(&r).await?;
            if json {
                print_json(&serde_json::json!({"deleted": r.as_str()}));
            } else {
                println!("deleted {}", r.as_str());
            }
        }
    }
    Ok(())
}
