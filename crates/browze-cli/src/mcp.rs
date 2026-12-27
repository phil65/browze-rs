//! Stdio MCP server: session management tools for agents.
//!
//! Sessions created through `create_session` are closed when the server stops (stdin EOF or a
//! signal), unless they were created with `keep: true`. `get_session` / `list_sessions` redact
//! the CDP and live-view URLs unless `reveal` is set; `create_session` returns them, since
//! handing the CDP URL to a browser-automation tool is its purpose.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use browze::{Browsers, Error, ExposeSecret, ListFilter, LiveViewMode, ProviderKind, SessionGuard};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig, Tool};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock};

use crate::options::{SessionArgs, parse_labels};

/// How long the shutdown waits for sessions that are being started.
const LAUNCH_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CreateSessionParam {
    /// Session options; unset = provider default. Unsupported options fail before anything is
    /// started.
    pub options: SessionArgs,
    /// Keep the session running after this MCP server stops (default: close it). Not for the
    /// local provider, whose browsers always stop with the server.
    pub keep: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionIdParam {
    pub id: String,
    /// Include the CDP and live-view URLs (they contain access tokens).
    #[serde(default)]
    pub reveal: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ListSessionsParam {
    /// Include stopped sessions.
    pub all: bool,
    /// Only sessions with these labels ("key=value").
    pub labels: Vec<String>,
    pub limit: Option<usize>,
    /// Include the CDP and live-view URLs (they contain access tokens).
    pub reveal: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseSessionParam {
    pub id: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CloseAllParam {
    /// Close sessions with these labels ("key=value"). Default: the sessions this client
    /// started (its own label).
    pub labels: Vec<String>,
    /// Close every active session of the account, whoever started it.
    pub all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveViewParam {
    pub id: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileNameParam {
    pub name: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct EmptyParam {}

#[derive(Clone)]
pub struct BrowzeMcp {
    browsers: Browsers,
    owned: Arc<Mutex<HashMap<String, Arc<SessionGuard>>>>,
    /// Read-locked by each running `create_session` until its session is in `owned`.
    launching: Arc<RwLock<()>>,
    tool_router: ToolRouter<Self>,
}

fn err(e: browze::Error) -> McpError {
    let data = Some(json!({"kind": e.kind()}));
    match e {
        browze::Error::Unsupported { .. }
        | browze::Error::InvalidOption { .. }
        | browze::Error::NotFound(_) => McpError::invalid_params(e.to_string(), data),
        other => McpError::internal_error(other.to_string(), data),
    }
}

fn text(value: &Value) -> Result<String, McpError> {
    serde_json::to_string_pretty(value)
        .map_err(|e| McpError::internal_error(format!("serialization error: {e}"), None))
}

impl BrowzeMcp {
    pub fn new(browsers: Browsers) -> Self {
        Self {
            browsers,
            owned: Arc::new(Mutex::new(HashMap::new())),
            launching: Arc::new(RwLock::new(())),
            tool_router: Self::tool_router(),
        }
    }

    pub fn registered_tools(&self) -> Vec<Tool> {
        self.tool_router.list_all()
    }

    /// Close the sessions this server created (and did not keep), also those that are being
    /// started. Returns their ids.
    pub async fn close_owned(&self) -> Vec<String> {
        let no_launches = tokio::time::timeout(LAUNCH_GRACE, self.launching.write()).await;
        if no_launches.is_err() {
            tracing::warn!("a session is still being started; it is not closed");
        }
        let guards: Vec<Arc<SessionGuard>> =
            self.owned.lock().await.drain().map(|(_, g)| g).collect();
        let mut closed = Vec::new();
        for guard in guards {
            match guard.close().await {
                Ok(()) => closed.push(guard.id.clone()),
                Err(e) => tracing::warn!(id = %guard.id, error = %e, "cannot close session"),
            }
        }
        closed
    }
}

#[tool_router]
impl BrowzeMcp {
    /// Show the provider this server uses and its capability flags.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    pub async fn capabilities(
        &self,
        Parameters(_): Parameters<EmptyParam>,
    ) -> Result<String, McpError> {
        text(&json!({
            "provider": self.browsers.kind(),
            "client_label": self.browsers.default_labels(),
            "capabilities": self.browsers.capabilities(),
        }))
    }

    /// Start a browser session. Returns its id, the CDP websocket URL (connect Playwright,
    /// Puppeteer or chromiumoxide to it) and the live-view URL. Both URLs contain access tokens:
    /// do not log or share them. The session is closed when this server stops unless `keep`.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = false,
        open_world_hint = true
    ))]
    pub async fn create_session(
        &self,
        Parameters(p): Parameters<CreateSessionParam>,
    ) -> Result<String, McpError> {
        let opts = p.options.to_options().map_err(err)?;
        if p.keep && self.browsers.kind() == ProviderKind::Local {
            return Err(err(Error::unsupported(ProviderKind::Local, "keep")));
        }
        let _launching = self.launching.read().await;
        let guard = self.browsers.launch(&opts).await.map_err(err)?;
        let out = guard.session().to_json(true);
        if p.keep {
            guard.detach();
        } else {
            self.owned
                .lock()
                .await
                .insert(guard.id.clone(), Arc::new(guard));
        }
        text(&out)
    }

    /// Get one session (URLs redacted unless `reveal`).
    #[tool(annotations(read_only_hint = true, open_world_hint = true))]
    pub async fn get_session(
        &self,
        Parameters(p): Parameters<SessionIdParam>,
    ) -> Result<String, McpError> {
        let session = self.browsers.get_session(&p.id).await.map_err(err)?;
        text(&session.to_json(p.reveal))
    }

    /// List sessions (active ones unless `all`; URLs redacted unless `reveal`).
    #[tool(annotations(read_only_hint = true, open_world_hint = true))]
    pub async fn list_sessions(
        &self,
        Parameters(p): Parameters<ListSessionsParam>,
    ) -> Result<String, McpError> {
        let mut filter = if p.all {
            ListFilter::all()
        } else {
            ListFilter::active()
        };
        filter.labels = parse_labels(&p.labels).map_err(err)?;
        filter.limit = p.limit;
        let sessions = self.browsers.list_sessions(&filter).await.map_err(err)?;
        text(&Value::Array(
            sessions.iter().map(|s| s.to_json(p.reveal)).collect(),
        ))
    }

    /// Close (stop) a session.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    pub async fn close_session(
        &self,
        Parameters(p): Parameters<CloseSessionParam>,
    ) -> Result<String, McpError> {
        let owned = self.owned.lock().await.get(&p.id).cloned();
        match owned {
            Some(guard) => {
                guard.close().await.map_err(err)?;
                let mut map = self.owned.lock().await;
                if map.get(&p.id).is_some_and(|g| Arc::ptr_eq(g, &guard)) {
                    map.remove(&p.id);
                }
            }
            None => self.browsers.close_session(&p.id).await.map_err(err)?,
        }
        text(&json!({"closed": p.id}))
    }

    /// Close active sessions: by default the ones this client started (its label); with
    /// `labels` the matching ones; with `all` every active session of the account.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    pub async fn close_all_sessions(
        &self,
        Parameters(p): Parameters<CloseAllParam>,
    ) -> Result<String, McpError> {
        if p.all && !p.labels.is_empty() {
            return Err(err(Error::invalid("all", "cannot be combined with labels")));
        }
        let closed = if p.all {
            self.browsers.close_all().await
        } else {
            let labels: BTreeMap<String, String> = parse_labels(&p.labels).map_err(err)?;
            self.browsers.reap(Some(&labels)).await
        }
        .map_err(err)?;
        let mut owned = self.owned.lock().await;
        for id in &closed {
            if let Some(guard) = owned.remove(id) {
                guard.detach();
            }
        }
        text(&json!({"closed": closed}))
    }

    /// A live-view URL (watch or take over the browser). Contains an access token.
    #[tool(annotations(read_only_hint = true, open_world_hint = true))]
    pub async fn live_view_url(
        &self,
        Parameters(p): Parameters<LiveViewParam>,
    ) -> Result<String, McpError> {
        let mode = if p.read_only {
            LiveViewMode::ReadOnly
        } else {
            LiveViewMode::Interactive
        };
        let url = self.browsers.live_view(&p.id, mode).await.map_err(err)?;
        text(&json!({"live_view_url": url.expose_secret()}))
    }

    /// List stored profiles.
    #[tool(annotations(read_only_hint = true, open_world_hint = true))]
    pub async fn list_profiles(
        &self,
        Parameters(_): Parameters<EmptyParam>,
    ) -> Result<String, McpError> {
        let profiles = self.browsers.list_profiles().await.map_err(err)?;
        text(&serde_json::to_value(profiles).unwrap_or(Value::Null))
    }

    /// Get the profile called `name`, creating it if missing (providers with named profiles).
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    pub async fn ensure_profile(
        &self,
        Parameters(p): Parameters<ProfileNameParam>,
    ) -> Result<String, McpError> {
        let profile = self.browsers.ensure_profile(&p.name).await.map_err(err)?;
        text(&serde_json::to_value(profile).unwrap_or(Value::Null))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BrowzeMcp {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(browze::NAME, env!("CARGO_PKG_VERSION")));
        info.instructions = Some(format!(
            "Browser session management on {}: create_session returns a CDP websocket URL for a \
             browser-automation tool and a live-view URL for a human. Sessions cost money while \
             they run: close them when done (they are closed when this server stops unless kept).",
            self.browsers.kind()
        ));
        info
    }
}

/// Serve on stdio until EOF or a signal, then close the sessions this server created.
pub async fn serve_stdio(
    browsers: Browsers,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut shutdown = crate::ShutdownSignal::new();
    let handler = BrowzeMcp::new(browsers);
    let cleanup = handler.clone();
    let service = handler.serve(rmcp::transport::stdio()).await?;
    let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = tokio::select! {
        r = service.waiting() => r.map(|_| ()).map_err(Into::into),
        () = shutdown.recv() => Ok(()),
    };
    let closed = cleanup.close_owned().await;
    if !closed.is_empty() {
        tracing::info!(
            count = closed.len(),
            "closed sessions created by this MCP server"
        );
    }
    result
}
