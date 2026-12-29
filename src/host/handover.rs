//! What Windows or macOS hands to the `tuxsculpt` that continues in Linux: on a USB stick, on a
//! temporary partition, or to WSL.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::{config::Config, detect::Hardware, diagnostic::Diagnostic};

/// Where it is on the live ISO, which reserves [`SPACE`] bytes for it.
#[cfg(target_os = "linux")]
pub(crate) const FILE: &str = "tuxsculpt/handover";
/// What the reserved file starts with. Line breaks fill the rest.
pub(crate) const MARK: &[u8] = b"tuxsculpt-handover-1\n";
/// How large the reserved file is.
pub(crate) const SPACE: usize = 1 << 20;

/// How Linux starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Way {
    /// From a USB stick, where someone still decides whether to install.
    Usb,
    /// From a temporary partition, after a restart that was agreed to.
    Restart,
    /// In WSL, while Windows runs.
    Wsl,
}

/// Everything that Linux needs to continue.
#[skip_serializing_none]
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Handover {
    /// The `tuxsculpt` that wrote it.
    pub(crate) version: String,
    pub(crate) way: Way,
    /// The config, with its layers merged.
    pub(crate) config: Config,
    /// The values of its secrets, when the user wanted them there.
    #[serde(default)]
    pub(crate) secrets: BTreeMap<String, String>,
    /// The flags that the user agreed to, such as `--yes`.
    #[serde(default)]
    pub(crate) agreed: Vec<String>,
    /// The stable names of the partitions that the reviewed plan erases or shrinks.
    #[serde(default)]
    pub(crate) changes: Vec<String>,
    /// The computer, when Linux can't see it by itself.
    pub(crate) hardware: Option<Hardware>,
}

impl Handover {
    /// Fills the file that the live ISO reserves.
    ///
    /// # Errors
    ///
    /// Fails when the config doesn't fit.
    pub(crate) fn to_reserved(&self) -> Result<Vec<u8>, Diagnostic> {
        let mut bytes = MARK.to_vec();
        bytes.extend(self.to_json().as_bytes());
        if bytes.len() >= SPACE {
            let message = "The config is too large for the USB stick. It can have up to 1 MB.";
            return Err(Diagnostic::general("config_too_large", message.to_owned()));
        }
        bytes.resize(SPACE, b'\n');
        Ok(bytes)
    }

    pub(crate) fn to_json(&self) -> String {
        // It only holds text, numbers, lists and maps with text keys, which always convert.
        serde_json::to_string(self).expect("a handover converts to JSON")
    }
}

/// Reads a reserved file. Returns `None` when nothing was handed over.
///
/// # Errors
///
/// Fails when it isn't readable by this version.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn from_reserved(bytes: &[u8]) -> Result<Option<Handover>, Diagnostic> {
    let text = bytes.strip_prefix(MARK).unwrap_or_default().trim_ascii();
    if text.is_empty() {
        return Ok(None);
    }
    from_json(text).map(Some)
}

/// Reads a handover.
///
/// # Errors
///
/// Fails when it's from another version, which can mean something else by the same words.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn from_json(text: &[u8]) -> Result<Handover, Diagnostic> {
    const OWN: &str = env!("CARGO_PKG_VERSION");
    #[derive(Deserialize)]
    struct Version {
        version: String,
    }
    // Parser errors may quote secrets, so they aren't repeated.
    let version = serde_json::from_slice(text).map(|found: Version| found.version);
    let handover = serde_json::from_slice(text);
    match (version, handover) {
        (Ok(version), Ok(handover)) if version == OWN => Ok(handover),
        (Ok(version), _) if version != OWN => {
            let message = format!(
                "The config was prepared by tuxsculpt {version}, and this toolbox has tuxsculpt {OWN}."
            );
            Err(Diagnostic::general("other_version", message)
                .fix("Use the same version for both, then prepare it again."))
        }
        _ => {
            let message = "Couldn't read the config that was prepared.".to_owned();
            Err(Diagnostic::general("invalid_handover", message).fix("Prepare it again."))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    pub(crate) fn handover() -> Handover {
        Handover {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            way: Way::Usb,
            config: serde_json::from_value(json!({ "distro": { "name": "arch" } })).unwrap(),
            secrets: BTreeMap::from([("me".to_owned(), "hunter2".to_owned())]),
            agreed: vec!["--yes".to_owned()],
            changes: Vec::new(),
            hardware: None,
        }
    }

    #[test]
    fn what_is_written_can_be_read_again() {
        let bytes = handover().to_reserved().unwrap();
        assert_eq!(bytes.len(), SPACE);
        assert!(from_reserved(&bytes).unwrap() == Some(handover()));
    }

    #[test]
    fn an_iso_that_nobody_changed_has_nothing() {
        let mut bytes = MARK.to_vec();
        bytes.resize(SPACE, b'\n');
        assert!(from_reserved(&bytes).unwrap().is_none());
        assert!(from_reserved(b"").unwrap().is_none());
    }

    #[test]
    fn a_config_that_does_not_fit_is_refused() {
        let mut large = handover();
        large.agreed = vec!["a".repeat(SPACE)];
        assert_eq!(large.to_reserved().unwrap_err().code, "config_too_large");
    }

    #[test]
    fn other_versions_and_damaged_files_are_refused_without_showing_secrets() {
        let mut other = handover();
        other.version = "0.9.0".to_owned();
        let problem = from_json(other.to_json().as_bytes()).err().unwrap();
        assert_eq!(problem.code, "other_version");
        let damaged = handover().to_json().replace("\"usb\"", "\"hunter2\"");
        let problem = from_json(damaged.as_bytes()).err().unwrap();
        assert_eq!(problem.code, "invalid_handover");
        assert!(!format!("{problem:?}").contains("hunter2"));
    }
}
