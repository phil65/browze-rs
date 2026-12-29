# Changelog

## Unreleased

## 0.2.4 (2026-12-29)

- MCP server: `close_all_sessions` with both `all` and `labels` is an error. It closed every session of the
  account and ignored the labels.
- MCP server: a session whose close failed or was cancelled stays tracked, so it is closed at the end.
- `proxy_username` and `proxy_password` without a `proxy_server` are an error; they were dropped without a word.
- Local: a proxy URL with a user and a password in it is refused, as separate credentials are. They ended up in the
  browser's command line.

## 0.2.3 (2026-12-26)

- On npm the package is `@phil65/browze-rs` (`browze-rs` is refused there: too similar to another one).
  0.2.2 is the first version there and on crates.io.

## 0.2.2 (2026-12-26)

## 0.2.1 (2026-12-25)

- `SessionGuard::close()`: a close that is cancelled (`asyncio.wait_for`, for example) no longer
  counts as done, so closing again or dropping the session still releases it. A second `close()` that runs
  at the same time waits for the first one, and tries again itself if that fails.
- `launch()` of a hosted session: when it is cancelled while the provider starts the browser, the session is
  closed as soon as the provider has answered, instead of running until its timeout. This needs the process
  (in Rust: the Tokio runtime) to run until then: after a script that ends before, the session still runs until
  its timeout.
- MCP server: on Ctrl-C / SIGTERM it waits for running `create_session` calls (up to 30 seconds) and
  closes their sessions too.
- `browze session close ID...` tries every id, reports the result for each, and exits with 1 at the end if one
  could not be closed. A session that the provider reports as ended is "already gone" and not an error; an
  id that it doesn't know stays one.
- Browserbase: `list_sessions`, `reap` and `close_all` no longer miss a session that starts running while
  they list the sessions.
- Local: launching a profile that was used before returns the CDP URL of the new browser, not of the
  previous one, and a throw-away copy no longer that of the browser using the profile.
- Local: launches that run at the same time no longer share a persistent profile: the second one fails
  with "in use", as documented. If the first one is being closed or was cancelled, the second one waits until
  its browser has stopped.
- Local: closing or dropping a session keeps the cookies of its last 30 seconds in a persistent profile
  (Linux and macOS), also if a wrapper script starts the browser.
- MCP server: unknown arguments are an error. A misspelled or misplaced option was ignored before.
- Python, TypeScript: an unknown key in `proxy` is an error. JavaScript: also unknown options of `open()`,
  `launch()`, `createSession()`, `validate()` and `listSessions()`.
- Local: a browser that crashed or was closed by the user no longer keeps its profile "in use".
- `browze session new` with the local browser ends when the browser has ended: with exit code 0 after
  `--max-duration`, else with 1.
- MCP server: `keep` with the local provider is an error, as local browsers always stop with the server.
- The `browze` command of the Python package ends on Ctrl-C while a request runs.
- Steel: percent signs in proxy user names and passwords are kept. Pass them as they are, not encoded.
- A close that failed no longer counts as done if Steel answers `success: false`, or if the session has a
  status browze doesn't know.
- `browze`: output into a closed pipe (`| head -1`) no longer panics, and `session new` keeps its session
  then.
- Node: a viewport size or list limit that is negative, too large or not a whole number is an error.

## 0.2.0 (2026-12-23)

- Steel: the `stealth` option (hosted Steel only; left out, Steel turns it on for verified organizations).
- Kernel: sessions are listed with page tokens, as Kernel deprecated `offset`.
- Local: a throw-away copy of a profile that is in use no longer fails when the browser deletes a
  file while it is copied.
- Updated dependencies (`rmcp` 3.17, `napi` 3.18, `tokio` 1.55).

## 0.1.0 (2026-12-18)

- Renamed from the working name `browserharbor` to `browze` before the first release: crates
  `browze` / `browze-cli`, the `browze` command, `browze-rs` on PyPI and npm (`browze_rs` in
  Python), repository `phil65/browze-rs`.
- Core: `Browsers` / `SessionGuard` / `BrowserProvider` with the `local` (Chromium, Lightpanda),
  `steel` (cloud and self-hosted), `browserbase` and `kernel` providers; session options validated
  against static capabilities before any request; redacted CDP / live-view URLs; labels, `reap`,
  `close_all`; profiles.
- CLI and stdio MCP server (`browze`).
- Python bindings (`browze-rs` on PyPI, `async with`) and TypeScript / Bun / Node bindings
  (`browze-rs` on npm, `await using`).
