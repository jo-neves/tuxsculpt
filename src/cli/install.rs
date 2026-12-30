//! The commands that install a system, or check whether this computer can.

use std::path::PathBuf;

use clap::{Args, ValueEnum};

use super::{ConfigArgs, Reply, host, plan_config, planned, with_note};
#[cfg(target_os = "linux")]
use crate::exec::Format;
use crate::{detect::Host, diagnostic::Diagnostic, plan::Mode};

/// The user stopped it.
#[cfg(target_os = "linux")]
pub(super) const CANCELLED: u8 = 8;
/// tuxsculpt was updated, and the system has to follow first.
#[cfg(target_os = "linux")]
const NEEDS_MIGRATION: u8 = 6;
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
        required_unless_present_any = ["resume", "from_boot_options"]
    )]
    pub(super) config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    pub(super) set: Vec<String>,
    /// Install a system, or change this one. Decided by the config when left out.
    #[arg(long, value_enum)]
    pub(super) mode: Option<ModeArg>,
    /// Only show the plan. Changes nothing.
    #[arg(long, conflicts_with = "resume")]
    dry_run: bool,
    /// Agree to install, or to change the system.
    #[arg(long)]
    yes: bool,
    /// Agree to lose the data that the plan erases.
    #[arg(long)]
    i_understand_data_risk: bool,
    /// Agree to run the scripts in the config.
    #[arg(long)]
    allow_scripts: bool,
    /// Agree to change how the system starts, or something else that can break it.
    #[arg(long)]
    allow_risky_changes: bool,
    /// Agree to replace files that were edited since tuxsculpt wrote them.
    #[arg(long)]
    overwrite_edited_files: bool,
    /// Stop if the plan isn't this one anymore.
    #[arg(long, value_name = "ID")]
    pub(super) plan_id: Option<String>,
    /// Continue an interrupted install or change.
    #[arg(long)]
    pub(super) resume: bool,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    pub(super) secrets_file: Option<PathBuf>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
    /// Choose where the install runs. From Windows and macOS, it's "reboot" when left out.
    #[arg(long, value_enum, conflicts_with_all = ["dry_run", "auto_install_tools"])]
    pub(super) via: Option<Via>,
    /// The toolbox to use, from the same tuxsculpt version: "toolbox.squashfs" for "direct",
    /// "tuxsculpt.iso" for "reboot" and "toolbox-wsl.tar.gz" for "wsl". Downloaded when left out.
    #[arg(long, value_name = "FILE", requires = "via")]
    pub(super) toolbox: Option<PathBuf>,
    /// Keep the secrets in the toolbox until it installs, so that it doesn't ask for them. Only for
    /// "reboot".
    #[arg(long)]
    pub(super) include_secrets: bool,
    /// Read the config's address, and what you agree to, from the boot options. For installs that
    /// start over the network.
    #[arg(long, conflicts_with_all = [
        "config", "set", "mode", "dry_run", "yes", "i_understand_data_risk", "allow_scripts",
        "allow_risky_changes", "overwrite_edited_files", "resume", "via",
    ])]
    pub(super) from_boot_options: bool,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    pub(super) log_format: LogFormat,
}

#[derive(Debug, Args)]
pub(super) struct PreflightArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    pub(super) config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE")]
    pub(super) set: Vec<String>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
}

impl ApplyArgs {
    /// Returns whether it's about changing the running system.
    pub(super) const fn manages(&self) -> bool {
        matches!(self.mode, Some(ModeArg::Manage))
    }

    /// Returns the flags that were given to agree to something.
    pub(super) fn agreed(&self) -> Vec<&'static str> {
        let flags = [
            (self.yes, "--yes"),
            (self.i_understand_data_risk, "--i-understand-data-risk"),
            (self.allow_scripts, "--allow-scripts"),
            (self.allow_risky_changes, "--allow-risky-changes"),
            (self.overwrite_edited_files, "--overwrite-edited-files"),
        ];
        let given = flags.into_iter().filter(|(is_given, _)| *is_given);
        given.map(|(_, flag)| flag).collect()
    }
}

/// Where an install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum Via {
    /// In the toolbox, on a running Linux. Installs to another disk.
    Direct,
    /// In the toolbox, after a restart. From Windows, or macOS on an Intel Mac.
    Reboot,
    /// In the toolbox, in WSL while Windows runs. Installs to a second disk inside the computer.
    Wsl,
}

/// Whether a config is for a new system or for this one.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum ModeArg {
    /// Install a system.
    Install,
    /// Change the system you're using.
    Manage,
}

