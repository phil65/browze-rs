//! Runs the built `browze` binary against a mocked Steel API and a local Chromium.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "SECRET-TOKEN-123";

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_browze"));
    cmd.env_remove("STEEL_API_KEY")
        .env_remove("BROWSERBASE_API_KEY")
        .env_remove("KERNEL_API_KEY");
    cmd
}

fn steel_session(id: &str) -> Value {
    json!({
        "id": id,
        "createdAt": "2026-12-12T10:00:00Z",
        "status": "live",
        "timeout": 300000,
        "websocketUrl": format!("wss://connect.steel.dev?sessionId={id}&token={TOKEN}"),
        "debugUrl": format!("https://api.steel.dev/v1/sessions/{id}/player?token={TOKEN}"),
        "metadata": {"browze": "default"},
    })
}

async fn steel_mock() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(steel_session("s1")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/sessions"))
        .and(query_param("status", "live"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"sessions": [steel_session("s1")], "nextCursor": null})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions/s1/release"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;
    server
}

fn run(args: &[&str]) -> (i32, String, String) {
    let out = bin().args(args).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn session_commands_against_mocked_steel() {
    let server = steel_mock().await;
    let base: &'static str = Box::leak(server.uri().into_boxed_str());
    let common = [
        "-p",
        "steel",
        "--base-url",
        base,
        "--api-key",
        "k",
        "--json",
    ];

    let args: Vec<&str> = common.iter().copied().chain(["session", "new"]).collect();
    let (code, out, err) = tokio::task::spawn_blocking(move || run(&args))
        .await
        .unwrap();
    assert_eq!(code, 0, "{err}");
    let created: Value = serde_json::from_str(&out).unwrap();
    assert!(
        created["cdp_url"].as_str().unwrap().contains(TOKEN),
        "new reveals the CDP URL"
    );

    let args: Vec<&str> = common.iter().copied().chain(["session", "list"]).collect();
    let (code, out, _) = tokio::task::spawn_blocking(move || run(&args))
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert!(
        out.contains("s1") && !out.contains(TOKEN),
        "list redacts: {out}"
    );

    let args: Vec<&str> = common
        .iter()
        .copied()
        .chain(["session", "close-all", "--dry-run"])
        .collect();
    let (_, out, _) = tokio::task::spawn_blocking(move || run(&args))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"would_close": ["s1"]})
    );

    let args: Vec<&str> = common
        .iter()
        .copied()
        .chain(["session", "close-all"])
        .collect();
    let (code, out, _) = tokio::task::spawn_blocking(move || run(&args))
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"closed": ["s1"]})
    );

    // Unsupported option: exit 1, typed error, nothing started.
    let posts_before = server.received_requests().await.unwrap().len();
    let args: Vec<&str> = common
        .iter()
        .copied()
        .chain(["session", "new", "--start-url", "https://example.com"])
        .collect();
    let (code, _, err) = tokio::task::spawn_blocking(move || run(&args))
        .await
        .unwrap();
    assert_eq!(code, 1);
    assert!(err.contains("\"unsupported\""), "{err}");
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        posts_before
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_close_tries_every_id() {
    let server = MockServer::start().await;
    for (id, status) in [("gone", 404), ("broken", 500), ("s1", 200), ("s2", 200)] {
        Mock::given(method("POST"))
            .and(path(format!("/v1/sessions/{id}/release")))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message": "m"})))
            .mount(&server)
            .await;
    }
    let mut ended = steel_session("gone");
    ended["status"] = json!("released");
    Mock::given(method("GET"))
        .and(path("/v1/sessions/gone"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ended))
        .mount(&server)
        .await;
    let base = server.uri();
    let close = async |flags: &[&'static str], ids: &[&'static str]| {
        let mut args = vec!["-p", "steel", "--api-key", "k", "--base-url"];
        let base: &'static str = Box::leak(base.clone().into_boxed_str());
        args.push(base);
        args.extend(flags);
        args.extend(["session", "close"]);
        args.extend(ids);
        tokio::task::spawn_blocking(move || run(&args))
            .await
            .unwrap()
    };

    let (code, out, err) = close(&[], &["gone", "broken", "s1", "s2"]).await;
    assert_eq!(code, 1);
    assert_eq!(out, "gone is already gone\nclosed s1\nclosed s2\n");
    assert!(err.contains("cannot close broken: "), "{err}");

    let (code, out, err) = close(&["--json"], &["s1", "broken", "gone"]).await;
    assert_eq!(code, 1);
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["closed"], json!(["s1"]));
    assert_eq!(out["already_gone"], json!(["gone"]));
    assert_eq!(out["failed"][0]["id"], "broken");
    assert_eq!(out["failed"][0]["kind"], "api");
    let err: Value = serde_json::from_str(&err).unwrap();
    assert_eq!(err["error"]["kind"], "api");

    let (code, out, err) = close(&["--json"], &["gone", "s2"]).await;
    assert_eq!((code, err.as_str()), (0, ""));
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out, json!({"closed": ["s2"], "already_gone": ["gone"]}));

    // The provider does not know the id: a typing error must not look like a closed session.
    let (code, out, err) = close(&[], &["typo", "s1"]).await;
    assert_eq!((code, out.as_str()), (1, "closed s1\n"));
    assert!(err.contains("cannot close typo: not found"), "{err}");
    assert!(err.contains("(wrong id, provider or --base-url"), "{err}");

    let (code, out, _) = close(&["--json"], &["typo"]).await;
    assert_eq!(code, 1);
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["failed"][0]["kind"], "not_found");
    assert!(out.get("already_gone").is_none());
}

