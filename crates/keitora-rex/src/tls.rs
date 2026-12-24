//! The TLS side of a connection to a server on another machine.
//!
//! A server's certificate is checked against the system's own roots and the name it was
//! reached by. Nothing in a release build turns that off or adds a root.

use std::io;
use std::sync::{Arc, Mutex, OnceLock};

use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};

use crate::lock;

/// The system's roots, read once.
fn system_roots() -> &'static [CertificateDer<'static>] {
    static ROOTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    ROOTS.get_or_init(|| rustls_native_certs::load_native_certs().certs)
}

/// Roots a test's own server is trusted by. Empty, and never added to, outside tests.
fn extra_roots() -> &'static Mutex<Vec<CertificateDer<'static>>> {
    static EXTRA: OnceLock<Mutex<Vec<CertificateDer<'static>>>> = OnceLock::new();
    EXTRA.get_or_init(Mutex::default)
}

/// Trusts `root` for every connection this process makes from now on. Only a test's own
/// server is trusted this way.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn trust_for_tests(root: CertificateDer<'static>) {
    lock(extra_roots()).push(root);
}

/// The configuration a connection is made with: the system's roots, certificates verified.
pub(crate) fn client_config() -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    // A root the store does not take is skipped; the others still verify.
    roots.add_parsable_certificates(system_roots().iter().cloned());
    roots.add_parsable_certificates(lock(extra_roots()).iter().cloned());
    if roots.is_empty() {
        return Err(io::Error::other(
            "this system has no trusted root certificates to verify a server with",
        ));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}
