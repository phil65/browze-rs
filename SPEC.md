# `browze`: Technical Specification

> **Status:** v0.1 (2026-12-12).
> **What it is:** one async Rust API for browser *session management* on hosted providers and a
> local Chromium, with Python and TypeScript bindings and a CLI / MCP server.
> **What it is not:** a browser-automation library. Playwright, Puppeteer or chromiumoxide connect
> to the session's CDP websocket URL.

---

## 1. Goals

1. **One API, honest about differences.** A shared model for create / get / list / close, the CDP
   and live-view URLs, profiles and lifetimes; static `Capabilities` per provider; an option a
   provider cannot honour is an `Unsupported` error raised before any request that could start a
   billable browser, never a silent no-op.
2. **Leaks are bugs that cost money.** Short default lifetime, owning guards with context-manager
   support in every language, a warning plus a fallback close when an open session object is
   dropped, a label on every session, `reap` and `close_all`.
3. **Thin clients.** `reqwest` + `serde`, a handful of hand-written endpoints per provider, no
   vendor SDKs; each provider behind a Cargo feature.
4. **Secrets stay secret.** API keys and the tokens inside CDP / live-view URLs never reach logs,
   `Debug` or default JSON.
5. **Extensible without core changes**: more providers (new modules) and a session-broker server
   (new crate, PLAN.md phase 2) on top of the same public API.

## 2. Toolchain

Rust edition 2024, MSRV 1.95, `reqwest 0.13` (`rustls`, `json`, `query`), `tokio 1`, `serde 1`,
`chrono 0.4`, `thiserror 2`, `secrecy 0.10`, `url 2`, `tracing 0.1`, `async-trait`; `tempfile` +
`libc` for the local provider. Bindings: `pyo3 0.30` (`abi3-py314`) + `pyo3-async-runtimes`
(maturin), `napi 3` + `napi-derive 3`. CLI: `clap 4`, `rmcp 3` (stdio MCP).

## 3. Workspace layout and features

```text
browze/
├── crates/
│   ├── browze/        # core: model, provider trait, Browsers/SessionGuard, http, providers/
│   ├── browze-cli/    # `browze` binary: CLI + MCP server
│   ├── browze-py/     # PyO3 package `browze_rs` (dist `browze-rs`)
│   └── browze-napi/   # napi-rs package `browze-rs`
└── scripts/                  # spec trimming / Browserbase spec rebuild
```

| Feature | Provides | Default |
|---|---|:---:|
| `local` | Chromium / Lightpanda launched on this machine | yes |
| `steel` | Steel cloud and self-hosted `steel-browser` | yes |
| `browserbase` | Browserbase | yes |
| `kernel` | Kernel | yes |
| `schema` | `schemars::JsonSchema` on the plain model types | no |
| `all` | everything | — |

Opening a provider whose feature is off is a `Config` error.

## 4. Data model

```rust
pub enum ProviderKind { Local, Steel, Browserbase, Kernel }            // #[non_exhaustive]

pub struct SessionOptions {                                           // #[non_exhaustive], Default, serde
    pub max_duration: Option<Duration>,   // JSON: max_duration_secs
    pub idle_timeout: Option<Duration>,   // JSON: idle_timeout_secs
    pub keep_alive: Option<bool>,         // survive a CDP disconnect
    pub viewport: Option<Viewport>,
    pub headless: Option<bool>,
    pub region: Option<String>,
    pub proxy: Option<Proxy>,             // Managed { country, state, city } | Custom { server, username, password } | Off
    pub stealth: Option<bool>,
    pub solve_captchas: Option<bool>,
    pub profile: Option<ProfileUse>,      // { profile: Option<ProfileRef::{Id,Name}>, persist }
    pub record: Option<bool>,
    pub extension_ids: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub start_url: Option<String>,
    pub extra: serde_json::Value,         // object, deep-merged into the request body last, not validated
}

pub struct Session {                     // #[non_exhaustive]; Debug / Serialize redact the URLs
    pub provider: ProviderKind,
    pub id: String,
    pub cdp_url: Option<SecretString>,
    pub live_view_url: Option<SecretString>,
    pub status: SessionStatus,            // Starting | Running | Stopped | Failed | TimedOut | Unknown(raw)
    pub created_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub profile_id: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub raw: serde_json::Value,           // untouched response
}

pub struct Capabilities {                // static per provider (per engine for local)
    pub live_view: LiveViewSupport,       // None | ReadOnly | Interactive | InteractiveAndReadOnly
    pub recording: Option<RecordingFormat>,
    pub regions: &'static [&'static str],
    pub list_sessions: bool, pub labels: bool, pub label_filter: bool,
    pub max_duration: bool, pub idle_timeout: bool, pub extend: bool, pub keep_alive_flag: bool,
    pub profiles: bool, pub profile_by_name: bool, pub profile_create: bool,
    pub profile_list: bool, pub profile_from_session: bool,
    pub managed_proxy_geo: bool, pub custom_proxy: bool, pub stealth: bool,
    pub captcha_solving: bool, pub headless_choice: bool, pub viewport: bool,
    pub extensions: bool, pub start_url: bool,
}
```

