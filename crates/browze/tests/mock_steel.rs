#![cfg(feature = "steel")]

mod common;

use std::time::Duration;

use browze::{
    Browsers, ClientOptions, Error, ListFilter, LiveViewMode, ProfileRef, ProfileUse, ProviderKind,
    Proxy, SessionOptions, SessionStatus, Viewport,
};
use common::Spec;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const ID: &str = "5f1c3a6e-0d3e-4b7a-9a43-6a0d3c1e2b11";
const TOKEN: &str = "SECRET-TOKEN-123";

fn session_json(id: &str, status: &str, metadata: Value) -> Value {
    json!({
        "id": id,
        "browserMode": "standard",
        "stealth": {
            "humanizeInteractions": false,
            "skipFingerprintInjection": true,
            "autoCaptchaSolving": false
        },
        "createdAt": "2026-12-12T10:00:00Z",
        "creditsUsed": 0,
        "debugUrl": format!("https://api.steel.dev/v1/sessions/{id}/player?token={TOKEN}"),
        "sessionViewerUrl": format!("https://app.steel.dev/sessions/{id}?token={TOKEN}"),
        "dimensions": {"width": 1280, "height": 720},
        "duration": 0,
        "eventCount": 0,
        "optimizeBandwidth": {},
        "proxyBytesUsed": 0,
        "proxySource": null,
        "signals": [],
        "status": status,
        "timeout": 300000,
        "websocketUrl": format!("wss://connect.steel.dev?sessionId={id}&token={TOKEN}"),
        "metadata": metadata,
    })
}

fn browsers(server: &MockServer) -> Browsers {
    Browsers::open(
        ProviderKind::Steel,
        ClientOptions::default()
            .with_base_url(server.uri())
            .with_api_key("test-key"),
    )
    .unwrap()
}

async fn requests(server: &MockServer, verb: &str, p: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == verb && r.url.path() == p)
        .collect()
}

#[test]
fn fixtures_match_the_spec() {
    let spec = Spec::load("steel");
    let live = session_json(ID, "live", json!({"browze": "default"}));
    spec.check_response("post", "/v1/sessions", 201, &live);
    spec.check_response("get", "/v1/sessions/{id}", 200, &live);
    spec.check_response(
        "get",
        "/v1/sessions",
        200,
        &json!({"sessions": [live], "nextCursor": null}),
    );
}

#[test]
fn request_bodies_match_the_spec() {
    let spec = Spec::load("steel");
    let full = SessionOptions::default()
        .with_max_duration(Duration::from_secs(600))
        .with_idle_timeout(Duration::from_secs(90))
        .with_viewport(Viewport::new(1024, 768))
        .with_headless(true)
        .with_region("eu-central")
        .with_proxy(Proxy::Managed {
            country: Some("de".into()),
            state: None,
            city: Some("berlin".into()),
        })
        .with_solve_captchas(true)
        .with_stealth(true)
        .with_profile(ProfileUse::id("2b5f0c58-8e7a-4f3e-9a0e-0a3b7c2d1e4f", true))
        .with_record(false)
        .with_extension("ext-1")
        .with_label("browze", "default");
    let body = browze::providers::steel::SteelProvider::session_body(&full).unwrap();
    spec.check_request("post", "/v1/sessions", &body);
    assert_eq!(body["timeout"], 600_000);
    assert_eq!(body["inactivityTimeout"], 90_000);
    assert_eq!(body["stealth"], true);
    assert_eq!(body["useProxy"]["geolocation"]["country"], "DE");

    let custom = SessionOptions::default().with_proxy(Proxy::Custom {
        server: "http://proxy.example:8080".into(),
        username: Some("u".into()),
        password: Some("p".to_string().into()),
    });
    let body = browze::providers::steel::SteelProvider::session_body(&custom).unwrap();
    spec.check_request("post", "/v1/sessions", &body);
    assert_eq!(body["proxyUrl"], "http://u:p@proxy.example:8080/");
    // Library default lifetime.
    assert_eq!(body["timeout"], 300_000);
    // Left to Steel, which decides by organization.
    assert!(body.get("stealth").is_none());
}

