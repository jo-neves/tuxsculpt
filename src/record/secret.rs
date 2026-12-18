//! The values of secrets, so that they can be kept out of logs, crash files and reports.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, PoisonError, RwLock},
};

use super::redact::SecretFilter;
use crate::config::text::SecretRef;

static KNOWN: LazyLock<RwLock<(Vec<String>, SecretFilter)>> = LazyLock::new(|| {
    let secrets: Vec<_> = from_environment().into_values().collect();
    let filter = SecretFilter::new(&secrets);
    RwLock::new((secrets, filter))
});

/// Returns the secrets in the environment by name.
pub(crate) fn from_environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name
                .to_string_lossy()
                .strip_prefix(SecretRef::VARIABLE_PREFIX)?
                .to_owned();
            Some((name, value.to_string_lossy().into_owned()))
        })
        .collect()
}

/// Hides more values from now on.
#[cfg(target_os = "linux")]
pub(crate) fn never_show(secrets: impl IntoIterator<Item = String>) {
    let mut known = KNOWN.write().unwrap_or_else(PoisonError::into_inner);
    known.0.extend(secrets);
    known.1 = SecretFilter::new(&known.0);
}

/// Returns every known secret.
pub(super) fn values() -> Vec<String> {
    let known = KNOWN.read().unwrap_or_else(PoisonError::into_inner);
    known.0.clone()
}

/// Replaces every secret in `text`.
pub(crate) fn hide(text: &str) -> String {
    let known = KNOWN.read().unwrap_or_else(PoisonError::into_inner);
    known.1.hide(text)
}
