//! The proxy of the config, for what's downloaded during an install.

use std::{
    fs,
    sync::{PoisonError, RwLock},
};

use ureq::{
    Proxy as WebProxy,
    tls::{Certificate, PemItem, parse_pem},
};

#[cfg(target_os = "linux")]
use super::Secrets;
#[cfg(target_os = "linux")]
use crate::{
    config::{Config, hardware::Proxy},
    record::secret,
};

/// The certificates that Linux systems trust. Each distro has 1 of these files.
const TRUSTED: [&str; 3] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];
/// Addresses of the computer itself never go through a proxy.
#[cfg(target_os = "linux")]
const LOCAL: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// What downloads use instead of the settings of this computer.
#[derive(Clone, Default)]
struct Chosen {
    variables: Vec<(String, String)>,
    certificate: Option<Vec<u8>>,
}

static CHOSEN: RwLock<Option<Chosen>> = RwLock::new(None);

fn chosen() -> Chosen {
    let chosen = CHOSEN.read().unwrap_or_else(PoisonError::into_inner);
    chosen.clone().unwrap_or_default()
}

/// Makes every download from now on use the proxy in `config`. Without one, this computer's own
/// settings stay.
#[cfg(target_os = "linux")]
pub(crate) fn choose(config: &Config, secrets: &Secrets) {
    let Some(proxy) = config
        .network
        .as_ref()
        .and_then(|network| network.proxy.as_ref())
    else {
        return;
    };
    let lacks_password = proxy
        .credentials
        .as_ref()
        .is_some_and(|name| secrets.get(name).is_none());
    // A change only asks for the password when the proxy changes. The system has the proxy then.
    let variables = if lacks_password {
        Vec::new()
    } else {
        variables_for(proxy, secrets)
    };
    let certificate = proxy
        .ca_certificate
        .as_ref()
        .and_then(|path| fs::read(path).ok());
    let mut chosen = CHOSEN.write().unwrap_or_else(PoisonError::into_inner);
    *chosen = Some(Chosen {
        variables,
        certificate,
    });
}

/// Returns the environment variables that programs need to use the proxy.
#[cfg(target_os = "linux")]
pub(crate) fn variables() -> Vec<(String, String)> {
    chosen().variables
}

/// Returns the environment variables for a proxy. Programs disagree about capital letters, so each
/// one is there twice.
#[cfg(target_os = "linux")]
pub(crate) fn variables_for(proxy: &Proxy, secrets: &Secrets) -> Vec<(String, String)> {
    let credentials = proxy
        .credentials
        .as_ref()
        .and_then(|name| secrets.get(name))
        .map(encoded);
    let address = |address: Option<&crate::config::text::ProxyUrl>| {
        let address = address?.as_str();
        let (scheme, server) = address.split_once("://")?;
        Some(match &credentials {
            Some(credentials) => format!("{scheme}://{credentials}@{server}"),
            None => address.to_owned(),
        })
    };
    let socks = address(proxy.socks.as_ref());
    let exceptions = proxy.exceptions.iter().flatten().map(String::as_str);
    let values = [
        (
            "http_proxy",
            address(proxy.http.as_ref()).or_else(|| socks.clone()),
        ),
        (
            "https_proxy",
            address(proxy.https.as_ref()).or_else(|| socks.clone()),
        ),
        ("all_proxy", socks),
        (
            "no_proxy",
            Some(
                LOCAL
                    .into_iter()
                    .chain(exceptions)
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ),
    ];
    values
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .flat_map(|(name, value)| {
            [
                (name.to_owned(), value.clone()),
                (name.to_uppercase(), value),
            ]
        })
        .collect()
}

/// Writes `user:password` the way addresses need it. The result is as secret as the password.
#[cfg(target_os = "linux")]
fn encoded(credentials: &str) -> String {
    let encode = |text: &str| {
        text.bytes().fold(String::new(), |mut text, byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                text.push(char::from(byte));
            } else {
                use std::fmt::Write as _;
                let _ = write!(text, "%{byte:02X}");
            }
            text
        })
    };
    let Some((user, password)) = credentials.split_once(':') else {
        let token = encode(credentials);
        secret::never_show([token.clone()]);
        return token;
    };
    let password = encode(password);
    secret::never_show([password.clone()]);
    format!("{}:{password}", encode(user))
}

