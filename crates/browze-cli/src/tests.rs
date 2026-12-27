use std::time::Duration;

use browze::{Browsers, ClientOptions, ProfileRef, ProviderKind, Proxy};
use clap::Parser;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::mcp::{
    BrowzeMcp, CloseAllParam, CloseSessionParam, CreateSessionParam, ListSessionsParam,
    SessionIdParam,
};
use crate::{Cli, Command, SessionArgs, SessionCommand};

const TOKEN: &str = "SECRET-TOKEN-123";

fn steel_session(id: &str, labels: Value) -> Value {
    json!({
        "id": id,
        "createdAt": "2026-12-12T10:00:00Z",
        "status": "live",
        "timeout": 300000,
        "websocketUrl": format!("wss://connect.steel.dev?sessionId={id}&token={TOKEN}"),
        "debugUrl": format!("https://api.steel.dev/v1/sessions/{id}/player?token={TOKEN}"),
        "metadata": labels,
    })
}

#[test]
fn session_flags_map_to_options() {
    let cli = Cli::try_parse_from([
        "browze",
        "-p",
        "steel",
        "session",
        "new",
        "--max-duration",
        "90",
        "--viewport",
        "1280x720",
        "--proxy-country",
        "de",
        "--profile-id",
        "p1",
        "--persist-profile",
        "--label",
        "team=a",
        "--extra",
        r#"{"blockAds": true}"#,
    ])
    .unwrap();
    let Command::Session(SessionCommand::New { options, wait }) = cli.command else {
        panic!("wrong command");
    };
    assert!(!wait);
    let o = options.to_options().unwrap();
    assert_eq!(o.max_duration, Some(Duration::from_secs(90)));
    assert_eq!(o.viewport.unwrap().width, 1280);
    assert!(
        matches!(o.proxy, Some(Proxy::Managed { ref country, .. }) if country.as_deref() == Some("de"))
    );
    let profile = o.profile.unwrap();
    assert_eq!(profile.profile, Some(ProfileRef::Id("p1".into())));
    assert!(profile.persist);
    assert_eq!(o.labels["team"], "a");
    assert_eq!(o.extra["blockAds"], true);
}

#[test]
fn bad_flags_are_rejected() {
    assert!(Cli::try_parse_from(["browze", "session", "new", "--extra", "{nope"]).is_err());
    assert!(
        Cli::try_parse_from([
            "browze",
            "session",
            "new",
            "--proxy-server",
            "http://p:1",
            "--no-proxy"
        ])
        .is_err()
    );
    let args = SessionArgs {
        viewport: Some("12by4".into()),
        ..SessionArgs::default()
    };
    assert!(args.to_options().is_err());
    let args = SessionArgs {
        labels: vec!["novalue".into()],
        ..SessionArgs::default()
    };
    assert!(args.to_options().is_err());
}

#[test]
fn mcp_session_args_reject_unknown_fields() {
    let err = serde_json::from_value::<CreateSessionParam>(json!({"options": {"timeout": 5}}));
    assert!(err.is_err());
    let ok: CreateSessionParam =
        serde_json::from_value(json!({"options": {"max_duration": 60, "labels": ["a=b"]}}))
            .unwrap();
    assert_eq!(ok.options.max_duration, Some(60.0));
}

/// A misspelled or misplaced argument must not start a session with the defaults, or close more
/// sessions than asked for.
#[tokio::test]
async fn mcp_tools_reject_unknown_arguments() {
    for wrong in [json!({"max_duration": 60}), json!({"option": {}})] {
        assert!(serde_json::from_value::<CreateSessionParam>(wrong).is_err());
    }
    assert!(serde_json::from_value::<CloseAllParam>(json!({"label": ["job=b"]})).is_err());

    let (_server, browsers) = steel_mock().await;
    for tool in BrowzeMcp::new(browsers).registered_tools() {
        if tool
            .input_schema
            .get("properties")
            .is_some_and(|p| p != &json!({}))
        {
            let more = tool.input_schema.get("additionalProperties");
            assert_eq!(more, Some(&json!(false)), "{}", tool.name);
        }
    }
}

