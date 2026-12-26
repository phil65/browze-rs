//! Real launches of the local provider. Each test skips (and says so) when no Chrome / Chromium
//! is installed; CI runs them on ubuntu-latest, which ships Google Chrome.

#![cfg(all(feature = "local", unix))]

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::Duration;

use browze::providers::local::find_binary;
use browze::{
    Browsers, ClientOptions, Error, ListFilter, LocalOptions, ProfileRef, ProfileUse, ProviderKind,
    SessionOptions, SessionStatus, Viewport,
};
use common::{cdp_browser_version, group_alive, pid_alive, wait_until};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const HELPER_ENV: &str = "BROWZE_TEST_CHILD";

fn local_options(profiles_dir: Option<&std::path::Path>) -> Option<ClientOptions> {
    let mut local = LocalOptions::default();
    local.no_sandbox = true;
    local.profiles_dir = profiles_dir.map(Into::into);
    if find_binary(&local).is_err() {
        eprintln!("SKIPPED: no Chrome/Chromium found");
        return None;
    }
    Some(ClientOptions::default().with_local(local))
}

fn pid_of(session: &browze::Session) -> u32 {
    session.raw["pid"].as_u64().unwrap() as u32
}

#[tokio::test]
async fn launch_connect_close_leaves_no_process() {
    let Some(opts) = local_options(None) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let session = browsers
        .launch(
            &SessionOptions::default()
                .with_viewport(Viewport::new(800, 600))
                .with_label("t", "1"),
        )
        .await
        .unwrap();
    let pid = pid_of(&session);
    let url = session.cdp_url().unwrap().to_string();
    assert!(url.starts_with("ws://127.0.0.1:"), "{url}");

    let version = tokio::task::spawn_blocking(move || cdp_browser_version(&url))
        .await
        .unwrap()
        .unwrap();
    let product = version["result"]["product"].as_str().unwrap_or_default();
    assert!(product.contains("Chrome"), "{version}");

    let listed = browsers
        .list_sessions(&ListFilter::active().with_label("t", "1"))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, SessionStatus::Running);
    assert!(matches!(
        browsers.live_view(&session.id, Default::default()).await,
        Err(Error::Unsupported { .. })
    ));

    session.close().await.unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || !pid_alive(pid)
            && !group_alive(pid)),
        "browser process group {pid} still alive after close"
    );
    assert!(
        browsers
            .list_sessions(&ListFilter::all())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn dropping_the_guard_kills_the_browser() {
    let Some(opts) = local_options(None) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let session = browsers.launch(&SessionOptions::default()).await.unwrap();
    let pid = pid_of(&session);
    assert!(pid_alive(pid));
    drop(session);
    assert!(
        wait_until(Duration::from_secs(5), || !group_alive(pid)),
        "browser survived its dropped guard"
    );
}

#[tokio::test]
async fn dropping_the_provider_kills_detached_browsers() {
    let Some(opts) = local_options(None) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let session = browsers
        .launch(&SessionOptions::default())
        .await
        .unwrap()
        .into_session();
    let pid = pid_of(&session);
    assert!(pid_alive(pid));
    drop(browsers);
    assert!(
        wait_until(Duration::from_secs(5), || !group_alive(pid)),
        "browser survived the provider"
    );
}

#[tokio::test]
async fn max_duration_stops_the_browser() {
    let Some(opts) = local_options(None) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let session = browsers
        .launch(&SessionOptions::default().with_max_duration(Duration::from_millis(500)))
        .await
        .unwrap();
    let pid = pid_of(&session);
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while group_alive(pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!group_alive(pid), "max_duration did not stop the browser");
    session.close().await.unwrap(); // already gone: not an error
}

#[tokio::test]
async fn persistent_profiles_are_directories() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let profile = browsers.ensure_profile("work").await.unwrap();
    assert_eq!(profile.id, "work");
    let session = browsers
        .launch(&SessionOptions::default().with_profile(ProfileUse::name("work", true)))
        .await
        .unwrap();
    assert_eq!(session.profile_id.as_deref(), Some("work"));
    // A persistent profile cannot be opened twice.
    assert!(matches!(
        browsers
            .launch(&SessionOptions::default().with_profile(ProfileUse::name("work", true)))
            .await,
        Err(Error::InvalidOption { .. })
    ));
    // ...but a throw-away copy can.
    let copy = browsers
        .launch(&SessionOptions::default().with_profile(ProfileUse::name("work", false)))
        .await
        .unwrap();
    copy.close().await.unwrap();
    session.close().await.unwrap();
    assert!(dir.path().join("work").join("Local State").is_file());
    let names: Vec<String> = browsers
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(names, vec!["work"]);
    browsers
        .delete_profile(&ProfileRef::Name("work".into()))
        .await
        .unwrap();
    assert!(!dir.path().join("work").exists());
    assert!(matches!(
        browsers
            .launch(&SessionOptions::default().with_profile(ProfileUse::name("../x", true)))
            .await,
        Err(Error::InvalidOption { .. })
    ));
}