#[tokio::test]
async fn create_get_close_and_redaction() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .and(header("steel-api-key", "test-key"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(
            ID,
            "live",
            json!({"browze": "default", "team": "a"}),
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let b = browsers(&server);
    let opts = SessionOptions::default()
        .with_label("team", "a")
        .with_viewport(Viewport::new(800, 600));
    let guard = b.launch(&opts).await.unwrap();
    assert_eq!(guard.id, ID);
    assert_eq!(guard.status, SessionStatus::Running);
    assert!(guard.cdp_url().unwrap().contains(TOKEN));
    assert_eq!(guard.labels["team"], "a");
    assert!(guard.expires_at.is_some());

    // The request carried the default label and the library's short default lifetime.
    let sent: Value = requests(&server, "POST", "/v1/sessions").await[0]
        .body_json()
        .unwrap();
    assert_eq!(sent["metadata"], json!({"browze": "default", "team": "a"}));
    assert_eq!(sent["timeout"], 300_000);
    assert_eq!(sent["dimensions"], json!({"width": 800, "height": 600}));
    Spec::load("steel").check_request("post", "/v1/sessions", &sent);

    // Secrets never show up in Debug or in the redacted JSON.
    let debug = format!("{guard:?} {:?}", guard.session());
    assert!(!debug.contains(TOKEN), "{debug}");
    let redacted = serde_json::to_string(guard.session()).unwrap();
    assert!(!redacted.contains(TOKEN), "{redacted}");
    assert!(guard.session().to_json(true).to_string().contains(TOKEN));

    guard.close().await.unwrap();
    guard.close().await.unwrap(); // idempotent: still one release call
    assert!(guard.is_closed());
}

#[tokio::test]
async fn list_filters_and_reap() {
    let server = MockServer::start().await;
    let ours = session_json(ID, "live", json!({"browze": "default"}));
    let theirs = session_json(
        "00000000-0000-4000-8000-000000000002",
        "live",
        json!({"browze": "other"}),
    );
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .and(query_param("status", "live"))
        .and(query_param("metadata[browze]", "default"))
        .respond_with(
            // Server-side filter "forgot" one: the client-side filter must drop it.
            ResponseTemplate::new(200)
                .set_body_json(json!({"sessions": [ours, theirs], "nextCursor": null})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let b = browsers(&server);
    let listed = b
        .list_sessions(&ListFilter::active().with_label("browze", "default"))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let closed = b.reap(None).await.unwrap();
    assert_eq!(closed, vec![ID.to_string()]);
}

#[tokio::test]
async fn list_follows_the_cursor() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .and(query_param("cursorId", "c2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sessions": [session_json("00000000-0000-4000-8000-000000000002", "live", json!({}))],
            "nextCursor": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sessions": [session_json(ID, "live", json!({}))],
            "nextCursor": "c2"
        })))
        .mount(&server)
        .await;
    let all = browsers(&server)
        .list_sessions(&ListFilter::active())
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

/// Without a session (or while one is starting), steel-browser lists one with the status `idle`.
#[tokio::test]
async fn self_hosted_idle_entry_is_not_listed() {
    let server = MockServer::start().await;
    let past = "00000000-0000-4000-8000-000000000002";
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sessions": [session_json(ID, "idle", json!({})), session_json(past, "released", json!({}))]
        })))
        .mount(&server)
        .await;
    let all = browsers(&server)
        .list_sessions(&ListFilter::all())
        .await
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, [past]);
}

#[tokio::test]
async fn read_only_live_view_adds_interactive_false() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    let b = browsers(&server);
    let ro = b.live_view(ID, LiveViewMode::ReadOnly).await.unwrap();
    let ro = ro.expose_secret();
    assert!(
        ro.contains("interactive=false") && ro.contains(TOKEN),
        "{ro}"
    );
    let rw = b.live_view(ID, LiveViewMode::Interactive).await.unwrap();
    assert!(!rw.expose_secret().contains("interactive=false"));
}

#[tokio::test]
async fn released_sessions_map_their_reason() {
    let server = MockServer::start().await;
    let mut timed_out = session_json(ID, "released", json!({}));
    timed_out["releaseReason"] = json!("inactivity_timeout");
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(timed_out))
        .mount(&server)
        .await;
    let s = browsers(&server).get_session(ID).await.unwrap();
    assert_eq!(s.status, SessionStatus::TimedOut);
    assert!(s.expires_at.is_none());
}