/// Returns the proxy for `tuxsculpt`'s own downloads: the one in the config, or this computer's.
pub(crate) fn for_downloads() -> Option<WebProxy> {
    let variables = chosen().variables;
    let value = |wanted: &str| {
        let found = variables.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.as_str())
    };
    // Nearly everything it downloads is HTTPS.
    let Some(address) = value("https_proxy").or_else(|| value("http_proxy")) else {
        return WebProxy::try_from_env();
    };
    web_proxy(address, value("no_proxy").unwrap_or_default())
}

/// Returns the proxy at `address`, which isn't used for the names in `exceptions` or below them.
fn web_proxy(address: &str, exceptions: &str) -> Option<WebProxy> {
    let proxy = WebProxy::new(address).ok()?;
    let mut builder = WebProxy::builder(proxy.protocol())
        .host(proxy.host())
        .port(proxy.port())
        .resolve_target(proxy.resolve_target());
    if let Some(user) = proxy.username() {
        builder = builder.username(user);
    }
    if let Some(password) = proxy.password() {
        builder = builder.password(password);
    }
    for name in exceptions.split(',').filter(|name| !name.is_empty()) {
        builder = builder.no_proxy(name);
        // curl also skips the proxy for what's below a name.
        if name.starts_with(|first: char| first.is_ascii_alphanumeric()) {
            builder = builder.no_proxy(&format!(".{name}"));
        }
    }
    builder.build().ok()
}

/// Returns the certificates to trust, when the config adds one of an organization to them.
pub(crate) fn certificates() -> Option<Vec<Certificate<'static>>> {
    let own = chosen().certificate?;
    let system = TRUSTED
        .iter()
        .find_map(|path| fs::read(path).ok())
        .unwrap_or_default();
    let all = [system, own];
    let certificates = all
        .iter()
        .flat_map(|text| parse_pem(text))
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(certificate)) => Some(certificate),
            _ => None,
        });
    Some(certificates.collect())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn variables(proxy: Value) -> Vec<(String, String)> {
        let mut secrets = Secrets::default();
        secrets.add("proxy", "ana:p@ss:word".to_owned());
        variables_for(&serde_json::from_value(proxy).expect("a proxy"), &secrets)
    }

    fn value<'v>(variables: &'v [(String, String)], wanted: &str) -> Option<&'v str> {
        let found = variables.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.as_str())
    }

    #[test]
    fn programs_get_the_proxy_in_their_environment() {
        let found = variables(json!({
            "http": "http://proxy:8080", "https": "http://proxy:8443", "exceptions": ["example.com"],
        }));
        assert_eq!(value(&found, "http_proxy"), Some("http://proxy:8080"));
        assert_eq!(value(&found, "HTTPS_PROXY"), Some("http://proxy:8443"));
        assert_eq!(
            value(&found, "no_proxy"),
            Some("localhost,127.0.0.1,::1,example.com")
        );
        assert_eq!(value(&found, "all_proxy"), None);
    }

    #[test]
    fn a_socks_proxy_is_used_for_everything() {
        let found = variables(json!({ "socks": "socks5h://proxy:1080" }));
        for name in ["http_proxy", "https_proxy", "ALL_PROXY"] {
            assert_eq!(value(&found, name), Some("socks5h://proxy:1080"));
        }
    }

    #[test]
    fn own_downloads_skip_the_proxy_for_exceptions() {
        let proxy = web_proxy("http://ana:p%40ss@proxy:8080", "localhost,corp.example").unwrap();
        let skips = |address: &str| proxy.is_no_proxy(&address.parse().unwrap());
        assert!(skips("https://corp.example/") && skips("https://mirror.corp.example/"));
        assert!(!skips("https://example.com/"));
        assert_eq!((proxy.host(), proxy.port()), ("proxy", 8080));
        assert_eq!(
            (proxy.username(), proxy.password()),
            (Some("ana"), Some("p@ss"))
        );
    }

    #[test]
    fn a_password_fits_in_an_address_and_stays_secret() {
        let found =
            variables(json!({ "http": "http://proxy:8080", "credentials": { "secret": "proxy" } }));
        let address = value(&found, "http_proxy").unwrap();
        assert_eq!(address, "http://ana:p%40ss%3Aword@proxy:8080");
        assert!(!secret::hide(address).contains("p%40ss"));
        assert!(!secret::hide(&encoded("planted=token")).contains("planted"));
    }
}