/// Chromium leaves its `DevToolsActivePort` file in the profile when it exits.
#[tokio::test]
async fn a_used_profile_returns_the_url_of_the_new_browser() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let persistent = SessionOptions::default().with_profile(ProfileUse::name("work", true));
    let first = browsers.launch(&persistent).await.unwrap();
    first.close().await.unwrap();

    let second = browsers.launch(&persistent).await.unwrap();
    assert_ne!(first.cdp_url(), second.cdp_url());
    let copy = browsers
        .launch(&SessionOptions::default().with_profile(ProfileUse::name("work", false)))
        .await
        .unwrap();
    assert_ne!(copy.cdp_url(), second.cdp_url());
    for session in [&second, &copy] {
        let url = session.cdp_url().unwrap().to_string();
        tokio::task::spawn_blocking(move || cdp_browser_version(&url))
            .await
            .unwrap()
            .unwrap();
    }

    // As from another process: the profile is in use, but this provider does not know it.
    let other = Browsers::open(
        ProviderKind::Local,
        local_options(Some(dir.path())).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        other.launch(&persistent).await,
        Err(Error::Launch(_))
    ));
    copy.close().await.unwrap();
    second.close().await.unwrap();
}

#[tokio::test]
async fn concurrent_launches_do_not_share_a_persistent_profile() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let persistent = SessionOptions::default().with_profile(ProfileUse::name("work", true));
    let profile = ProfileRef::Name("work".into());
    // `join!` polls in order: the first launch is waiting for its browser when the others start.
    let (first, second, deleted) = tokio::join!(
        browsers.launch(&persistent),
        browsers.launch(&persistent),
        browsers.delete_profile(&profile),
    );
    let first = first.unwrap();
    assert!(matches!(second, Err(Error::InvalidOption { .. })));
    assert!(matches!(deleted, Err(Error::InvalidOption { .. })));
    first.close().await.unwrap();

    // The end of the session and a failed launch both free the profile.
    let mut broken = local_options(Some(dir.path())).unwrap();
    broken.local.binary = Some("false".into());
    let broken = Browsers::open(ProviderKind::Local, broken).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            broken.launch(&persistent).await,
            Err(Error::Launch(_))
        ));
    }
    let again = browsers.launch(&persistent).await.unwrap();
    again.close().await.unwrap();
    browsers.delete_profile(&profile).await.unwrap();
}

/// The caller of a cancelled launch does not notice when its browser has stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_can_be_launched_right_after_a_cancelled_launch() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let persistent = SessionOptions::default().with_profile(ProfileUse::name("work", true));
    for cancel_when_created in ["work", "work/DevToolsActivePort"] {
        let launch = tokio::spawn({
            let (browsers, persistent) = (browsers.clone(), persistent.clone());
            async move { browsers.launch(&persistent).await.map(drop) }
        });
        let created = dir.path().join(cancel_when_created);
        while !created.exists() && !launch.is_finished() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        launch.abort();
        let session = browsers.launch(&persistent).await.unwrap();
        let url = session.cdp_url().unwrap().to_string();
        tokio::task::spawn_blocking(move || cdp_browser_version(&url))
            .await
            .unwrap()
            .unwrap();
        // The same for a close that nobody waits for.
        tokio::spawn(async move { session.close().await });
        browsers
            .launch(&persistent)
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        std::fs::remove_dir_all(dir.path().join("work")).unwrap();
    }
}

/// The browser gets the SIGTERM, not the script that started it.
#[tokio::test]
async fn a_browser_behind_a_wrapper_script_can_save_its_profile() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let Some(mut opts) = local_options(Some(dir.path())) else {
        return;
    };
    let binary = find_binary(&opts.local).unwrap();
    let script = dir.path().join("browser.sh");
    let exit_code = dir.path().join("exit-code");
    let text = format!(
        "#!/bin/sh\n\"{}\" \"$@\"\necho $? > \"{}\"\n",
        binary.display(),
        exit_code.display()
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    opts.local.binary = Some(script);
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let persistent = SessionOptions::default().with_profile(ProfileUse::name("work", true));
    let session = browsers.launch(&persistent).await.unwrap();
    session.close().await.unwrap();
    // Not written if the script or the browser was killed.
    assert_eq!(std::fs::read_to_string(&exit_code).unwrap(), "0\n");
}