#[tokio::test]
async fn unsupported_options_fail_before_any_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    let b = browsers(&server);
    for (opts, what) in [
        (
            SessionOptions::default().with_start_url("https://example.com"),
            "start_url",
        ),
        (
            SessionOptions::default().with_keep_alive(false),
            "keep_alive",
        ),
        (
            SessionOptions::default().with_profile(ProfileUse::name("work", false)),
            "profile by name",
        ),
    ] {
        match b.launch(&opts).await {
            Err(Error::Unsupported { provider, option }) => {
                assert_eq!(provider, ProviderKind::Steel);
                assert!(option.contains(what), "{option}");
            }
            other => panic!("{what}: expected Unsupported, got {other:?}"),
        }
    }
    for opts in [
        SessionOptions::default().with_region("mars-1"),
        SessionOptions::default().with_extra(json!([1, 2])),
        SessionOptions::default().with_max_duration(Duration::ZERO),
    ] {
        assert!(matches!(
            b.launch(&opts).await,
            Err(Error::InvalidOption { .. })
        ));
    }
}

#[tokio::test]
async fn extra_is_merged_last() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    let b = browsers(&server);
    let opts = SessionOptions::default()
        .with_viewport(Viewport::new(800, 600))
        .with_extra(json!({"blockAds": true, "dimensions": {"height": 700}}));
    b.create_session(&opts).await.unwrap();
    let sent: Value = requests(&server, "POST", "/v1/sessions").await[0]
        .body_json()
        .unwrap();
    assert_eq!(sent["blockAds"], true);
    assert_eq!(sent["dimensions"], json!({"width": 800, "height": 700}));
}

#[tokio::test]
async fn profiles() {
    let server = MockServer::start().await;
    let profile = json!({"id": "2b5f0c58-8e7a-4f3e-9a0e-0a3b7c2d1e4f", "createdAt": "2026-12-01T00:00:00Z", "status": "READY"});
    Mock::given(method("GET"))
        .and(path("/v1/profiles"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"count": 1, "profiles": [profile]})),
        )
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/v1/profiles/2b5f0c58-8e7a-4f3e-9a0e-0a3b7c2d1e4f"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let b = browsers(&server);
    let list = b.list_profiles().await.unwrap();
    assert_eq!(list[0].id, "2b5f0c58-8e7a-4f3e-9a0e-0a3b7c2d1e4f");
    b.delete_profile(&ProfileRef::Id(list[0].id.clone()))
        .await
        .unwrap();
    assert!(matches!(
        b.create_profile(Some("x")).await,
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        b.ensure_profile("x").await,
        Err(Error::Unsupported { .. })
    ));
    assert!(matches!(
        b.get_profile(&ProfileRef::Name("x".into())).await,
        Err(Error::Unsupported { .. })
    ));
}

#[tokio::test]
async fn error_mapping() {
    let server = MockServer::start().await;
    for (code, id) in [(401, "a"), (403, "b"), (404, "c"), (422, "d")] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/sessions/{id}")))
            .respond_with(
                ResponseTemplate::new(code).set_body_json(json!({"message": format!("m{code}")})),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "7")
                .set_body_json(json!({"message": "slow down"})),
        )
        .expect(1) // a create is never retried
        .mount(&server)
        .await;
    let b = browsers(&server);
    assert!(matches!(b.get_session("a").await, Err(Error::Auth(m)) if m.contains("m401")));
    assert!(matches!(b.get_session("b").await, Err(Error::Plan(_))));
    assert!(matches!(b.get_session("c").await, Err(Error::NotFound(_))));
    assert!(matches!(
        b.get_session("d").await,
        Err(Error::Api { status: 422, .. })
    ));
    match b.create_session(&SessionOptions::default()).await {
        Err(Error::RateLimited { retry_after, .. }) => {
            assert_eq!(retry_after, Some(Duration::from_secs(7)));
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn reads_are_retried_on_503() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    assert_eq!(browsers(&server).get_session(ID).await.unwrap().id, ID);
}

#[tokio::test]
async fn self_hosted_without_key_sends_no_auth_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    let b = Browsers::open(
        ProviderKind::Steel,
        ClientOptions::default().with_base_url(server.uri()),
    )
    .unwrap();
    b.get_session(ID).await.unwrap();
    let reqs = requests(&server, "GET", &format!("/v1/sessions/{ID}")).await;
    assert!(reqs[0].headers.get("steel-api-key").is_none());
}

#[tokio::test]
async fn dropped_guard_closes_in_the_background() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let b = browsers(&server);
    drop(b.launch(&SessionOptions::default()).await.unwrap());
    // The close runs as a spawned task.
    for _ in 0..50 {
        if !requests(&server, "POST", &format!("/v1/sessions/{ID}/release"))
            .await
            .is_empty()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("dropped guard did not release the session");
}

