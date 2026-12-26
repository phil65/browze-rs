# `browze`: Implementation Plan

Phased milestones (see [SPEC.md](SPEC.md)). The provider survey and the order below come from the
research report of 2026-12-12 (`~/dev/oss/reviews/2026-12-12-browser-providers.md`, not in this
repo). Each phase ends green on:

- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `uv run pytest -q` (Python) and `bun test` (Bun)

---

## Phase 0: Workspace bootstrap

- [x] git repo, MIT `LICENSE`, `.gitignore`, `AGENTS.md` with the `## Specs` table.
- [x] Root `Cargo.toml` (`edition = "2024"`, `resolver = "3"`, `rust-version = "1.95"`), members
      `browze`, `browze-cli`, `browze-py`, `browze-napi`.
- [x] CI (fmt, clippy, tests, feature matrix, local browser, self-hosted Steel, bindings), release
      workflows (crates.io, PyPI, npm, CLI binaries; copied from githarbor-rs) and the weekly
      spec drift check.

---

## Phase 1 (v0.1): core, `local`, `steel`, `browserbase`, `kernel`, bindings, CLI

- [x] `model`: `ProviderKind`, `Capabilities`, `SessionOptions` (+ `extra`), `Viewport`, `Proxy`,
      `ProfileRef` / `ProfileUse`, `SessionStatus`, `Session` (redacting `Debug` / `Serialize`,
      `to_json(reveal)`), `Profile`, `ListFilter`, `LiveViewMode`, `ClientOptions`,
      `LocalOptions`.
- [x] `error`: `Unsupported`, `InvalidOption`, `Config`, `Auth`, `Plan`, `RateLimited`, `NotFound`,
      `Api`, `Launch`, `Http`, `Decode`, `Io`.
- [x] `provider`: `BrowserProvider` trait, `validate_common` (every option backed by a capability,
      checked before any request).
- [x] `browsers`: `Browsers` (open / open_auto / from_provider, launch, list, close, close_all,
      reap, profiles, ensure_profile, request_json), `SessionGuard` (close, detach, drop warning +
      fallback close).
- [x] Shared HTTP layer: auth header, env keys only for default hosts, GET-only retries, status →
      error mapping.
- [x] `local`: Chromium via `--remote-debugging-port=0` + `DevToolsActivePort`, own process group,
      graceful stop (SIGTERM, then SIGKILL), Unix exit watchdog, `max_duration` timer, profiles as
      user-data-dirs (persist or throw-away copy), Lightpanda engine.
- [x] `steel`: sessions, list with metadata filter and cursor, release, read-only live view via
      `interactive=false`, profiles (list / get / delete), self-hosted `steel-browser`.
- [x] `browserbase`: sessions, list (RUNNING + PENDING, `q` metadata query), `REQUEST_RELEASE`,
      live view via `/debug`, contexts as profiles; `solveCaptchas` always sent (`false` unless
      asked).
- [x] `kernel`: browsers, list with tags, delete, `live_view` with read / control scope,
      profiles by id or name.
- [x] Tests: wiremock suites per provider checked against the vendored, trimmed specs; real local
      Chromium (launch, CDP connect, close, nothing left; drop; provider drop; max_duration;
      profiles; browser dies with a SIGKILLed owner); self-hosted Steel in Docker.
- [x] CLI (`session new/get/list/close/close-all/live-view`, `profile …`, `providers`,
      `capabilities`, `completions`) and stdio MCP server (closes its sessions on exit).
- [x] Python bindings (`async with`, `ResourceWarning` on leaks, typed stubs, only the
      `browze` command) and TypeScript bindings (`await using`, typed objects).
