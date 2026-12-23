#![cfg(feature = "kernel")]

mod common;

use std::time::Duration;

use browze::providers::kernel::KernelProvider;
use browze::{
    Browsers, ClientOptions, Error, ListFilter, LiveViewMode, ProfileRef, ProfileUse, ProviderKind,
    Proxy, SessionOptions, SessionStatus, Viewport,
};
use common::Spec;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ID: &str = "kb-123";
const TOKEN: &str = "JWT-SECRET-456";

fn browser_json(id: &str, tags: Value) -> Value {
    json!({
        "session_id": id,
        "created_at": "2026-12-12T10:00:00Z",
        "cdp_ws_url": format!("wss://proxy.onkernel.com:8443/browser/cdp?jwt={TOKEN}"),
        "webdriver_ws_url": format!("wss://proxy.onkernel.com:8443/browser/webdriver?jwt={TOKEN}"),
        "browser_live_view_url": format!("https://proxy.onkernel.com:8443/browser/live?jwt={TOKEN}"),
        "region": "us-east",
        "stealth": false,
        "captcha_solver": {"enabled": false},
        "headless": false,
        "memory": "4GiB",
        "timeout_seconds": 60,
        "tags": tags,
        "profile": {"id": "prof-1", "name": "work", "created_at": "2026-12-01T00:00:00Z"},
    })
}

fn browsers(server: &MockServer) -> Browsers {
    Browsers::open(
        ProviderKind::Kernel,
        ClientOptions::default()
            .with_base_url(server.uri())
            .with_api_key("k-key"),
    )
    .unwrap()
}

#[test]
fn fixtures_and_bodies_match_the_spec() {
    let spec = Spec::load("kernel");
    let b = browser_json(ID, json!({"browze": "default"}));
    spec.check_response("post", "/browsers", 200, &b);
    spec.check_response("get", "/browsers", 200, &json!([b]));
    let opts = SessionOptions::default()
        .with_idle_timeout(Duration::from_secs(120))
        .with_headless(false)
        .with_viewport(Viewport::new(1920, 1080))
        .with_region("eu-west")
        .with_stealth(true)
        .with_profile(ProfileUse::name("work", true))
        .with_record(true)
        .with_extension("ext-1")
        .with_start_url("https://example.com")
        .with_label("browze", "default");
    let body = KernelProvider::session_body(&opts).unwrap();
    spec.check_request("post", "/browsers", &body);
    assert_eq!(body["timeout_seconds"], 120);
    assert_eq!(body["challenge_handling"], json!({"enabled": true}));
    assert_eq!(body["proxy"], json!({"mode": "auto"}));
    assert_eq!(
        body["profile"],
        json!({"name": "work", "save_changes": true})
    );
    assert_eq!(body["tags"], json!({"browze": "default"}));

    let off = SessionOptions::default()
        .with_proxy(Proxy::Off)
        .with_solve_captchas(false)
        .with_profile(ProfileUse::id("prof-1", false));
    let body = KernelProvider::session_body(&off).unwrap();
    spec.check_request("post", "/browsers", &body);
    assert_eq!(body["proxy"], json!({"mode": "direct"}));
    assert!(
        body.get("timeout_seconds").is_none(),
        "Kernel keeps its own 60 s default"
    );
    spec.check_request(
        "post",
        "/browsers/{id_or_name}/live_view",
        &json!({"scope": "read"}),
    );
    spec.check_request("post", "/profiles", &json!({"name": "work"}));
}

#[tokio::test]
async fn sessions_are_paged_by_token() {
    let server = MockServer::start().await;
    let page =
        |id: &str| ResponseTemplate::new(200).set_body_json(json!([browser_json(id, json!({}))]));
    // A short page is not the last one while there is a token.
    Mock::given(method("GET"))
        .and(path("/browsers"))
        .and(query_param_is_missing("page_token"))
        .and(query_param_is_missing("offset"))
        .respond_with(page("one").insert_header("X-Next-Page-Token", "t+2/="))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/browsers"))
        .and(query_param("page_token", "t+2/="))
        .respond_with(page("two"))
        .expect(1)
        .mount(&server)
        .await;
    let listed = browsers(&server)
        .list_sessions(&ListFilter::active())
        .await
        .unwrap();
    let ids: Vec<_> = listed.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["one", "two"]);
}

