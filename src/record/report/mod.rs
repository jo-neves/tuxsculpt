//! Collects what's needed to find out what went wrong into 1 archive, without secrets and personal
//! details. Nothing is ever uploaded.

mod archive;
mod personal;

use std::{io, path::Path};

use jiff::Timestamp;
use serde::Serialize;
use serde_json::{Value, json};

use super::redact::Redactor;
use crate::{config::Config, detect::Hardware, diagnostic::Diagnostic, plan::Plan};

/// Where to send a report.
pub(crate) const ISSUE_FORM: &str =
    "https://github.com/jo-neves/tuxsculpt/issues/new?template=problem.yml";

/// What an install left behind. Whatever is missing has a reason.
pub(crate) struct Records {
    pub(crate) log: Result<String, String>,
    pub(crate) journal: Result<Value, String>,
    pub(crate) crash: Option<String>,
    /// The config it used.
    pub(crate) config: Option<Config>,
    /// The computer, before anything was changed.
    pub(crate) hardware: Option<Hardware>,
}

impl Records {
    pub(crate) fn missing(reason: &str) -> Self {
        Self {
            log: Err(reason.to_owned()),
            journal: Err(reason.to_owned()),
            crash: None,
            config: None,
            hardware: None,
        }
    }
}

/// Everything that can go in a report. Whatever is missing has a reason.
pub(crate) struct Parts {
    /// The log of the last install.
    pub(crate) log: Result<String, String>,
    /// The steps it finished.
    pub(crate) journal: Result<Value, String>,
    /// The config and the computer of that install. Their details may be in its log.
    pub(crate) used: (Option<Config>, Option<Hardware>),
    /// The text of a crash file.
    pub(crate) crash: Result<String, String>,
    /// Where the config came from.
    pub(crate) sources: Vec<String>,
    /// The merged config.
    pub(crate) config: Result<Config, String>,
    /// The plan.
    pub(crate) plan: Result<Plan, String>,
    /// The computer.
    pub(crate) hardware: Result<Hardware, String>,
    /// Problems in the config.
    pub(crate) problems: Vec<Diagnostic>,
}

/// A report that was saved.
#[derive(Debug, Serialize)]
pub(crate) struct Report {
    /// The archive.
    pub(crate) path: String,
    /// The files in it.
    pub(crate) files: Vec<File>,
    /// What could have been in it.
    pub(crate) missing: Vec<Missing>,
    /// Where to send it.
    pub(crate) send_to: &'static str,
}

/// A file in a report.
#[derive(Debug, Serialize)]
pub(crate) struct File {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    #[serde(skip)]
    text: String,
}

/// A part that a report doesn't have.
#[derive(Debug, Serialize)]
pub(crate) struct Missing {
    pub(crate) name: &'static str,
    pub(crate) reason: String,
}

/// Saves a report to `path`, which must not exist yet.
///
/// # Errors
///
/// Fails when the archive can't be written.
pub(crate) fn save(parts: Parts, path: &Path) -> io::Result<Report> {
    let values = personal::details(
        &parts.sources,
        [parts.config.as_ref().ok(), parts.used.0.as_ref()],
        [parts.hardware.as_ref().ok(), parts.used.1.as_ref()],
    );
    let mut builder = Builder {
        redactor: Redactor::new(values),
        files: Vec::new(),
        missing: Vec::new(),
    };
    let about = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "created": Timestamp::now(),
    });
    builder.json("about.json", "The tuxsculpt version and the OS", Ok(about));
    match parts.crash {
        Ok(text) => {
            let text = builder.redactor.text(&text);
            builder.add("crash.txt", "Where tuxsculpt crashed", text);
        }
        Err(reason) => builder.skip("crash.txt", reason),
    }
    match parts.log {
        Ok(text) => {
            let text = builder.redactor.text(&text);
            builder.add("log.txt", "What the last install did", text);
        }
        Err(reason) => builder.skip("log.txt", reason),
    }
    builder.json("journal.json", "The steps it finished", parts.journal);
    builder.json("config.json", "Your config", value(parts.config));
    builder.json("plan.json", "The steps of the install", value(parts.plan));
    if !parts.problems.is_empty() {
        let problems = value(Ok(parts.problems));
        builder.json("problems.json", "Problems in your config", problems);
    }
    builder.json(
        "hardware.json",
        "The computer's hardware",
        value(parts.hardware),
    );

    archive::write(path, &builder.files)?;
    Ok(Report {
        path: path.display().to_string(),
        files: builder.files,
        missing: builder.missing,
        send_to: ISSUE_FORM,
    })
}

struct Builder {
    redactor: Redactor,
    files: Vec<File>,
    missing: Vec<Missing>,
}

impl Builder {
    fn json(
        &mut self,
        name: &'static str,
        description: &'static str,
        value: Result<Value, String>,
    ) {
        match value {
            Ok(mut value) => {
                self.redactor.json(&mut value);
                self.add(name, description, format!("{value:#}\n"));
            }
            Err(reason) => self.skip(name, reason),
        }
    }

    fn add(&mut self, name: &'static str, description: &'static str, text: String) {
        self.files.push(File {
            name,
            description,
            text,
        });
    }

    fn skip(&mut self, name: &'static str, reason: String) {
        self.missing.push(Missing { name, reason });
    }
}

fn value<T: Serialize>(part: Result<T, String>) -> Result<Value, String> {
    serde_json::to_value(part?).map_err(|error| format!("It couldn't be converted: {error}."))
}
