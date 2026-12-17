# Rust

[Install it](installation.md). The example also needs `chromiumoxide`, `futures` and `tokio`.

--8<-- "README.md:rust"

Dropping a `SessionGuard` closes the session in the background, which needs a running Tokio runtime;
`detach()` keeps it running.

| Feature | |
|---|---|
| `local`, `steel`, `browserbase`, `kernel` | the providers, all on by default |
| `schema` | `schemars::JsonSchema` for the models |

Another provider can be added from outside: implement `BrowserProvider` returning
`ProviderKind::External`, build its capabilities starting from `Capabilities::default()`,
construct sessions with `Session::new(ProviderKind::External, id, status)` (storing any CDP
credentials in `SecretString`), and pass the provider to `Browsers::from_provider`.
Registering a Rust provider does not add it to the built-in CLI provider list.

The full API reference is [here](https://phil65.github.io/browze-rs/rust/browze/).
