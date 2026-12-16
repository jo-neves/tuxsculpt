//! Rules about fields that depend on each other, which serde can't express.

use serde::{Deserialize, Deserializer, de::Error};

/// A section with rules that involve more than one field.
///
/// A config can be a layer, so a rule only applies when every field it needs is set.
pub(super) trait Check {
    /// Returns what to change when the fields don't fit together.
    fn check(&self) -> Result<(), &'static str>;
}

/// Reads an optional section and checks its rules.
pub(super) fn deserialize_checked<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Check,
{
    let section = Option::<T>::deserialize(deserializer)?;
    if let Some(section) = &section {
        section.check().map_err(D::Error::custom)?;
    }
    Ok(section)
}
