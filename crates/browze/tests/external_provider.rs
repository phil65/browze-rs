use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use browze::{
    BrowserProvider, Browsers, Capabilities, ClientOptions, Error, ListFilter, ProviderKind,
    Result, SecretString, Session, SessionOptions, SessionStatus,
};

#[derive(Default)]
struct TestProvider {
    capabilities: Capabilities,
    running: AtomicBool,
}

#[async_trait]
impl BrowserProvider for TestProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::External
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    async fn create_session(&self, opts: &SessionOptions) -> Result<Session> {
        self.validate(opts)?;
        self.running.store(true, Ordering::SeqCst);
        self.get_session("fixture").await
    }

    async fn get_session(&self, id: &str) -> Result<Session> {
        if id != "fixture" || !self.running.load(Ordering::SeqCst) {
            return Err(Error::NotFound(id.into()));
        }
        let mut session = Session::new(self.kind(), id, SessionStatus::Running);
        session.cdp_url = Some(SecretString::from(
            "wss://browser.invalid/fixture?token=fixture",
        ));
        Ok(session)
    }

    async fn list_sessions(&self, _filter: &ListFilter) -> Result<Vec<Session>> {
        Err(Error::unsupported(self.kind(), "list_sessions"))
    }

    async fn close_session(&self, _id: &str) -> Result<()> {
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn registered_external_provider_can_create_and_close_a_session() {
    let provider = Arc::new(TestProvider::default());
    let browsers = Browsers::from_provider(provider.clone(), None);
    let unsupported = SessionOptions::default().with_max_duration(Duration::from_secs(10));
    assert!(matches!(
        browsers.launch(&unsupported).await,
        Err(Error::Unsupported {
            provider: ProviderKind::External,
            ..
        })
    ));
    assert!(!provider.running.load(Ordering::SeqCst));

    let session = browsers.launch(&SessionOptions::default()).await.unwrap();
    assert_eq!(session.provider, ProviderKind::External);
    let json = session.to_json(false);
    assert_eq!(json["provider"], "external");
    assert_eq!(json["cdp_url"], "[redacted]");
    session.close().await.unwrap();
    assert!(!provider.running.load(Ordering::SeqCst));
}

#[test]
fn external_provider_requires_an_implementation() {
    assert_eq!(
        "external".parse::<ProviderKind>().unwrap(),
        ProviderKind::External
    );
    assert!(!ProviderKind::ALL.contains(&ProviderKind::External));
    assert!(!ProviderKind::External.is_enabled());
    let Err(error) = Browsers::open(ProviderKind::External, ClientOptions::default()) else {
        panic!("opening an external provider requires an implementation");
    };
    assert!(error.to_string().contains("Browsers::from_provider"));
}
