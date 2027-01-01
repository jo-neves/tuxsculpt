//! Downloads from the web.

use std::time::Duration;

#[cfg(debug_assertions)]
use ureq::tls::Certificate;
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig},
};

use crate::readiness::proxy;

/// How long a server can stay silent.
const SILENCE: Duration = Duration::from_secs(30);

/// Returns what downloads files. They can take up to `total`, or as long as they need when it's
/// `None`. With `https_only`, a server can't redirect to plain HTTP either. Only the tests go without
/// it, to a server on this computer that a proxy can't reach.
pub(crate) fn agent(total: Option<Duration>, https_only: bool) -> Agent {
    let settings = Agent::config_builder().https_only(https_only);
    let proxy = https_only.then(proxy::for_downloads).flatten();
    settings
        .proxy(proxy)
        .timeout_global(total)
        .timeout_connect(Some(SILENCE))
        .timeout_recv_response(Some(SILENCE))
        .timeout_per_read(Some(SILENCE))
        .tls_config(tls())
        .build()
        .into()
}

#[cfg(not(debug_assertions))]
pub(crate) fn tls() -> TlsConfig {
    usual_tls()
}

/// Returns the settings that trust the usual authorities, and the one in the config.
fn usual_tls() -> TlsConfig {
    proxy::certificates().map_or_default(|certificates| {
        TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&certificates))
            .build()
    })
}

/// The tests download from a server that no real authority vouches for. They pass the certificate of
/// their own one as Base64.
#[cfg(debug_assertions)]
pub(crate) fn tls() -> TlsConfig {
    let Ok(certificate) = std::env::var("TUXSCULPT_TEST_AUTHORITY") else {
        return usual_tls();
    };
    let pem = format!("-----BEGIN CERTIFICATE-----\n{certificate}\n-----END CERTIFICATE-----\n");
    let certificate = Certificate::from_pem(pem.as_bytes()).expect("a certificate");
    TlsConfig::builder()
        .root_certs(RootCerts::new_with_certs(&[certificate]))
        .build()
}
