//! What a command prints and its exit code, and what a refusal or an interruption looks like.

use serde::Serialize;
use serde_json::json;

use super::text;
use crate::diagnostic::Diagnostic;
#[cfg(target_os = "linux")]
use crate::exec::{Reason, Stop};

/// The config, or the command itself, is wrong.
pub(super) const INVALID: u8 = 2;
/// This computer isn't ready, or the plan changed.
pub(super) const NOT_READY: u8 = 3;
/// The command failed while it ran.
pub(super) const FAILED: u8 = 4;
/// The user still has to agree to something, or a secret is missing.
pub(super) const NEEDS_CONFIRMATION: u8 = 5;
/// tuxsculpt was updated, and the system has to follow first.
#[cfg(target_os = "linux")]
pub(super) const NEEDS_MIGRATION: u8 = 6;
/// The command doesn't work on this operating system.
pub(super) const UNSUPPORTED_HOST: u8 = 7;
/// The user stopped it.
#[cfg(target_os = "linux")]
pub(super) const CANCELLED: u8 = 8;
/// Another tuxsculpt is running.
#[cfg(target_os = "linux")]
pub(super) const LOCKED: u8 = 9;
/// There's a bug in `tuxsculpt`.
pub(super) const CRASHED: u8 = 10;

/// Problems and the exit code for them.
pub(super) type Refusal = (Vec<Diagnostic>, u8);

/// What a command prints, and its exit code.
pub(super) struct Reply {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) code: u8,
}

impl Reply {
    pub(super) fn success(stdout: String) -> Self {
        Self {
            stdout,
            stderr: String::new(),
            code: 0,
        }
    }

    /// Prints a result as JSON, or as text for people.
    pub(super) fn result<T: Serialize>(
        json: bool,
        value: &T,
        text: impl FnOnce(&T) -> String,
    ) -> Self {
        Self::success(if json { to_json(value) } else { text(value) })
    }

    pub(super) fn failure(json: bool, problems: &[Diagnostic], code: u8) -> Self {
        let (stdout, stderr) = if json {
            (to_json(&json!({ "problems": problems })), String::new())
        } else {
            (String::new(), text::problems(problems))
        };
        Self {
            stdout,
            stderr,
            code,
        }
    }

    /// Explains why a command was refused.
    pub(super) fn refused(json: bool, (problems, code): &Refusal) -> Self {
        Self::failure(json, problems, *code)
    }

    /// Returns the reply for a user who didn't agree.
    pub(super) fn nothing_changed() -> Self {
        Self::success("Nothing was changed.\n".to_owned())
    }

    /// Returns the reply for a command that only Linux has.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn unsupported_host(json: bool) -> Self {
        let problem =
            Diagnostic::general("unsupported_host", "This only works on Linux.".to_owned())
                .fix("Start this computer with a USB stick from \"tuxsculpt make-usb\".");
        Self::failure(json, &[problem], UNSUPPORTED_HOST)
    }

    /// Explains why an install or a change stopped, or why it didn't start.
    #[cfg(target_os = "linux")]
    pub(super) fn stopped(json: bool, stop: &Stop) -> Self {
        let code = exit_code(stop.reason);
        let Some(log) = &stop.log else {
            return Self::failure(json, &stop.problems, code);
        };
        let log = log.display().to_string();
        if json {
            let problems: Vec<_> = stop
                .problems
                .iter()
                .map(|problem| {
                    let mut problem = json!(problem);
                    problem["log"] = json!(log);
                    if problem.get("fix").is_none() {
                        problem["fix"] = json!(text::RESUME);
                    }
                    problem
                })
                .collect();
            return Self {
                stdout: to_json(&json!({ "problems": problems })),
                stderr: String::new(),
                code,
            };
        }
        let mut stderr = text::problems(&stop.problems);
        // While installing, only a problem that resuming can't solve says how to fix it.
        let can_resume = stop.problems.iter().all(|problem| problem.fix.is_none());
        let has_failed = stop.reason == Reason::Failed;
        stderr.push_str(&text::interrupted(has_failed, can_resume, &log));
        Self {
            stdout: String::new(),
            stderr,
            code,
        }
    }
}

/// Returns the exit code for a command that stopped.
#[cfg(target_os = "linux")]
pub(super) fn exit_code(reason: Reason) -> u8 {
    match reason {
        Reason::InvalidConfig => INVALID,
        Reason::NotReady => NOT_READY,
        Reason::Failed => FAILED,
        Reason::NeedsConfirmation => NEEDS_CONFIRMATION,
        Reason::NeedsMigration => NEEDS_MIGRATION,
        Reason::Cancelled => CANCELLED,
        Reason::Locked => LOCKED,
    }
}

/// Returns the problem for a config the wizard couldn't save.
pub(super) fn config_not_saved(error: &std::io::Error) -> Diagnostic {
    let message = format!("Couldn't save the config: {error}.");
    Diagnostic::general("config_not_saved", message)
        .fix("Run the wizard in a folder you can write to.")
}

pub(super) fn to_json(value: &impl Serialize) -> String {
    // Results only hold text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_string_pretty(value).expect("a result converts to JSON");
    format!("{json}\n")
}
