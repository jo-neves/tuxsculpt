//! Reads configs from standard input and the web.

use std::{io::Read as _, time::Duration};

use ureq::tls::TlsConfig;
#[cfg(debug_assertions)]
use ureq::tls::{Certificate, RootCerts};

use crate::config::layers::Inputs;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Far more than any config needs.
const MAX_DOWNLOAD_BYTES: u64 = 1 << 20;

/// The real standard input and network.
pub(super) struct SystemInputs;

impl Inputs for SystemInputs {
    fn read_stdin(&self) -> Result<String, String> {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|error| error.to_string())?;
        Ok(text)
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Redirects too, so a server can't move the download to plain HTTP.
            .https_only(true)
            .timeout_global(Some(TIMEOUT))
            .tls_config(tls())
            .build()
            .into();
        let mut response = agent.get(url).call().map_err(|error| error.to_string())?;
        response
            .body_mut()
            .with_config()
            .limit(MAX_DOWNLOAD_BYTES)
            .read_to_vec()
            .map_err(|error| error.to_string())
    }
}

#[cfg(not(debug_assertions))]
fn tls() -> TlsConfig {
    TlsConfig::default()
}

/// The tests download from a server that no real authority vouches for. They pass the certificate of
/// their own one as Base64.
#[cfg(debug_assertions)]
fn tls() -> TlsConfig {
    let Ok(certificate) = std::env::var("TUXSCULPT_TEST_AUTHORITY") else {
        return TlsConfig::default();
    };
    let pem = format!("-----BEGIN CERTIFICATE-----\n{certificate}\n-----END CERTIFICATE-----\n");
    let certificate = Certificate::from_pem(pem.as_bytes()).expect("a certificate");
    TlsConfig::builder()
        .root_certs(RootCerts::new_with_certs(&[certificate]))
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_plain_http_before_connecting() {
        // Nothing listens on this port, so a connection attempt would give a different error.
        let error = SystemInputs.download("http://127.0.0.1:1/").unwrap_err();
        assert!(error.contains("https"), "{error}");
    }
}