#[tokio::test]
async fn cancelled_launch_closes_the_session() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(session_json(ID, "live", json!({})))
                .set_delay(Duration::from_millis(500)),
        )
        .mount(&server)
        .await;
    let release = format!("/v1/sessions/{ID}/release");
    Mock::given(method("POST"))
        .and(path(release.clone()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;
    let received = async |p: &str| {
        for _ in 0..500 {
            if !requests(&server, "POST", p).await.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no POST {p}");
    };
    let b = browsers(&server);
    let options = SessionOptions::default();
    tokio::select! {
        _ = b.launch(&options) => {}
        () = received("/v1/sessions") => {}
    }
    received(&release).await;
}

#[tokio::test]
async fn detached_guard_is_left_running() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let b = browsers(&server);
    let session = b
        .launch(&SessionOptions::default())
        .await
        .unwrap()
        .into_session();
    assert_eq!(session.id, ID);
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn cancelled_close_can_be_repeated() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    let release = format!("/v1/sessions/{ID}/release");
    // The first release hangs, the others work.
    Mock::given(method("POST"))
        .and(path(release.clone()))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(release.clone()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;
    let session = browsers(&server)
        .launch(&SessionOptions::default())
        .await
        .unwrap();
    tokio::select! {
        result = session.close() => panic!("the release does not answer: {result:?}"),
        () = async {
            while requests(&server, "POST", &release).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    assert!(!session.is_closed());

    let (first, second) = tokio::join!(session.close(), session.close());
    first.unwrap();
    second.unwrap();
    assert!(session.is_closed());
    assert_eq!(requests(&server, "POST", &release).await.len(), 2);
}

#[tokio::test]
async fn concurrent_closes_report_the_same_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    let session = browsers(&server)
        .launch(&SessionOptions::default())
        .await
        .unwrap();
    let (first, second) = tokio::join!(session.close(), session.close());
    assert!(matches!(first, Err(Error::Api { status: 500, .. })));
    assert!(matches!(second, Err(Error::Api { status: 500, .. })));
    session.detach();
}

#[test]
#[should_panic(expected = "not in the spec")]
fn spec_checker_catches_unknown_request_fields() {
    Spec::load("steel").check_request("post", "/v1/sessions", &json!({"timeOut": 1000}));
}

#[test]
#[should_panic(expected = "missing required")]
fn spec_checker_catches_incomplete_responses() {
    Spec::load("steel").check_response("get", "/v1/sessions/{id}", 200, &json!({"id": ID}));
}

#[tokio::test]
async fn closing_an_ended_session_is_not_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(session_json(ID, "live", json!({}))))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/sessions/{ID}/release")))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"message": "session already released"})),
        )
        .mount(&server)
        .await;
    let mut ended = session_json(ID, "released", json!({}));
    ended["releaseReason"] = json!("timeout");
    Mock::given(method("GET"))
        .and(path(format!("/v1/sessions/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(ended))
        .mount(&server)
        .await;
    let guard = browsers(&server)
        .launch(&SessionOptions::default())
        .await
        .unwrap();
    guard.close().await.unwrap();
    assert!(guard.is_closed());
}

/// A close that failed must not count as done: nothing would try again, or warn.
#[tokio::test]
async fn failed_closes_are_errors() {
    let failed = json!({"success": false, "message": "Failed to release session"});
    for (code, body, status) in [
        (200, failed, "live"),
        // `idle`: a status that this crate doesn't know.
        (500, json!({"message": "boom"}), "idle"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/sessions"))
            .respond_with(ResponseTemplate::new(201).set_body_json(session_json(
                ID,
                "live",
                json!({}),
            )))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/sessions/{ID}/release")))
            .respond_with(ResponseTemplate::new(code).set_body_json(body))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/sessions/{ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(session_json(
                ID,
                status,
                json!({}),
            )))
            .mount(&server)
            .await;
        let browsers = browsers(&server);
        let guard = browsers.launch(&SessionOptions::default()).await.unwrap();
        assert!(matches!(
            browsers.close_session(ID).await,
            Err(Error::Api { .. })
        ));
        assert!(matches!(guard.close().await, Err(Error::Api { .. })));
        assert!(!guard.is_closed());
        guard.detach();
    }
}