/// A local session of another process is not known here, which does not mean that it has ended.
#[test]
fn session_close_of_an_unknown_local_session_fails() {
    let (code, out, err) = run(&["-p", "local", "session", "close", "local-1"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("cannot close local-1: not found"), "{err}");
}

#[test]
fn providers_and_usage_errors() {
    let (code, out, _) = run(&["providers", "--json"]);
    assert_eq!(code, 0);
    let rows: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 4);
    let (code, _, _) = run(&["session", "new", "--viewport"]);
    assert_eq!(code, 2);
    let (code, _, err) = run(&["-p", "nope", "session", "list"]);
    assert_eq!(code, 1);
    assert!(err.contains("unknown provider"), "{err}");
}

/// `session new` on the local provider, once it has printed the session; `None` without a browser.
#[cfg(unix)]
fn local_session_new(args: &[&str]) -> Option<(std::process::Child, Value)> {
    let mut local = browze::LocalOptions::default();
    local.no_sandbox = true;
    if browze::providers::local::find_binary(&local).is_err() {
        eprintln!("SKIPPED: no Chrome/Chromium found");
        return None;
    }
    let mut child = bin()
        .args(["-p", "local", "--no-sandbox", "--json", "session", "new"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let session: Value = loop {
        let mut line = String::new();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "no output: {text}"
        );
        text.push_str(&line);
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            break v;
        }
        assert!(Instant::now() < deadline);
    };
    Some((child, session))
}

/// `session new` on the local provider holds the browser until SIGTERM, then closes it.
#[cfg(unix)]
#[test]
fn local_session_new_waits_and_cleans_up() {
    let Some((mut child, session)) = local_session_new(&[]) else {
        return;
    };
    let pid = session["raw"]["pid"].as_u64().unwrap() as i32;
    assert!(
        session["cdp_url"]
            .as_str()
            .unwrap()
            .starts_with("ws://127.0.0.1:")
    );
    // SAFETY: plain kill(2) on our own child and a liveness probe of the browser.
    unsafe {
        assert_eq!(libc::kill(pid, 0), 0, "browser not running");
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: existence probe of the browser's process group.
        unsafe { libc::kill(-pid, 0) != 0 }
    });
    assert!(gone, "browser outlived `session new`");
}

#[cfg(unix)]
fn output_soon(mut child: std::process::Child) -> std::process::Output {
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("still running");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.wait_with_output().unwrap()
}

/// It doesn't wait on when the browser is gone.
#[cfg(unix)]
#[test]
fn local_session_new_ends_with_the_browser() {
    let Some((child, _)) = local_session_new(&["--max-duration", "1"]) else {
        return;
    };
    let out = output_soon(child);
    assert_eq!(out.status.code(), Some(0), "{out:?}");

    let (child, session) = local_session_new(&[]).unwrap();
    // SAFETY: plain kill(2) on the browser.
    unsafe {
        libc::kill(
            session["raw"]["pid"].as_i64().unwrap() as i32,
            libc::SIGKILL,
        );
    }
    let out = output_soon(child);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("crashed")
    );
}

/// SIGTERM while `create_session` waits for the provider: the session is closed all the same.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn mcp_closes_a_session_that_is_being_started() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions"))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(steel_session("s1"))
                .set_delay(Duration::from_secs(1)),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sessions/s1/release"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success": true, "message": "ok"})),
        )
        .mount(&server)
        .await;
    let posts = async || -> Vec<String> {
        let requests = server.received_requests().await.unwrap();
        requests.iter().map(|r| r.url.path().to_string()).collect()
    };

    let mut child = bin()
        .args(["-p", "steel", "--base-url", &server.uri(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "create_session",
            "arguments": {},
        }}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while posts().await.is_empty() {
        assert!(Instant::now() < deadline, "no create request");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // SAFETY: plain kill(2) on our own child.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert!(status.success(), "{status:?}");
    assert_eq!(posts().await, ["/v1/sessions", "/v1/sessions/s1/release"]);
    drop(stdin);
}

/// The reader of the output may be gone (`| head -1`): the new session still keeps running.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_output_pipe_is_not_an_error() {
    let server = steel_mock().await;
    let base = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        bin()
            .args(["-p", "steel", "--base-url", &base, "session", "new"])
            .stdout(writer)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("the session keeps running"), "{err}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