async fn steel_mock() -> (MockServer, Browsers) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(steel_session("s1", json!({"browze": "default"}))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions/s1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(steel_session("s1", json!({"browze": "default"}))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sessions": [steel_session("s1", json!({"browze": "default"}))],
            "nextCursor": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions/s1/release"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;
    let browsers = Browsers::open(
        ProviderKind::Steel,
        ClientOptions::default()
            .with_base_url(server.uri())
            .with_api_key("k"),
    )
    .unwrap();
    (server, browsers)
}

async fn release_calls(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v1/sessions/s1/release")
        .count()
}

#[tokio::test]
async fn mcp_tools_create_redact_and_clean_up() {
    let (server, browsers) = steel_mock().await;
    let mcp = BrowzeMcp::new(browsers);
    let names: Vec<String> = mcp
        .registered_tools()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect();
    for expected in [
        "create_session",
        "list_sessions",
        "close_all_sessions",
        "live_view_url",
    ] {
        assert!(names.contains(&expected.to_string()), "{names:?}");
    }

    let created = mcp
        .create_session(Parameters(CreateSessionParam::default()))
        .await
        .unwrap();
    assert!(
        created.contains(TOKEN),
        "create_session returns the CDP URL"
    );

    let got = mcp
        .get_session(Parameters(SessionIdParam {
            id: "s1".into(),
            reveal: false,
        }))
        .await
        .unwrap();
    assert!(!got.contains(TOKEN), "{got}");
    let listed = mcp
        .list_sessions(Parameters(ListSessionsParam::default()))
        .await
        .unwrap();
    assert!(!listed.contains(TOKEN) && listed.contains("s1"), "{listed}");

    // Server shutdown closes the session it created.
    assert_eq!(mcp.close_owned().await, vec!["s1".to_string()]);
    assert_eq!(release_calls(&server).await, 1);
}

/// A local browser can't outlive the server: keeping it fails before anything starts.
#[tokio::test]
async fn mcp_keep_is_unsupported_for_local_browsers() {
    let mut local = browze::LocalOptions::default();
    local.binary = Some("/nonexistent".into());
    let opts = ClientOptions::default().with_local(local);
    let mcp = BrowzeMcp::new(Browsers::open(ProviderKind::Local, opts).unwrap());
    let error = mcp
        .create_session(Parameters(CreateSessionParam {
            keep: true,
            ..Default::default()
        }))
        .await
        .unwrap_err();
    assert_eq!(error.data.unwrap()["kind"], "unsupported");
}

#[tokio::test]
async fn mcp_close_all_defaults_to_own_label() {
    let (server, browsers) = steel_mock().await;
    let mcp = BrowzeMcp::new(browsers);
    let out = mcp
        .close_all_sessions(Parameters(CloseAllParam::default()))
        .await
        .unwrap();
    assert!(out.contains("s1"), "{out}");
    let get = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.url.path() == "/v1/sessions")
        .unwrap();
    assert!(
        get.url
            .query()
            .unwrap()
            .contains("metadata%5Bbrowze%5D=default"),
        "{}",
        get.url
    );
    assert_eq!(release_calls(&server).await, 1);
}

#[tokio::test]
async fn mcp_unsupported_option_is_an_invalid_params_error() {
    let (server, browsers) = steel_mock().await;
    let mcp = BrowzeMcp::new(browsers);
    let param: CreateSessionParam =
        serde_json::from_value(json!({"options": {"start_url": "https://example.com"}})).unwrap();
    let err = mcp.create_session(Parameters(param)).await.unwrap_err();
    assert!(err.message.contains("start_url"), "{err:?}");
    let posts = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST")
        .count();
    assert_eq!(posts, 0);
}

#[tokio::test]
async fn mcp_close_all_rejects_all_with_labels() {
    let (server, browsers) = steel_mock().await;
    let mcp = BrowzeMcp::new(browsers);
    let err = mcp
        .close_all_sessions(Parameters(CloseAllParam {
            all: true,
            labels: vec!["job=crawl".into()],
        }))
        .await
        .unwrap_err();
    assert_eq!(err.data.unwrap()["kind"], "invalid_option");
    assert_eq!(release_calls(&server).await, 0);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn mcp_close_session_keeps_owned_guard_on_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(steel_session("s1", json!({"browze": "default"}))),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions/s1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(steel_session("s1", json!({"browze": "default"}))),
        )
        .mount(&server)
        .await;
    // First release fails with 500; subsequent release succeeds.
    Mock::given(method("POST"))
        .and(path("/v1/sessions/s1/release"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions/s1/release"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;

    let browsers = Browsers::open(
        ProviderKind::Steel,
        ClientOptions::default()
            .with_base_url(server.uri())
            .with_api_key("k"),
    )
    .unwrap();
    let mcp = BrowzeMcp::new(browsers);
    mcp.create_session(Parameters(CreateSessionParam::default()))
        .await
        .unwrap();

    // Close fails with 500: must NOT drop the guard (no background duplicate release).
    let err = mcp
        .close_session(Parameters(CloseSessionParam { id: "s1".into() }))
        .await
        .unwrap_err();
    assert_eq!(err.data.unwrap()["kind"], "api");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        release_calls(&server).await,
        1,
        "failed close_session must not trigger SessionGuard::drop background release"
    );

    // The session is still tracked in `owned`, so shutdown cleanup closes it.
    assert_eq!(mcp.close_owned().await, vec!["s1".to_string()]);
    assert_eq!(release_calls(&server).await, 2);
}

#[test]
fn session_args_reject_proxy_credentials_without_proxy_server() {
    for payload in [
        json!({"options": {"proxy_username": "alice"}}),
        json!({"options": {"proxy_password": "secret"}}),
        json!({"options": {"proxy_username": "alice", "proxy_password": "secret"}}),
        json!({"options": {"managed_proxy": true, "proxy_username": "alice"}}),
        json!({"options": {"no_proxy": true, "proxy_password": "secret"}}),
    ] {
        let param: CreateSessionParam = serde_json::from_value(payload.clone()).unwrap();
        let err = param.options.to_options().unwrap_err();
        assert_eq!(err.kind(), "invalid_option", "{payload}: {err}");
    }

    // With proxy_server set, credentials are accepted.
    let param: CreateSessionParam = serde_json::from_value(json!({
        "options": {
            "proxy_server": "http://proxy.example:8080",
            "proxy_username": "alice",
            "proxy_password": "secret"
        }
    }))
    .unwrap();
    let opts = param.options.to_options().unwrap();
    assert!(matches!(
        opts.proxy,
        Some(Proxy::Custom {
            ref server,
            ref username,
            password: Some(_),
        }) if server == "http://proxy.example:8080" && username.as_deref() == Some("alice")
    ));
}
