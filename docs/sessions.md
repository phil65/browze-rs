# Sessions

## Options

Every option is optional. One that the provider does not have fails with `Unsupported` before anything is
started; [the table of providers](providers.md) shows which has what.

| Python | TypeScript | Command line | |
|---|---|---|---|
| `max_duration` | `maxDuration` | `--max-duration` | seconds until the provider ends the session, whatever happens; default 300 on Steel and Browserbase |
| `idle_timeout` | `idleTimeout` | `--idle-timeout` | end it after this many seconds without activity |
| `keep_alive` | `keepAlive` | `--keep-alive` | keep it when the CDP client disconnects |
| `viewport` | `viewport` | `--viewport` | `(1280, 720)`, `{ width, height }`, `1280x720` |
| `headless` | `headless` | `--headless` | |
| `region` | `region` | `--region` | |
| `proxy` | `proxy` | `--managed-proxy`, `--proxy-country`, `--proxy-server`, `--no-proxy`, ... | see below |
| `stealth` | `stealth` | `--stealth` | left out by default (Steel then turns it on for verified organizations) |
| `solve_captchas` | `solveCaptchas` | `--solve-captchas` | never on by default |
| `profile`, `profile_id` | `profile`, `profileId` | `--profile`, `--profile-id` | load a [profile](#profiles) |
| `persist_profile` | `persistProfile` | `--persist-profile` | save the state to the profile |
| `record` | `record` | `--record` | |
| `extension_ids` | `extensionIds` | `--extension` | browser extensions stored at the provider |
| `labels` | `labels` | `--label` | key and value, to find the session again |
| `start_url` | `startUrl` | `--start-url` | |
| `extra` | `extra` | `--extra` | JSON object merged into the request, for what only this provider has; not checked |

In Python and TypeScript, `proxy` is one of

- `{"type": "managed", "country": "DE"}`: a proxy of the provider, also with `state` and `city`,
- `{"type": "custom", "server": "http://host:port"}`: your own, also with `username` and `password`,
- `{"type": "off"}`: no proxy.

## Cleaning up

A hosted browser costs money while it runs, so there are several nets:

1. A session from `launch()` is closed at the end of `async with` / `await using`, or with `close()`. If you
   lose the object, that closes it too, with a warning.
2. Steel and Browserbase end it after `max_duration`, which is 5 minutes if you don't set it. Kernel has no such limit,
   only `idle_timeout`.
3. Every session has the label `browze=default`, or `browze=` the client id you chose. `reap()` (command
   line: `browze session close-all`) closes the active sessions with that label, for example those left over
   from a crash. Give each application its own client id.
4. `close_all()` (`browze session close-all --all`) closes every active session of the account, also those that
   others started.

## Profiles

A profile keeps cookies, logins and storage between sessions. Local profiles and those of Kernel have
names:

```python
browsers = bz.open("local")
await browsers.ensure_profile("work")
async with browsers.launch(profile="work", persist_profile=True) as session:
    ...
```

Without `persist_profile`, the profile is loaded, but changes to it are thrown away. Profiles of
Steel and Browserbase have only an id (`profile_id`). On Steel, a profile is created from a session: use
`persist_profile` without a profile.

## Errors

| Rust (`Error::`) | Python | `kind` | |
|---|---|---|---|
| `Unsupported` | `UnsupportedError` | `unsupported` | the provider does not have this option |
| `InvalidOption` | `InvalidOptionError` | `invalid_option` | the value is out of range or malformed |
| `Config` | `ConfigError` | `config` | no API key, for example |
| `Auth` | `AuthError` | `auth` | the API key was refused |
| `Plan` | `PlanError` | `plan` | your plan or permissions don't allow it |
| `RateLimited` | `RateLimitError` | `rate_limited` | |
| `NotFound` | `NotFoundError` | `not_found` | no such session or profile |
| `Api` | `ApiError` | `api` | any other error from the provider |
| `Launch` | `LaunchError` | `launch` | the local browser did not start |
| `Http`, `Decode`, `Io` | `BrowzeError` | `http`, `decode`, `io` | connection, unexpected answer, files |

The first two come before any request. In Python, all derive from `BrowzeError`. In TypeScript, the
message begins with the kind: `[unsupported] stealth is not supported by local`. The command line and the
MCP server name it in their JSON.