#[tokio::test]
async fn create_list_live_view_close() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/browsers"))
        .and(header("authorization", "Bearer k-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(browser_json(ID, json!({"browze": "default"}))),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/browsers"))
        .and(query_param("status", "active"))
        .and(query_param("tags[browze]", "default"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([browser_json(ID, json!({"browze": "default"}))])),
        )
        .mount(&server)
        .await;
    let live =
        json!({"url": format!("https://live.onkernel.com/{ID}?jwt={TOKEN}"), "scope": "read"});
    Spec::load("kernel").check_response("post", "/browsers/{id_or_name}/live_view", 200, &live);
    Mock::given(method("POST"))
        .and(path(format!("/browsers/{ID}/live_view")))
        .and(body_json(json!({"scope": "read"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(live))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("/browsers/{ID}")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    let b = browsers(&server);
    let guard = b.launch(&SessionOptions::default()).await.unwrap();
    assert_eq!(guard.status, SessionStatus::Running);
    assert_eq!(guard.profile_id.as_deref(), Some("prof-1"));
    assert!(guard.live_view_url().unwrap().contains(TOKEN));
    let text = format!(
        "{guard:?} {}",
        serde_json::to_string(guard.session()).unwrap()
    );
    assert!(!text.contains(TOKEN), "{text}");

    let listed = b
        .list_sessions(&ListFilter::active().with_label("browze", "default"))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let ro = b.live_view(ID, LiveViewMode::ReadOnly).await.unwrap();
    assert!(ro.expose_secret().contains(ID));
    guard.close().await.unwrap();
}

#[tokio::test]
async fn deleted_browsers_are_stopped() {
    let server = MockServer::start().await;
    let mut deleted = browser_json(ID, json!({}));
    deleted["deleted_at"] = json!("2026-12-12T10:10:00Z");
    Mock::given(method("GET"))
        .and(path(format!("/browsers/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(deleted))
        .mount(&server)
        .await;
    let s = browsers(&server).get_session(ID).await.unwrap();
    assert_eq!(s.status, SessionStatus::Stopped);
}

#[tokio::test]
async fn ensure_profile_gets_or_creates_by_name() {
    let server = MockServer::start().await;
    let profile = json!({"id": "prof-2", "name": "fresh", "created_at": "2026-12-12T00:00:00Z"});
    Spec::load("kernel").check_response("post", "/profiles", 201, &profile);
    Mock::given(method("GET"))
        .and(path("/profiles/fresh"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"code": "not_found", "message": "no such profile"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/profiles"))
        .and(body_json(json!({"name": "fresh"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(profile.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/profiles/known"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"id": "prof-1", "name": "known", "created_at": "2026-12-01T00:00:00Z"}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/profiles"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([profile])))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/profiles/fresh"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let b = browsers(&server);
    assert_eq!(b.ensure_profile("fresh").await.unwrap().id, "prof-2");
    assert_eq!(b.ensure_profile("known").await.unwrap().id, "prof-1");
    assert_eq!(b.list_profiles().await.unwrap().len(), 1);
    b.delete_profile(&ProfileRef::Name("fresh".into()))
        .await
        .unwrap();
}

#[tokio::test]
async fn validation_before_requests() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(browser_json(ID, json!({}))))
        .expect(0)
        .mount(&server)
        .await;
    let b = browsers(&server);
    for opts in [
        SessionOptions::default().with_max_duration(Duration::from_secs(300)),
        SessionOptions::default().with_proxy(Proxy::Managed {
            country: Some("US".into()),
            state: None,
            city: None,
        }),
        SessionOptions::default().with_proxy(Proxy::Custom {
            server: "http://p:1".into(),
            username: None,
            password: None,
        }),
        SessionOptions::default().with_keep_alive(false),
        SessionOptions::default().with_profile(ProfileUse::new_from_session()),
    ] {
        assert!(
            matches!(b.launch(&opts).await, Err(Error::Unsupported { .. })),
            "{opts:?}"
        );
    }
    for opts in [
        SessionOptions::default().with_idle_timeout(Duration::from_secs(5)),
        SessionOptions::default()
            .with_stealth(true)
            .with_solve_captchas(false),
    ] {
        assert!(
            matches!(b.launch(&opts).await, Err(Error::InvalidOption { .. })),
            "{opts:?}"
        );
    }
}
