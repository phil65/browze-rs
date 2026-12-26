#![cfg(feature = "browserbase")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use browze::providers::browserbase::BrowserbaseProvider;
use browze::{
    Browsers, ClientOptions, Error, ListFilter, LiveViewMode, ProfileRef, ProfileUse, ProviderKind,
    Proxy, SessionOptions, SessionStatus, Viewport,
};
use common::Spec;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const ID: &str = "bb-session-1";
const TOKEN: &str = "SIGNING-KEY-XYZ";

fn session_json(id: &str, status: &str, metadata: Value) -> Value {
    json!({
        "id": id,
        "createdAt": "2026-12-12T10:00:00Z",
        "startedAt": "2026-12-12T10:00:01Z",
        "updatedAt": "2026-12-12T10:00:01Z",
        "expiresAt": "2026-12-12T10:05:00Z",
        "keepAlive": false,
        "projectId": "proj-1",
        "proxyBytes": 0,
        "region": "us-west-2",
        "status": status,
        "userMetadata": metadata,
        "contextId": "ctx-1",
    })
}

fn created_json() -> Value {
    let mut v = session_json(ID, "RUNNING", json!({"browze": "default"}));
    v["connectUrl"] = json!(format!("wss://connect.browserbase.com?signingKey={TOKEN}"));
    v["seleniumRemoteUrl"] = json!("https://connect.browserbase.com/webdriver");
    v["signingKey"] = json!(TOKEN);
    v
}

fn browsers(server: &MockServer) -> Browsers {
    Browsers::open(
        ProviderKind::Browserbase,
        ClientOptions::default()
            .with_base_url(server.uri())
            .with_api_key("bb-key")
            .with_project_id("proj-1"),
    )
    .unwrap()
}

#[test]
fn fixtures_and_bodies_match_the_spec() {
    let spec = Spec::load("browserbase");
    spec.check_response("post", "/v1/sessions", 201, &created_json());
    spec.check_response(
        "get",
        "/v1/sessions",
        200,
        &json!([session_json(ID, "RUNNING", json!({}))]),
    );
    let opts = SessionOptions::default()
        .with_max_duration(Duration::from_secs(900))
        .with_keep_alive(true)
        .with_viewport(Viewport::new(1280, 720))
        .with_region("eu-central-1")
        .with_proxy(Proxy::Managed {
            country: Some("us".into()),
            state: Some("ny".into()),
            city: Some("New York".into()),
        })
        .with_stealth(true)
        .with_record(true)
        .with_profile(ProfileUse::id("ctx-1", true))
        .with_extension("ext-1")
        .with_label("browze", "default");
    let body = BrowserbaseProvider::session_body(&opts, Some("proj-1")).unwrap();
    spec.check_request("post", "/v1/sessions", &body);
    assert_eq!(body["timeout"], 900);
    assert_eq!(body["proxies"][0]["geolocation"]["country"], "US");
    assert_eq!(
        body["browserSettings"]["context"],
        json!({"id": "ctx-1", "persist": true})
    );
    // Never let Browserbase's server-side default turn captcha solving on.
    assert_eq!(body["browserSettings"]["solveCaptchas"], false);

    let custom = SessionOptions::default().with_proxy(Proxy::Custom {
        server: "http://proxy.example:8080".into(),
        username: Some("u".into()),
        password: Some("p".to_string().into()),
    });
    let body = BrowserbaseProvider::session_body(&custom, None).unwrap();
    spec.check_request("post", "/v1/sessions", &body);
    spec.check_request(
        "post",
        "/v1/sessions/{id}",
        &json!({"status": "REQUEST_RELEASE"}),
    );
    spec.check_request("post", "/v1/contexts", &json!({"projectId": "proj-1"}));
}