- [ ] Windows: kill the local browser on hard process exit too (Job object with
      `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). Today it is stopped on close, drop and normal exit
      only; nothing is tested on Windows yet.
- [ ] Lightpanda engine: implemented (`lightpanda serve --host 127.0.0.1 --port N`), not tested
      against a real binary yet.
- [ ] Opt-in live smoke tests per hosted provider (`#[ignore]`, env keys, free tiers), once the
      owner decides which accounts to use.
- [ ] Publish (after the owner picks the final name): crates.io `browze` +
      `browze-cli`, PyPI `browze-rs`, npm `@phil65/browze-rs`.

**Exit:** all of the above green locally; CI unverified until the repo exists on GitHub.

---

## Phase 2: `browze-server`, a session broker

A new crate `crates/browze-server`, modelled on `docler-rs/crates/docler-server` (axum),
that holds the provider keys and hands sessions to clients that must not see the keys (agents in
sandboxes, CI jobs, other machines).

- **Routes**: `POST /v1/sessions` (body: `SessionOptions` JSON, optional `provider`), `GET
  /v1/sessions`, `GET /v1/sessions/{id}`, `DELETE /v1/sessions/{id}`, `GET
  /v1/sessions/{id}/live-view`, `GET /v1/providers`, `/health`, `/ready`.
- **Security** (as docler-server): refuses a non-loopback bind without a token
  (`check_bind`), bearer auth guard (constant-time compare, `/health` and `/ready` open), CORS
  allow-list, request size / concurrency / timeout limits, graceful shutdown on SIGTERM.
- **Budgets**: per token: max concurrent sessions, max lifetime per session (clamped into
  `max_duration` / `idle_timeout`), max session-minutes per day; refused with 429 before
  `launch`.
- **Leases and the reaper**: every session gets a lease label (`browze-lease=<id>`) and the
  server's client label; a background task lists the server's sessions every N seconds and closes
  expired leases and orphans (sessions with the server's label but no lease, e.g. after a
  restart). On shutdown it closes every leased session unless configured to keep them.
- **No core changes needed**: the server uses `Browsers` (`Clone + Send + Sync`, one per
  provider), `SessionOptions: Deserialize` (seconds-based JSON), `Browsers::validate`,
  `Session::to_json(reveal)` (reveal only to the leaseholder), `Error::kind()` for the HTTP status
  mapping, `Browsers::reap(labels)` / `list_sessions` with label filters for the reaper, and
  `ClientOptions::client_id` for the server's own label.
- Later, a `remote` provider in the core (new feature, no change to existing code) can speak to the
  broker, so the bindings and the CLI use it like any other provider.

---

## Phase 3: providers `browser-use`, `hyperbrowser`, `anchor`

All three have OpenAPI specs and interactive live views (add their rows to the Specs table).

- [ ] **Browser Use Cloud** (`POST /api/v4/browsers`, `X-Browser-Use-API-Key`): very popular, but
      billing traps (bills until stopped, closing CDP does not stop it, no idle timeout, default
      60 min) and fast API churn (v2 → v3 → v4). `PATCH {"action":"stop"}` to close.
- [ ] **Hyperbrowser** (`POST /api/session`, `x-api-key`): `timeoutMinutes`, `extend-session`
      (first provider with `extend: true`), `viewOnlyLiveView`; free tier has 1 concurrent browser.
- [ ] **Anchor** (`POST /v1/sessions`, `anchor-api-key`): responses wrapped in `data`, profiles by
      name only, `DELETE /v1/sessions/all`, lowercase country codes.

## Phase 4: providers `notte`, `browserless`, `cloudflare`

- [ ] **Notte**: OpenAPI spec, cheap, fast versioning (`1.10.34`), `viewer_url` from the status call.
- [ ] **Browserless**: token in the query (redact), `stop` URL in the create response, no list
      endpoint (`list_sessions: false`; reap impossible), live URL by `POST /browser/{id}/live`,
      SSPL self-host image for tests.
- [ ] **Cloudflare Browser Run**: CDP and a good live view, but no profiles, proxies or captcha;
      `keep_alive` 10–1200 s; the `browser-rendering` → `browser-run` rename is still visible in
      its spec.

## Later / maybe

- [ ] **AWS Bedrock AgentCore Browser**: SigV4 (`aws-sigv4` or a hand-written signer), live view,
      profiles, S3 recordings.
- [ ] A generic **`direct`** provider for "just a wss URL" services (Lightpanda cloud, Bright
      Data, Browserless direct): create = format a URL, no list or close.
- [ ] Optional extras behind capability flags: recordings, downloads / uploads, extensions upload,
      Web Bot Auth as a portable option.

**Excluded**: Airtop (API gone, NXDOMAIN), TinyFish (no list, no live view), Bright Data and
Lightpanda cloud as session providers (direct connect URLs only; see `direct`).
