//! Plain-language help for every option.

use serde::Serialize;
use serde_with::skip_serializing_none;

use super::{Catalog, MONOSPACE, entries_for, options::schema_options};
use crate::config::system::DistroName;

/// Options that need a reinstall to change. Includes everything below them.
pub(crate) const FIXED_AFTER_INSTALL: [&str; 7] = [
    "disk",
    "encryption",
    "distro.name",
    "init",
    // It decides whether the swap partition is encrypted.
    "privacy.amnesic.swap",
    "system_libs.libc",
    "gentoo.hardened",
];
/// Options that can change later, but could stop the system from starting.
pub(crate) const RISKY_TO_CHANGE: [&str; 4] = [
    "boot.loader",
    "graphics.policy",
    "graphics.gpus",
    "kernel.build",
];

/// Help for one option.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Explanation {
    /// The option's full path.
    pub path: String,
    /// What it is.
    pub summary: String,
    /// More about it.
    pub details: Option<String>,
    /// Who should pick it.
    pub pick_if: Option<String>,
    /// Something to know before picking it.
    pub warning: Option<String>,
    /// It suits someone who isn't sure what to pick.
    pub recommended: bool,
    /// It can't change without reinstalling.
    pub fixed_after_install: bool,
    /// It can change, but the system may not start afterwards.
    pub risky_to_change: bool,
    /// The distros it's available on, when it's something to install.
    pub distros: Option<Vec<DistroName>>,
    /// The values it accepts, when there's a fixed list.
    pub values: Vec<ValueHelp>,
}

/// A value an option accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValueHelp {
    /// What to write in the config.
    pub value: String,
    /// What it is.
    pub summary: String,
    /// It suits someone who isn't sure what to pick.
    pub recommended: bool,
}

/// Why an option couldn't be explained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplainError {
    /// No option has this name. Holds the closest one, if any is close.
    Unknown(Option<String>),
    /// Several options end with this name.
    Ambiguous(Vec<String>),
}

/// Explains an option, by its full path or by its last name if only one option has it.
///
/// # Errors
///
/// Fails when no option or several options match.
pub fn explain(query: &str) -> Result<Explanation, ExplainError> {
    if let Some(explanation) = exact(query) {
        return Ok(explanation);
    }
    let suffix = format!(".{query}");
    let mut matches: Vec<_> = super::option_paths()
        .filter(|path| path.ends_with(&suffix))
        .collect();
    matches.sort_unstable();
    match matches.as_slice() {
        [] => Err(ExplainError::Unknown(
            crate::text::closest(query, super::option_paths()).map(str::to_owned),
        )),
        [path] => exact(path).ok_or(ExplainError::Unknown(None)),
        _ => Err(ExplainError::Ambiguous(
            matches.into_iter().map(str::to_owned).collect(),
        )),
    }
}

fn exact(path: &str) -> Option<Explanation> {
    let option = schema_options().get(path);
    let entry = Catalog::get().entry(path);
    if option.is_none() && entry.is_none() {
        return None;
    }
    let summary = entry
        .and_then(|entry| entry.summary.clone())
        .or_else(|| option.map(|option| option.summary.clone()))
        .unwrap_or_default();
    Some(Explanation {
        path: path.to_owned(),
        summary,
        details: entry.and_then(|entry| entry.details.clone()),
        pick_if: entry.and_then(|entry| entry.pick_if.clone()),
        warning: entry.and_then(|entry| entry.warning.clone()),
        recommended: Catalog::get().recommends(path),
        fixed_after_install: is_below(path, &FIXED_AFTER_INSTALL),
        risky_to_change: is_below(path, &RISKY_TO_CHANGE),
        distros: entry.map(super::Entry::distros),
        values: option
            .map_or_default(|option| values(path, &option.values))
            .into_iter()
            .chain(catalog_values(path))
            .collect(),
    })
}

fn values(path: &str, names: &[String]) -> Vec<ValueHelp> {
    names
        .iter()
        .map(|name| {
            let path = format!("{path}.{name}");
            ValueHelp {
                value: name.clone(),
                summary: schema_options()
                    .get(&path)
                    .map_or_default(|option| option.summary.clone()),
                recommended: Catalog::get().recommends(&path),
            }
        })
        .collect()
}

/// Returns the catalog IDs an option accepts, such as the apps in `apps.catalog`.
fn catalog_values(path: &str) -> impl Iterator<Item = ValueHelp> {
    let is_monospace = path == MONOSPACE;
    let path = entries_for(path);
    Catalog::get()
        .children(path)
        .filter(move |(_, entry)| !is_monospace || entry.monospace.is_some())
        .filter_map(move |(id, entry)| {
            // Entries without their own summary are values from the schema, which are already listed.
            Some(ValueHelp {
                value: id.to_owned(),
                summary: entry.summary.clone()?,
                recommended: Catalog::get().recommends(&format!("{path}.{id}")),
            })
        })
}

/// Returns whether an option is one of `parents`, or below one.
pub(crate) fn is_below(path: &str, parents: &[&str]) -> bool {
    parents.iter().any(|parent| {
        path.strip_prefix(parent)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}