Also `Profile { provider, id, name, created_at, raw }`, `ListFilter { active_only (default true),
labels, limit }`, `LiveViewMode { Interactive, ReadOnly }`, `ClientOptions { api_key, base_url,
project_id, http_timeout, client_id, local: LocalOptions }`, `LocalOptions { engine, binary,
profiles_dir, no_sandbox, args, launch_timeout }`.

## 5. Core API

```rust
#[async_trait]
pub trait BrowserProvider: Send + Sync + 'static {
    fn kind(&self) -> ProviderKind;
    fn capabilities(&self) -> &Capabilities;
    fn validate(&self, opts: &SessionOptions) -> Result<()>;          // default: validate_common
    async fn create_session(&self, opts: &SessionOptions) -> Result<Session>;
    async fn get_session(&self, id: &str) -> Result<Session>;
    async fn list_sessions(&self, filter: &ListFilter) -> Result<Vec<Session>>;
    async fn close_session(&self, id: &str) -> Result<()>;
    fn close_now(&self, id: &str) -> bool { false }                    // sync close for Drop (local)
    async fn live_view(&self, id: &str, mode: LiveViewMode) -> Result<SecretString>; // default Unsupported
    async fn extend_session(&self, id: &str, by: Duration) -> Result<()>;            // default Unsupported
    async fn create_profile(&self, name: Option<&str>) -> Result<Profile>;           // default Unsupported
    async fn get_profile(&self, r: &ProfileRef) -> Result<Profile>;                  // default Unsupported
    async fn list_profiles(&self) -> Result<Vec<Profile>>;                           // default Unsupported
    async fn delete_profile(&self, r: &ProfileRef) -> Result<()>;                    // default Unsupported
    async fn request_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value>;
}

#[derive(Clone)] pub struct Browsers { /* Arc<dyn BrowserProvider>, client_id */ }
impl Browsers {
    pub fn open(kind: ProviderKind, opts: ClientOptions) -> Result<Self>;
    pub fn open_auto(opts: ClientOptions) -> Result<Self>;   // STEEL_API_KEY, BROWSERBASE_API_KEY, KERNEL_API_KEY, else local
    pub fn from_provider(p: Arc<dyn BrowserProvider>, client_id: Option<String>) -> Self;
    pub fn validate(&self, opts: &SessionOptions) -> Result<()>;
    pub async fn launch(&self, opts: &SessionOptions) -> Result<SessionGuard>;
    pub async fn create_session(&self, opts: &SessionOptions) -> Result<Session>; // unguarded
    pub async fn get_session / list_sessions / close_session / live_view / extend_session;
    pub async fn close_all(&self) -> Result<Vec<String>>;                         // every active session
    pub async fn reap(&self, labels: Option<&BTreeMap<String, String>>) -> Result<Vec<String>>;
    pub async fn create_profile / get_profile / list_profiles / delete_profile;
    pub async fn ensure_profile(&self, name: &str) -> Result<Profile>;           // get by name, else create
    pub async fn request_json(...);
}

pub struct SessionGuard { /* provider, session, closed, detached */ }        // Deref<Target = Session>
impl SessionGuard {
    pub async fn close(&self) -> Result<()>;      // idempotent; NotFound counts as closed
    pub async fn refresh(&self) -> Result<Session>;
    pub async fn live_view(&self, mode: LiveViewMode) -> Result<SecretString>;
    pub fn detach(&self);                         // keep running, no warning
    pub fn into_session(self) -> Session;         // detach + data
}
// Drop of an open, attached guard: tracing::warn!, then close_now (local) or a spawned close on
// the current Tokio runtime (hosted); without a runtime the session runs until its timeout.
```