impl From<ModeArg> for Mode {
    fn from(mode: ModeArg) -> Self {
        match mode {
            ModeArg::Install => Self::Install,
            ModeArg::Manage => Self::Manage,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum LogFormat {
    /// For people.
    Text,
    /// One JSON object on each line.
    Json,
}

#[cfg(target_os = "linux")]
impl From<LogFormat> for Format {
    fn from(format: LogFormat) -> Self {
        match format {
            LogFormat::Text => Self::Text,
            LogFormat::Json => Self::Json,
        }
    }
}

pub(super) fn apply(args: ApplyArgs, json: bool, verbose: bool) -> Reply {
    if args.dry_run {
        let (result, note) = plan_config(&ConfigArgs {
            config: args.config,
            set: args.set,
            hardware: None,
            mode: args.mode,
        });
        return with_note(planned(result, json), &note);
    }
    if Host::current().is_some() {
        return host::apply(&args, json);
    }
    run(&args, json, verbose)
}

/// Checks that this computer can run an install.
pub(super) fn preflight(args: &PreflightArgs, json: bool) -> Reply {
    if Host::current().is_some() {
        return host::preflight(args, json);
    }
    check(args, json)
}

#[cfg(not(target_os = "linux"))]
fn run(_args: &ApplyArgs, json: bool, _verbose: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
fn check(_args: &PreflightArgs, json: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn unsupported_host(json: bool) -> Reply {
    let problem = Diagnostic::general("unsupported_host", "This only works on Linux.".to_owned())
        .fix("Start this computer with a USB stick from \"tuxsculpt make-usb\".");
    Reply::failure(json, &[problem], super::UNSUPPORTED_HOST)
}

#[cfg(target_os = "linux")]
pub(super) use linux::{agree, agree_and_apply, exit_code, from_wizard, nothing_changed, stopped};
#[cfg(target_os = "linux")]
use linux::{check, run};

/// Returns the problem for a config the wizard couldn't save.
pub(super) fn not_saved(error: &std::io::Error) -> Diagnostic {
    let message = format!("Couldn't save the config: {error}.");
    Diagnostic::general("config_not_saved", message)
        .fix("Run the wizard in a folder you can write to.")
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{ffi::OsString, path::Path, thread, time::Duration};

    use serde_json::json;

    use super::{
        ApplyArgs, CANCELLED, LOCKED, LogFormat, ModeArg, NEEDS_MIGRATION, PreflightArgs, Reply,
        Via, not_saved,
    };
    use crate::{
        cli::{
            FAILED, INVALID, NEEDS_CONFIRMATION, NOT_READY, UNSUPPORTED_HOST, boot_options,
            consent::{ask, ask_secret, consent},
            inputs::SystemInputs,
            text, to_json,
        },
        config::{Config, layers},
        diagnostic::Diagnostic,
        exec::{self, Format, Reason, Request, Stop},
        plan::{Mode, Plan},
        readiness::Secrets,
        wizard::Draft,
    };

    const MAX_ATTEMPTS: u32 = 6;
    const FIRST_DELAY: Duration = Duration::from_secs(2);

    /// Installs the config in `args`, or continues an install.
    pub(super) fn run(args: &ApplyArgs, json: bool, verbose: bool) -> Reply {
        if args.from_boot_options {
            return from_boot_options(args, json);
        }
        if matches!(args.via, Some(Via::Reboot | Via::Wsl)) || args.include_secrets {
            let message = "This only works from Windows and macOS.".to_owned();
            let problem = Diagnostic::general("unsupported_host", message)
                .fix("On Linux, use \"--via direct\", or no \"--via\" at all.");
            return Reply::failure(json, &[problem], UNSUPPORTED_HOST);
        }
        if args.via.is_some() && matches!(args.mode, Some(ModeArg::Manage)) {
            let message = "The toolbox can only install a system, not change this one.".to_owned();
            let problem = Diagnostic::general("usage", message)
                .fix("Remove \"--via\" and \"--toolbox\", or use \"--mode install\".");
            return Reply::failure(json, &[problem], INVALID);
        }
        let config = match load(&args.config, &args.set) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let request = Request {
            config: config.as_ref(),
            mode: args.mode.map(Mode::from),
            resume: args.resume,
            plan_id: args.plan_id.as_deref(),
            agreed: args.agreed(),
            secrets: &secrets,
            install_tools: args.auto_install_tools,
            hardware: None,
            format: args.log_format.into(),
        };
        if args.via.is_some() {
            return in_toolbox(args, &request, json, verbose);
        }
        match exec::apply(&request) {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Installs inside the toolbox, which prints the results itself.
    fn in_toolbox(args: &ApplyArgs, request: &Request, json: bool, verbose: bool) -> Reply {
        let mut options: Vec<OsString> = request.agreed.iter().map(OsString::from).collect();
        if request.resume {
            options.push("--resume".into());
            let id = request.plan_id.map(|id| ["--plan-id".into(), id.into()]);
            options.extend(id.into_iter().flatten());
        }
        if json {
            options.push("--json".into());
        }
        if verbose {
            options.push("--verbose".into());
        }
        if matches!(args.log_format, LogFormat::Json) {
            options.extend(["--log-format".into(), "json".into()]);
        }
        let mut files = Vec::new();
        if let Some(file) = &args.secrets_file {
            // It was read already, so it's there.
            let file = std::path::absolute(file).unwrap_or_else(|_| file.clone());
            options.extend(["--secrets-file".into(), file.clone().into()]);
            files.push(file);
        }
        match exec::toolbox::apply(request, args.toolbox.as_deref(), options, &files) {
            Ok(code) => Reply {
                stdout: String::new(),
                stderr: String::new(),
                code,
            },
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Installs what the boot options ask for. They also say what's agreed to, because nobody is
    /// there to ask.
    fn from_boot_options(args: &ApplyArgs, json: bool) -> Reply {
        let options = match std::fs::read_to_string("/proc/cmdline") {
            Ok(line) => boot_options::parse(&line),
            Err(error) => {
                let message = format!("Couldn't read the boot options: {error}.");
                Err(Diagnostic::general("missing_boot_option", message))
            }
        };
        let options = match options {
            Ok(options) => options,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let config = match load_with_retries(&[options.config]) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let agreed = [
            // Asking for an install in the boot options agrees to it.
            (true, "--yes"),
            (options.accepts_data_risk, "--i-understand-data-risk"),
            (options.allows_scripts, "--allow-scripts"),
        ];
        let result = exec::apply(&Request {
            config: config.as_ref(),
            mode: Some(Mode::Install),
            resume: false,
            plan_id: args.plan_id.as_deref(),
            agreed: agreed
                .into_iter()
                .filter_map(|(is_set, flag)| is_set.then_some(flag))
                .collect(),
            secrets: &secrets,
            install_tools: args.auto_install_tools,
            hardware: None,
            format: args.log_format.into(),
        });
        match result {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Installs what the wizard made. Asks for each consent and secret the plan needs, then
    /// does what "apply" does.
    pub(in crate::cli) fn from_wizard(mut draft: Draft, save_to: &Path, given: Secrets) -> Reply {
        let Some(plan) = draft.plan().cloned() else {
            return Reply::failure(false, draft.problems(), INVALID);
        };
        // Saved first, so a stopped install can be continued with it.
        let file = match draft.keep(save_to) {
            Ok(file) => file.display().to_string(),
            Err(error) => return Reply::failure(false, &[not_saved(&error)], FAILED),
        };
        let config = match load(std::slice::from_ref(&file), &[]) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(false, &[problem], INVALID),
        };
        // Printed at once, because the questions below are about it.
        println!("The config is in {file}.");
        let other_way = format!("Install with \"tuxsculpt apply -c {file}\".");
        agree_and_apply(&plan, config.as_ref(), other_way, given, Vec::new())
            .unwrap_or_else(nothing_changed)
    }

    /// Returns the reply for a user who didn't agree.
    pub(in crate::cli) fn nothing_changed() -> Reply {
        Reply::success("Nothing was changed.\n".to_owned())
    }

    /// Asks for each consent and secret that the plan needs and that isn't in `agreed` or `secrets`,
    /// then does what "apply" does. `other_way` says how to do it when the questions can't be answered.
    /// Returns `None` when the user didn't agree, so that nobody takes that for a finished install.
    pub(in crate::cli) fn agree_and_apply(
        plan: &Plan,
        config: Option<&Config>,
        other_way: String,
        mut secrets: Secrets,
        agreed: Vec<&'static str>,
    ) -> Option<Reply> {
        let agreed = match agree(plan, other_way, &mut secrets, agreed) {
            Ok(agreed) => agreed?,
            Err(reply) => return Some(reply),
        };
        let result = exec::apply(&Request {
            config,
            mode: Some(plan.mode),
            resume: false,
            plan_id: Some(&plan.plan_id),
            agreed,
            secrets: &secrets,
            install_tools: false,
            hardware: None,
            format: Format::Text,
        });
        Some(match result {
            Ok(outcome) => Reply::result(false, &outcome, text::outcome),
            Err(stop) => stopped(&stop, false),
        })
    }

    /// Asks for what the plan needs, as [`consent`] does. Fails with what to print when the questions
    /// can't be answered.
    pub(in crate::cli) fn agree(
        plan: &Plan,
        other_way: String,
        secrets: &mut Secrets,
        agreed: Vec<&'static str>,
    ) -> Result<Option<Vec<&'static str>>, Reply> {
        consent(plan, agreed, Some(secrets), ask, ask_secret).map_err(|error| {
            let message = format!("Couldn't read your answer: {error}.");
            let problem = Diagnostic::general("terminal", message).fix(other_way);
            Reply::failure(false, &[problem], FAILED)
        })
    }

    pub(super) fn check(args: &PreflightArgs, json: bool) -> Reply {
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

    /// Loads a config from the web. The network may need a moment after this computer started, so it
    /// tries again, and waits twice as long each time.
    fn load_with_retries(config: &[String]) -> Result<Option<Config>, Diagnostic> {
        let mut delay = FIRST_DELAY;
        for _ in 1..MAX_ATTEMPTS {
            match load(config, &[]) {
                Err(problem) if problem.code == "download_failed" => {
                    eprintln!("{} Trying again…", problem.message);
                    thread::sleep(delay);
                    delay *= 2;
                }
                result => return result,
            }
        }
        load(config, &[])
    }

    pub(in crate::cli) fn exit_code(reason: Reason) -> u8 {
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

    /// Explains why an install or a change stopped, or why it didn't start.
    pub(in crate::cli) fn stopped(stop: &Stop, json: bool) -> Reply {
        let code = exit_code(stop.reason);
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
