//! The commands that install a system, or check whether this computer can.

use std::path::PathBuf;

use clap::{Args, ValueEnum};

use super::{ConfigArgs, INVALID, Reply, plan_config, text, with_note};
#[cfg(not(target_os = "linux"))]
use crate::diagnostic::Diagnostic;

/// The user stopped it.
#[cfg(target_os = "linux")]
const CANCELLED: u8 = 8;
/// Another tuxsculpt is running.
#[cfg(target_os = "linux")]
const LOCKED: u8 = 9;

#[derive(Debug, Args)]
#[expect(clippy::struct_excessive_bools, reason = "each one is a flag")]
pub(super) struct ApplyArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(
        short,
        long = "config",
        value_name = "CONFIG",
        required_unless_present = "resume"
    )]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    set: Vec<String>,
    /// Only show the plan. Changes nothing.
    #[arg(long, conflicts_with = "resume")]
    dry_run: bool,
    /// Agree to install.
    #[arg(long)]
    yes: bool,
    /// Agree to lose the data that the plan erases.
    #[arg(long)]
    i_understand_data_risk: bool,
    /// Agree to run the scripts in the config.
    #[arg(long)]
    allow_scripts: bool,
    /// Stop if the plan isn't this one anymore.
    #[arg(long, value_name = "ID")]
    plan_id: Option<String>,
    /// Continue an interrupted install.
    #[arg(long)]
    resume: bool,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    secrets_file: Option<PathBuf>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
}

#[derive(Debug, Args)]
pub(super) struct PreflightArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE")]
    set: Vec<String>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    /// For people.
    Text,
    /// One JSON object on each line.
    Json,
}

pub(super) fn apply(args: ApplyArgs, json: bool) -> Reply {
    if args.dry_run {
        let (result, note) = plan_config(&ConfigArgs {
            config: args.config,
            set: args.set,
            hardware: None,
        });
        let reply = match result {
            Ok(plan) => Reply::result(json, &plan, text::plan),
            Err(problems) => Reply::failure(json, &problems, INVALID),
        };
        return with_note(reply, &note);
    }
    run(&args, json)
}

#[cfg(not(target_os = "linux"))]
fn run(_args: &ApplyArgs, json: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn preflight(_args: &PreflightArgs, json: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
fn unsupported_host(json: bool) -> Reply {
    let problem = Diagnostic::general(
        "unsupported_host",
        "Systems can only be installed from Linux so far.".to_owned(),
    )
    .fix("Run this on the computer you're installing, from a Linux live system.");
    Reply::failure(json, &[problem], super::UNSUPPORTED_HOST)
}

#[cfg(target_os = "linux")]
pub(super) use linux::preflight;
#[cfg(target_os = "linux")]
use linux::run;

#[cfg(target_os = "linux")]
mod linux {
    use serde_json::json;

    use super::{ApplyArgs, CANCELLED, INVALID, LOCKED, LogFormat, PreflightArgs, Reply, text};
    use crate::{
        cli::{FAILED, NEEDS_CONFIRMATION, NOT_READY, inputs::SystemInputs, to_json},
        config::{Config, layers},
        diagnostic::Diagnostic,
        exec::{self, Format, Reason, Request, Secrets, Stop},
    };

    pub(super) fn run(args: &ApplyArgs, json: bool) -> Reply {
        let config = match load(&args.config, &args.set) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let agreed = [
            (args.yes, "--yes"),
            (args.i_understand_data_risk, "--i-understand-data-risk"),
            (args.allow_scripts, "--allow-scripts"),
        ];
        let result = exec::apply(&Request {
            config: config.as_ref(),
            resume: args.resume,
            plan_id: args.plan_id.as_deref(),
            agreed: agreed
                .into_iter()
                .filter_map(|(is_set, flag)| is_set.then_some(flag))
                .collect(),
            secrets: &secrets,
            install_tools: args.auto_install_tools,
            format: match args.log_format {
                LogFormat::Text => Format::Text,
                LogFormat::Json => Format::Json,
            },
        });
        match result {
            Ok(installed) => Reply::result(json, &installed, text::installed),
            Err(stop) => stopped(&stop, json),
        }
    }

    pub(in crate::cli) fn preflight(args: &PreflightArgs, json: bool) -> Reply {
        let config = match load(&args.config, &args.set) {
            Ok(config) => config.unwrap_or_default(),
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        match exec::check_computer(&config, args.auto_install_tools) {
            Ok(()) => Reply::result(json, &json!({ "problems": [] }), |_| {
                "This computer is ready for the install.\n".to_owned()
            }),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Loads the config. Returns `None` when there's none, which only continuing an install allows.
    fn load(config: &[String], set: &[String]) -> Result<Option<Config>, Diagnostic> {
        if config.is_empty() && set.is_empty() {
            return Ok(None);
        }
        layers::load(config, set, &SystemInputs).map(Some)
    }

    fn stopped(stop: &Stop, json: bool) -> Reply {
        let code = match stop.reason {
            Reason::InvalidConfig => INVALID,
            Reason::NotReady => NOT_READY,
            Reason::Failed => FAILED,
            Reason::NeedsConfirmation => NEEDS_CONFIRMATION,
            Reason::Cancelled => CANCELLED,
            Reason::Locked => LOCKED,
        };
        let Some(log) = &stop.log else {
            return Reply::failure(json, &stop.problems, code);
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
            return Reply {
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
        Reply {
            stdout: String::new(),
            stderr,
            code,
        }
    }
}