### Rules shared by all providers

- **Validation** (`validate_common`, then provider ranges), before any request: every `Some` /
  non-empty option needs its capability; `keep_alive = false` needs `keep_alive_flag`;
  `stealth = true` / `solve_captchas = true` / `record = true` need the capability (`false` is
  always fine); `region` must be in `regions`; zero durations, malformed URLs and a non-object
  `extra` are `InvalidOption`; `ProfileRef::Name` needs `profile_by_name`; `profile: None` with
  `persist` needs `profile_from_session`.
- **Default lifetime**: `max_duration` unset → `DEFAULT_MAX_DURATION` (5 min) where the provider
  has a hard maximum (Steel, Browserbase). Kernel keeps its own 60 s inactivity default; local has
  no default (the browser lives with its owner).
- **Labels**: `Browsers` adds `browze=<client_id>` (default `default`) unless the key is
  set. `reap(None)` closes the active sessions carrying it; list filters run server-side where
  possible and always client-side too.
- **Never turned on implicitly**: stealth, captcha solving (Browserbase's server default is on, so
  `solveCaptchas: false` is always sent).
- **HTTP**: `User-Agent: browze/<version>`, 30 s timeout, only `GET` retried (429 / 502 /
  503 / 504, `Retry-After` capped at 5 s). 401 → `Auth`, 402 / 403 → `Plan`, 404 → `NotFound`,
  429 → `RateLimited { retry_after }`, else `Api { status, message }`.
- **Keys**: explicit `api_key`, else the provider's environment variable, but only when no custom
  `base_url` is set.
- **Redaction**: `Session` `Debug` and `Serialize` print `[redacted]` for both URLs and blank the
  token-bearing keys of `raw` (`model::SECRET_KEYS`, plus any string containing one of the two
  URLs);
  `to_json(true)` reveals. The bindings follow (`repr`, `JSON.stringify`, CLI / MCP listings).

## 6. Provider mapping

### Endpoints

| Operation | Steel | Browserbase | Kernel | local |
|---|---|---|---|---|
| create | `POST /v1/sessions` | `POST /v1/sessions` | `POST /browsers` | spawn browser |
| get | `GET /v1/sessions/{id}` | `GET /v1/sessions/{id}` | `GET /browsers/{id}` | registry |
| list | `GET /v1/sessions?status=live&metadata[k]=v&limit&cursorId` | `GET /v1/sessions?status=PENDING`, then `=RUNNING`, `q=user_metadata['k']:'v'` (first label; rest client-side) | `GET /browsers?status=active&tags[k]=v&limit&offset` | registry (this process) |
| close | `POST /v1/sessions/{id}/release` | `POST /v1/sessions/{id}` `{"status":"REQUEST_RELEASE"}` | `DELETE /browsers/{id}` | SIGTERM, 3 s, SIGKILL (process group) |
| live view | `debugUrl` (in the session); read-only: `+ interactive=false` | `GET /v1/sessions/{id}/debug` → `debuggerFullscreenUrl`; read-only: `Unsupported` | `POST /browsers/{id}/live_view {scope: control / read}`; `browser_live_view_url` in the session | `Unsupported` |
| auth | `steel-api-key` (none for self-hosted without a key) | `X-BB-API-Key` | `Authorization: Bearer` | — |

### Session options → request fields

