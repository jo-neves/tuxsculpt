//! The installed system, when the wizard changes one instead of installing.

use serde_json::Value;

use super::text::Text;
use crate::{
    config::Config,
    diagnostic::Diagnostic,
    plan::{Plan, changed_options},
};

/// Plans the change to a config.
type Planner = Box<dyn Fn(&Config) -> Result<Plan, Vec<Diagnostic>>>;

/// A system to change, and what's known about it.
pub(crate) struct System {
    pub(crate) planner: Planner,
    /// The config that was applied last.
    pub(crate) config: Config,
    /// When it was installed and changed last, for people.
    pub(crate) installed: String,
    pub(crate) changed: Option<String>,
    pub(crate) drift: Vec<(Outside, Vec<String>)>,
}

/// Something that changed outside `tuxsculpt`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outside {
    PackagesAdded,
    PackagesRemoved,
    ServicesOn,
    ServicesOff,
    Files,
}

impl Outside {
    #[cfg(test)]
    pub(super) const ALL: [Self; 5] = [
        Self::PackagesAdded,
        Self::PackagesRemoved,
        Self::ServicesOn,
        Self::ServicesOff,
        Self::Files,
    ];

    /// Returns the key of its words.
    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::PackagesAdded => "drift-packages-added",
            Self::PackagesRemoved => "drift-packages-removed",
            Self::ServicesOn => "drift-services-on",
            Self::ServicesOff => "drift-services-off",
            Self::Files => "drift-files",
        }
    }
}

impl System {
    /// Returns the lines of the overview.
    pub(super) fn overview(&self, text: &Text) -> Vec<String> {
        let mut lines = vec![text.with("overview-installed", &[("time", &self.installed)])];
        if let Some(changed) = &self.changed {
            lines.push(text.with("overview-changed", &[("time", changed)]));
        }
        lines.push(String::new());
        if self.drift.is_empty() {
            lines.push(format!("✓ {}", text.get("overview-no-drift")));
        } else {
            lines.push(format!("⚠ {}", text.get("overview-drift")));
        }
        for (kind, names) in &self.drift {
            lines.push(format!("  {}", text.get(kind.key())));
            lines.extend(names.iter().map(|name| format!("    {name}")));
        }
        lines.push(String::new());
        lines.push(text.get("overview-next"));
        lines
    }

    /// Returns each option that differs between the system and `config`, with both values.
    pub(super) fn differences(&self, text: &Text, config: &Config) -> Vec<String> {
        let show = |value: Option<Value>| match value {
            None => text.get("value-unset"),
            Some(Value::Bool(true)) => text.get("value-yes"),
            Some(Value::Bool(false)) => text.get("value-no"),
            Some(Value::String(value)) => value,
            Some(value) => value.to_string(),
        };
        let options = changed_options(&self.config, config).into_iter();
        options
            .map(|(path, old, new)| format!("  {path}: {} → {}", show(old), show(new)))
            .collect()
    }
}
