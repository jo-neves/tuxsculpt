//! Problems found in a config, in one stable format for people and programs.

use serde::Serialize;
use serde_with::skip_serializing_none;

/// How serious a [`Diagnostic`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    /// The config can't be used until this is fixed.
    Error,
    /// The config works, but the user should know about this.
    Warning,
}

/// A problem, where it is, and how to fix it.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// How serious it is.
    pub severity: Severity,
    /// A stable identifier that programs can rely on.
    pub code: &'static str,
    /// The config file it's in, when there's more than the merged config to look at.
    pub file: Option<String>,
    /// The field it's about, such as `disk.target`.
    pub path: Option<String>,
    /// What's wrong.
    pub message: String,
    /// What to do about it.
    pub fix: Option<String>,
}

impl Diagnostic {
    /// Creates an error about a config field.
    #[must_use]
    pub fn error(code: &'static str, path: &str, message: String) -> Self {
        Self {
            severity: Severity::Error,
            code,
            file: None,
            path: Some(path.to_owned()),
            message,
            fix: None,
        }
    }

    /// Creates a warning about a config field.
    #[must_use]
    pub fn warning(code: &'static str, path: &str, message: String) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(code, path, message)
        }
    }

    /// Creates an error that isn't about a config field.
    #[must_use]
    pub fn general(code: &'static str, message: String) -> Self {
        Self {
            path: None,
            ..Self::error(code, "", message)
        }
    }

    /// Adds what to do about it.
    #[must_use]
    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// Adds the config file it's in.
    #[must_use]
    pub fn in_file(mut self, file: &str) -> Self {
        self.file = Some(file.to_owned());
        self
    }

    /// Returns whether the config can't be used until this is fixed.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}