| Option | Steel | Browserbase | Kernel | local (Chromium) |
|---|---|---|---|---|
| `max_duration` | `timeout` (ms; default 300 000) | `timeout` (s, 60–21 600; default 300) | `Unsupported` | timer that stops the browser |
| `idle_timeout` | `inactivityTimeout` (ms) | `Unsupported` | `timeout_seconds` (10–259 200) | `Unsupported` |
| `keep_alive` | `true` ok (default), `false` `Unsupported` | `keepAlive` | as Steel | as Steel |
| `viewport` | `dimensions {width, height}` | `browserSettings.viewport` | `viewport` | `--window-size=W,H` |
| `headless` | `headless` | `Unsupported` | `headless` | `--headless=new` (default on) |
| `region` | `region` (8) | `region` (4) | `region` (4) | `Unsupported` |
| `proxy: Managed` | `useProxy: true` or `{geolocation: {country, state, city}}` (upper-case) | `proxies: true` or `[{type: "browserbase", geolocation}]` (state only with US) | `Unsupported` (proxy resources: use `extra`) | `Unsupported` |
| `proxy: Custom` | `proxyUrl` with credentials in the URL | `proxies: [{type: "external", server, username, password}]` | `Unsupported` | `--proxy-server` (no credentials) |
| `proxy: Off` | `useProxy: false` | `proxies: false` | `proxy: {mode: "direct"}` | default |
| `stealth` | `Unsupported` (Steel's `stealth` field, new in 2026-12, only via `extra`; not mapped yet) | `browserSettings.verified` | `challenge_handling.enabled = true` + `proxy.mode = "auto"` (the spec's equivalent of the deprecated `stealth`) | `Unsupported` |
| `solve_captchas` | `solveCaptcha` | `browserSettings.solveCaptchas` (always sent) | `challenge_handling.enabled` | `Unsupported` |
| `profile` | `profileId`, `persistProfile`; no profile + persist → new profile | `browserSettings.context {id, persist}` | `profile {id or name, save_changes}` | `--user-data-dir=<profiles_dir>/<name>`; without persist a throw-away copy |
| `record` | `recording` | `browserSettings.recordSession` | `start_replay` | `Unsupported` |
| `extension_ids` | `extensionIds` | `extensionId` (at most one) | `extensions [{id}]` | `Unsupported` |
| `labels` | `metadata` | `userMetadata` (≤ 20 keys) | `tags` (≤ 50) | in memory |
| `start_url` | `Unsupported` | `Unsupported` | `start_url` | last command-line argument |
| `extra` | deep-merged into the body | deep-merged | deep-merged | `Unsupported` (use `LocalOptions.args`) |

### Responses → `Session`

| Field | Steel | Browserbase | Kernel | local |
|---|---|---|---|---|
| `id` | `id` | `id` | `session_id` | `local-<pid>-<ms>-<n>` |
| `cdp_url` | `websocketUrl` | `connectUrl` (not in lists) | `cdp_ws_url` | `ws://127.0.0.1:<port>/devtools/browser/<id>` from `DevToolsActivePort` |
| `live_view_url` | `debugUrl` | — (separate call) | `browser_live_view_url` | — |
| `status` | `live` → Running; `released` → Stopped, or TimedOut for `timeout` / `inactivity_timeout` / `creation_timeout`; `failed` → Failed | `PENDING` → Starting, `RUNNING` → Running, `COMPLETED` → Stopped, `TIMED_OUT` → TimedOut, `ERROR` → Failed | `deleted_at` set → Stopped, else Running | process alive → Running, else Stopped |
| `created_at` / `expires_at` | `createdAt` / `createdAt + timeout` while live | `createdAt` / `expiresAt` | `created_at` / — | launch time / — |
| `profile_id` | `profileId` | `contextId` | `profile.id` | profile name |
| `labels` | `metadata` | `userMetadata` | `tags` | options |

### Profiles

