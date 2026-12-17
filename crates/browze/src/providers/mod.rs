//! Provider implementations, one module per Cargo feature.

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::model::{ClientOptions, ProviderKind};
use crate::provider::BrowserProvider;

#[cfg(feature = "browserbase")]
pub mod browserbase;
#[cfg(feature = "kernel")]
pub mod kernel;
#[cfg(feature = "local")]
pub mod local;
#[cfg(feature = "steel")]
pub mod steel;

/// Build the provider for `kind`.
pub(crate) fn build(kind: ProviderKind, opts: &ClientOptions) -> Result<Arc<dyn BrowserProvider>> {
    let _ = opts;
    match kind {
        #[cfg(feature = "local")]
        ProviderKind::Local => Ok(Arc::new(local::LocalProvider::new(opts)?)),
        #[cfg(feature = "steel")]
        ProviderKind::Steel => Ok(Arc::new(steel::SteelProvider::new(opts)?)),
        #[cfg(feature = "browserbase")]
        ProviderKind::Browserbase => Ok(Arc::new(browserbase::BrowserbaseProvider::new(opts)?)),
        #[cfg(feature = "kernel")]
        ProviderKind::Kernel => Ok(Arc::new(kernel::KernelProvider::new(opts)?)),
        ProviderKind::External => Err(Error::Config(
            "external providers must be registered with Browsers::from_provider".into(),
        )),
        #[allow(unreachable_patterns)]
        other => Err(Error::Config(format!(
            "provider '{other}' is not compiled in (enable the `{other}` feature)"
        ))),
    }
}
