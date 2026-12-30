//! Tells people and programs which step is running, on standard error.

use std::{
    io::{self, Write as _},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{diagnostic::Diagnostic, plan::Step};

/// How progress is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// For people.
    Text,
    /// One JSON object on each line.
    Json,
}

/// Prints each step of an install.
pub(super) struct Progress {
    pub(super) format: Format,
    pub(super) total: usize,
}

impl Progress {
    pub(super) fn started(&self, number: usize, step: &Step) {
        tracing::info!(step = step.id, number, "Started a step");
        let total = self.total;
        match self.format {
            Format::Text => print(&format!("[{number}/{total}] {}", step.description)),
            Format::Json => print_event(&json!({
                "event": "step_started",
                "step": step.id,
                "description": step.description,
                "number": number,
                "total": total,
            })),
        }
    }

    pub(super) fn done(&self, step: &Step, duration: Duration) {
        let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        tracing::info!(step = step.id, duration_ms, "Finished a step");
        if self.format == Format::Json {
            print_event(&json!({
                "event": "step_done",
                "step": step.id,
                "duration_ms": duration_ms,
            }));
        }
    }

    pub(super) fn failed(&self, step: &Step, problem: &Diagnostic) {
        tracing::error!(
            step = step.id,
            code = problem.code,
            reason = problem.message,
            "A step failed"
        );
        if self.format == Format::Json {
            print_event(&json!({ "event": "error", "step": step.id, "problem": problem }));
        }
    }
}

/// Says that the rest happens after a restart.
pub(super) fn needs_restart(format: Format) {
    if format == Format::Json {
        print_event(&json!({ "event": "reboot_required" }));
    }
}

fn print_event(event: &Value) {
    print(&event.to_string());
}

fn print(line: &str) {
    // An install doesn't stop because nobody reads its progress.
    let _ = writeln!(io::stderr(), "{line}");
}