#[tokio::test]
async fn create_live_view_close() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .and(header("x-bb-api-key", "bb-key"))
        .respond_with(ResponseTemplate::new(201).set_body_json(created_json()))
        .expect(1)
        .mount(&server)
        .await;
    let debug = json!({
        "debuggerFullscreenUrl": format!("https://www.browserbase.com/devtools-fullscreen/inspector.html?wss=connect.browserbase.com/debug/{ID}/devtools/page?token={TOKEN}"),
        "debuggerUrl": "https://www.browserbase.com/devtools/inspector.html",
        "pages": [],
        "wsUrl": format!("wss://connect.browserbase.com/debug/{ID}?token={TOKEN}"),
    });
    Spec::load("browserbase").check_response("get", "/v1/sessions/{id}/debug", 200, &debug);
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}/debug")))
        .respond_with(ResponseTemplate::new(200).set_body_json(debug))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}")))
        .and(body_json(json!({"status": "REQUEST_RELEASE"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(session_json(
            ID,
            "COMPLETED",
            json!({}),
        )))
        .expect(1)
        .mount(&server)
        .await;

    let b = browsers(&server);
    let guard = b.launch(&SessionOptions::default()).await.unwrap();
    assert_eq!(guard.status, SessionStatus::Running);
    assert_eq!(guard.profile_id.as_deref(), Some("ctx-1"));
    assert!(guard.cdp_url().unwrap().contains(TOKEN));
    assert!(
        guard.live_view_url.is_none(),
        "Browserbase needs a separate call"
    );
    let live = guard.live_view(LiveViewMode::Interactive).await.unwrap();
    assert!(live.expose_secret().contains("devtools-fullscreen"));
    assert!(matches!(
        guard.live_view(LiveViewMode::ReadOnly).await,
        Err(Error::Unsupported { .. })
    ));
    for text in [
        format!("{guard:?}"),
        serde_json::to_string(guard.session()).unwrap(),
    ] {
        assert!(!text.contains(TOKEN), "{text}");
    }
    let sent: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(sent["projectId"], "proj-1");
    assert_eq!(sent["timeout"], 300);
    assert_eq!(sent["userMetadata"], json!({"browze": "default"}));
    guard.close().await.unwrap();
}

#[tokio::test]
async fn list_queries_running_and_pending_with_metadata() {
    let server = MockServer::start().await;
    let q = "user_metadata['browze']:'default'";
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .and(query_param("status", "RUNNING"))
        .and(query_param("q", q))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            session_json("a", "RUNNING", json!({"browze": "default"})),
            session_json("x", "RUNNING", json!({"browze": "other"})),
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .and(query_param("status", "PENDING"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([session_json(
                "b",
                "PENDING",
                json!({"browze": "default"})
            ),])),
        )
        .expect(1)
        .mount(&server)
        .await;
    for id in ["a", "b"] {
        Mock::given(method("POST"))
            .and(path(format!("/v1/sessions/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(session_json(
                id,
                "COMPLETED",
                json!({}),
            )))
            .expect(1)
            .mount(&server)
            .await;
    }
    let mut closed = browsers(&server).reap(None).await.unwrap();
    closed.sort();
    assert_eq!(closed, vec!["a", "b"]);
    // Listing statuses.
    let _ = ListFilter::all();
}

#[tokio::test]
async fn list_finds_a_session_that_starts_running_meanwhile() {
    let server = MockServer::start().await;
    // PENDING during the first query, RUNNING from then on.
    let queries = AtomicUsize::new(0);
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .respond_with(move |request: &Request| {
            let status = match queries.fetch_add(1, Ordering::SeqCst) {
                0 => "PENDING",
                _ => "RUNNING",
            };
            let asked = request.url.query_pairs().any(|(_, v)| v == status);
            let sessions = asked.then(|| session_json("a", status, json!({})));
            ResponseTemplate::new(200).set_body_json(Vec::from_iter(sessions))
        })
        .mount(&server)
        .await;
    let sessions = browsers(&server)
        .list_sessions(&ListFilter::active())
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0].status, SessionStatus::Running);
}

#[tokio::test]
async fn contexts_as_profiles() {
    let server = MockServer::start().await;
    let created = json!({"id": "ctx-9", "cipherAlgorithm": "AES-256-CBC", "initializationVectorSize": 16, "publicKey": "pk"});
    Spec::load("browserbase").check_response("post", "/v1/contexts", 201, &created);
    Mock::given(method("POST"))
        .and(path("/v1/contexts"))
        .and(body_json(json!({"projectId": "proj-1", "name": "work"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(created))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/v1/contexts/ctx-9"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let b = browsers(&server);
    let p = b.create_profile(Some("work")).await.unwrap();
    assert_eq!((p.id.as_str(), p.name.as_deref()), ("ctx-9", Some("work")));
    b.delete_profile(&ProfileRef::Id("ctx-9".into()))
        .await
        .unwrap();
    assert!(matches!(
        b.list_profiles().await,
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        b.ensure_profile("work").await,
        Err(Error::Unsupported { .. })
    ));
}

#[tokio::test]
async fn validation_before_requests() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(created_json()))
        .expect(0)
        .mount(&server)
        .await;
    let b = browsers(&server);
    for opts in [
        SessionOptions::default().with_headless(true),
        SessionOptions::default().with_idle_timeout(Duration::from_secs(60)),
        SessionOptions::default().with_start_url("https://example.com"),
        SessionOptions::default().with_profile(ProfileUse::new_from_session()),
    ] {
        assert!(
            matches!(b.launch(&opts).await, Err(Error::Unsupported { .. })),
            "{opts:?}"
        );
    }
    for opts in [
        SessionOptions::default().with_max_duration(Duration::from_secs(30)),
        SessionOptions::default().with_max_duration(Duration::from_secs(30_000)),
        SessionOptions::default()
            .with_extension("a")
            .with_extension("b"),
        SessionOptions::default().with_proxy(Proxy::Managed {
            country: Some("DE".into()),
            state: Some("BY".into()),
            city: None,
        }),
    ] {
        assert!(
            matches!(b.launch(&opts).await, Err(Error::InvalidOption { .. })),
            "{opts:?}"
        );
    }
}

#[test]
fn missing_key_is_a_config_error() {
    let opts = ClientOptions::default().with_base_url("http://127.0.0.1:9");
    assert!(matches!(
        Browsers::open(ProviderKind::Browserbase, opts),
        Err(Error::Config(_))
    ));
}