/// Chromium's network service writes cookies every 30 seconds and when the browser exits.
#[tokio::test]
async fn closing_a_session_keeps_fresh_cookies() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let server = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "login=1; Max-Age=86400")
                .set_body_raw("<img src='/loaded'>", "text/html"),
        )
        .mount(&server)
        .await;
    // The cookies sent with the first request for `path` after `skip` requests in total.
    let cookie = async |path: &str, skip: usize| {
        for _ in 0..1500 {
            let requests = server.received_requests().await.unwrap();
            if let Some(r) = requests.iter().skip(skip).find(|r| r.url.path() == path) {
                return r.headers.get("cookie").cloned();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no request for {path}");
    };

    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let options = SessionOptions::default()
        .with_profile(ProfileUse::name("work", true))
        .with_start_url(server.uri());
    let session = browsers.launch(&options).await.unwrap();
    // The page's second request shows that the cookie is set.
    assert_eq!(cookie("/loaded", 0).await.unwrap(), "login=1");
    session.close().await.unwrap();

    let before = server.received_requests().await.unwrap().len();
    let session = browsers.launch(&options).await.unwrap();
    assert_eq!(cookie("/", before).await.unwrap(), "login=1");
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_crashed_browser_frees_its_profile() {
    let dir = tempfile::tempdir().unwrap();
    let Some(opts) = local_options(Some(dir.path())) else {
        return;
    };
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let options = SessionOptions::default().with_profile(ProfileUse::name("work", true));
    let crashed = browsers.launch(&options).await.unwrap();
    let pid = pid_of(&crashed);
    let killed = Command::new("kill").args(["-9", &pid.to_string()]).status();
    assert!(killed.unwrap().success());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while crashed.refresh().await.unwrap().status != SessionStatus::Stopped {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let session = browsers.launch(&options).await.unwrap();
    // Closing the old session doesn't free the profile that the new one uses.
    crashed.close().await.unwrap();
    assert!(browsers.launch(&options).await.is_err());
    session.close().await.unwrap();
    let name = ProfileRef::Name("work".into());
    browsers.delete_profile(&name).await.unwrap();
}

#[tokio::test]
async fn unsupported_local_options() {
    let browsers = Browsers::open(ProviderKind::Local, ClientOptions::default()).unwrap();
    for opts in [
        SessionOptions::default().with_region("us-east"),
        SessionOptions::default().with_stealth(true),
        SessionOptions::default().with_solve_captchas(true),
        SessionOptions::default().with_idle_timeout(Duration::from_secs(60)),
        SessionOptions::default().with_extra(serde_json::json!({"x": 1})),
    ] {
        assert!(
            matches!(browsers.validate(&opts), Err(Error::Unsupported { .. })),
            "{opts:?}"
        );
    }
}

/// Helper run in a child process by `browser_dies_with_a_killed_owner`: launches a browser,
/// prints its pid and waits to be killed.
#[tokio::test]
#[ignore = "helper for browser_dies_with_a_killed_owner"]
async fn child_process_helper() {
    if std::env::var_os(HELPER_ENV).is_none() {
        return;
    }
    let opts = local_options(None).unwrap();
    let browsers = Browsers::open(ProviderKind::Local, opts).unwrap();
    let session = browsers.launch(&SessionOptions::default()).await.unwrap();
    println!("BROWSER_PID={}", pid_of(&session));
    tokio::time::sleep(Duration::from_secs(120)).await;
}

#[test]
fn browser_dies_with_a_killed_owner() {
    if local_options(None).is_none() {
        return;
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_process_helper",
            "--ignored",
            "--nocapture",
        ])
        .env(HELPER_ENV, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut pid = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.unwrap();
        if let Some(p) = line.strip_prefix("BROWSER_PID=") {
            pid = Some(p.trim().parse::<u32>().unwrap());
            break;
        }
    }
    let pid = pid.expect("helper did not report a browser pid");
    assert!(pid_alive(pid));
    // SIGKILL: no destructors run, only the watchdog can clean up.
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || !group_alive(pid)),
        "browser {pid} outlived its killed owner"
    );
}