| | Steel | Browserbase (contexts) | Kernel | local |
|---|---|---|---|---|
| create | `Unsupported` (needs a `userDataDir` upload; use `persist` on a session) | `POST /v1/contexts {projectId?, name?}` | `POST /profiles {name}` | `mkdir <profiles_dir>/<name>` |
| get | `GET /v1/profiles/{id}` | `GET /v1/contexts/{id}` | `GET /profiles/{id_or_name}` | directory |
| list | `GET /v1/profiles` | `Unsupported` | `GET /profiles` (paged) | directories |
| delete | `DELETE /v1/profiles/{id}` | `DELETE /v1/contexts/{id}` | `DELETE /profiles/{id_or_name}` | `rm -r` (refused while in use) |
| by name | no | no | yes | yes (name = id) |

`ensure_profile(name)` needs `profile_by_name` and `profile_create`: Kernel and local.

### Local provider lifetime

The browser runs in its own process group (`process_group(0)`). It is stopped (SIGTERM to the
browser process, so that Chromium can write its profile, then SIGKILL to the group) by `close`, by
dropping its guard (synchronously, 1 s grace), by dropping the provider, by `max_duration`, and on
Unix by a watchdog: `sh -c 'read; kill -KILL -- -PGID; rm -rf RUN_DIR'` whose stdin is a pipe held
by this process, so any exit of the owner (including SIGKILL or `os._exit`) kills the browser and
removes its temporary user-data-dir. Windows lacks the watchdog (PLAN.md).

If the started program is a wrapper script, the SIGTERM goes to the browser it runs, whose process id is in
Chromium's `SingletonLock`.

A persistent profile belongs to one session until its browser has stopped. A second launch fails with
`InvalidOption` ("in use"), but if the browser is being stopped (also after a cancelled launch), it
waits for that, up to 5 s.

## 7. Bindings, CLI and MCP

- **Python** (`browze_rs`): `open(provider, *, api_key, base_url, project_id, http_timeout,
  client_id, chrome, engine, no_sandbox, profiles_dir, browser_args, launch_timeout)`,
  `open_auto(...)`; `Browsers.launch(**options)` returns a `Launch` usable as `async with` or
  awaitable; `Session` (`cdp_url`, `live_view_url`, `status`, …, `close()`, `detach()`,
  `live_view()`, `to_dict(reveal=)`, `async with`); a garbage-collected open session emits a
  `ResourceWarning` and is closed. Exceptions: `BrowzeError` and subclasses (`UnsupportedError`,
  `InvalidOptionError`, `ConfigError`, `AuthError`, `PlanError`, `RateLimitError`,
  `NotFoundError`, `ApiError`, `LaunchError`). Installs only the `browze` command (the CLI compiled in).
- **TypeScript** (`browze-rs`): `open(provider, options)`, `openAuto`, `Browsers.launch`
  → `Session` with `[Symbol.asyncDispose]` (`await using`); errors carry `[kind]` and a status code;
  `JSON.stringify(session)` redacts, `toObject(true)` reveals.
- **CLI** (`browze`): `providers`, `capabilities`, `session new | get | list | close |
  close-all | live-view`, `profile list | get | create | ensure | delete`, `mcp`, `completions`;
  `--json`. `session new` holds a local browser (or, with `--wait`, any session) until Ctrl-C /
  SIGTERM; `close-all` defaults to this client's label, `--all` for the whole account,
  `--dry-run`.
- **MCP** (`browze mcp`, stdio): `capabilities`, `create_session` (returns the URLs;
  `keep` to survive the server), `get_session` / `list_sessions` (redacted unless `reveal`),
  `close_session`, `close_all_sessions`, `live_view_url`, `list_profiles`, `ensure_profile`. The
  server closes the sessions it created when stdin closes or on SIGINT / SIGTERM.

## 8. Evaluated and left out (v0.1)

- **Vendor SDKs**: `steel-rs` (a 490 KB generated client on `reqwest 0.12`), the unofficial
  `browserbase 0.1.0` crate: rejected for a few hand-written endpoints.
- **Browser automation**: out of scope by design.
- **Downloads, uploads, recordings, extension upload, captcha endpoints**: later, behind
  capability flags.
- **Plan limits in `Capabilities`**: not modelled; the provider's 402 / 403 is `Error::Plan`.
