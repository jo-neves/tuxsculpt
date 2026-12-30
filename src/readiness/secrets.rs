//! The values of the secrets a config names.

use std::{collections::BTreeMap, fmt, fs, path::Path};

#[cfg(target_os = "linux")]
use crate::config::{Config, text::SecretRef};
use crate::{diagnostic::Diagnostic, record::secret};

/// Secrets by name. They never appear when this is printed.
#[derive(Default)]
pub(crate) struct Secrets(BTreeMap<String, String>);

impl fmt::Debug for Secrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} secrets", self.0.len())
    }
}

impl Secrets {
    /// Reads the secrets in the environment, and the ones in `file`, which win. The file is JSON,
    /// like `{ "my_password": "…" }`.
    pub(crate) fn load(file: Option<&Path>) -> Result<Self, Box<Diagnostic>> {
        let mut secrets = secret::from_environment();
        if let Some(path) = file {
            // Parser errors may quote the file, so they aren't repeated.
            let fail = |reason: &str| {
                let message = format!("Couldn't read the secrets file: {reason}.");
                Box::new(
                    Diagnostic::general("invalid_secrets_file", message)
                        .in_file(&path.display().to_string())
                        .fix(
                            "Use JSON with a text for each secret, like {\"my_password\": \"…\"}.",
                        ),
                )
            };
            let text = fs::read_to_string(path).map_err(|error| fail(&error.to_string()))?;
            let listed: BTreeMap<String, String> = serde_json::from_str(&text)
                .map_err(|_| fail("it isn't a JSON object with texts"))?;
            secrets.extend(listed);
        }
        secret::never_show(secrets.values().cloned());
        Ok(Self(secrets))
    }

    /// Returns the secrets in the environment.
    pub(crate) fn from_environment() -> Self {
        let secrets = secret::from_environment();
        secret::never_show(secrets.values().cloned());
        Self(secrets)
    }

    /// Adds secrets that were handed over. They win.
    #[cfg(target_os = "linux")]
    pub(crate) fn with(mut self, given: BTreeMap<String, String>) -> Self {
        for (name, value) in given {
            self.add(&name, value);
        }
        self
    }

    /// Adds a secret the user typed.
    pub(crate) fn add(&mut self, name: &str, value: String) {
        secret::never_show([value.clone()]);
        self.0.insert(name.to_owned(), value);
    }

    /// Returns whether a secret has a value.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.by_name(name).is_some()
    }

    /// Returns the passphrase of the encrypted disk in `config`.
    #[cfg(target_os = "linux")]
    pub(crate) fn disk_passphrase(&self, config: &Config) -> Option<&str> {
        self.get(config.encryption.as_ref()?.passphrase.as_ref()?)
    }

    /// Returns a secret's value. An empty one counts as missing.
    #[cfg(target_os = "linux")]
    pub(crate) fn get(&self, secret: &SecretRef) -> Option<&str> {
        self.by_name(secret.secret.as_str())
    }

    pub(crate) fn by_name(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_names_and_values() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secrets.json");
        fs::write(&path, r#"{ "disk": "value-of-disk", "empty": "" }"#).unwrap();
        let secrets = Secrets::load(Some(&path)).unwrap();
        assert_eq!(secrets.by_name("disk"), Some("value-of-disk"));
        assert_eq!(secrets.by_name("empty"), None);
        assert_eq!(secret::hide("it's value-of-disk"), "it's <secret>");
        assert!(!format!("{secrets:?}").contains("value-of-disk"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_disk_has_the_passphrase_that_the_config_names() {
        let mut secrets = Secrets::default();
        secrets.add("disk", "correct horse".to_owned());
        let passphrase = |config| {
            let config = serde_json::from_value(config).unwrap();
            secrets.disk_passphrase(&config).map(str::to_owned)
        };
        let encryption = |name| serde_json::json!({ "encryption": { "luks": true, "passphrase": { "secret": name } } });
        assert_eq!(
            passphrase(encryption("disk")).as_deref(),
            Some("correct horse")
        );
        assert_eq!(passphrase(encryption("other")), None);
        assert_eq!(passphrase(serde_json::json!({})), None);
    }

    #[test]
    fn errors_do_not_show_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("secrets.json");
        fs::write(&path, "hunter2").unwrap();
        let problem = Secrets::load(Some(&path)).unwrap_err();
        assert!(!format!("{problem:?}").contains("hunter2"));
    }
}
