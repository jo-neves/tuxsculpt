//! The commands that install a system, or check whether this computer can.

use std::path::PathBuf;

use clap::{Args, ValueEnum};

use super::{ConfigArgs, Reply, plan_config, planned, with_note};
#[cfg(target_os = "linux")]
use crate::exec::Format;
use crate::{diagnostic::Diagnostic, plan::Mode};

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
        required_unless_present_any = ["resume", "from_boot_options"]
    )]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    set: Vec<String>,
    /// Install a system, or change this one. Decided by the config when left out.
    #[arg(long, value_enum)]
    mode: Option<ModeArg>,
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
    plan_id: Option<String>,
    /// Continue an interrupted install or change.
    #[arg(long)]
    resume: bool,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    secrets_file: Option<PathBuf>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
    /// Install without installing anything on this system first.
    #[arg(long, value_enum, requires = "toolbox", conflicts_with_all = ["dry_run", "auto_install_tools"])]
    via: Option<Route>,
    /// The toolbox to use, "toolbox.squashfs" of the same tuxsculpt version.
    #[arg(long, value_name = "FILE", requires = "via")]
    toolbox: Option<PathBuf>,
    /// Read the config's address, and what you agree to, from the boot options. For installs that
    /// start over the network.
    #[arg(long, conflicts_with_all = [
        "config", "set", "mode", "dry_run", "yes", "i_understand_data_risk", "allow_scripts",
        "allow_risky_changes", "overwrite_edited_files", "resume", "via",
    ])]
    from_boot_options: bool,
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

/// Where an install gets its programs from.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum Route {
    /// The toolbox, on a running Linux. Installs to another disk.
    Direct,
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
    run(&args, json, verbose)
}

#[cfg(not(target_os = "linux"))]
fn run(_args: &ApplyArgs, json: bool, _verbose: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn preflight(_args: &PreflightArgs, json: bool) -> Reply {
    unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn unsupported_host(json: bool) -> Reply {
    let problem = Diagnostic::general(
        "unsupported_host",
        "Systems can only be installed from Linux so far.".to_owned(),
    )
    .fix("Run this on the computer you're installing, from a Linux live system.");
    Reply::failure(json, &[problem], super::UNSUPPORTED_HOST)
}

#[cfg(target_os = "linux")]
use linux::run;
#[cfg(target_os = "linux")]
pub(super) use linux::{agree_and_apply, exit_code, from_wizard, preflight, stopped};

/// Returns the problem for a config the wizard couldn't save.
pub(super) fn not_saved(error: &std::io::Error) -> Diagnostic {
    let message = format!("Couldn't save the config: {error}.");
    Diagnostic::general("config_not_saved", message)
        .fix("Run the wizard in a folder you can write to.")
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        ffi::OsString,
        io::{self, Write as _},
        path::Path,
        thread,
        time::Duration,
    };

    use serde_json::json;

    use super::{
        ApplyArgs, CANCELLED, LOCKED, LogFormat, ModeArg, PreflightArgs, Reply, not_saved,
    };
    use crate::{
        cli::{
            FAILED, INVALID, NEEDS_CONFIRMATION, NOT_READY, boot_options, inputs::SystemInputs,
            text, to_json,
        },
        config::{Config, layers, text::SecretRef},
        diagnostic::Diagnostic,
        exec::{self, Format, Reason, Request, Secrets, Stop},
        plan::{CodeKind, Mode, NeedKind, Plan},
        wizard::Draft,
    };

    const MAX_ATTEMPTS: u32 = 6;
    const FIRST_DELAY: Duration = Duration::from_secs(2);

    /// The flags the wizard can ask for.
    const FLAGS: [&str; 5] = [
        "--yes",
        "--i-understand-data-risk",
        "--allow-scripts",
        "--allow-risky-changes",
        "--overwrite-edited-files",
    ];

    /// Installs the config in `args`, or continues an install.
    pub(super) fn run(args: &ApplyArgs, json: bool, verbose: bool) -> Reply {
        if args.from_boot_options {
            return from_boot_options(args, json);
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
        let agreed = [
            (args.yes, "--yes"),
            (args.i_understand_data_risk, "--i-understand-data-risk"),
            (args.allow_scripts, "--allow-scripts"),
            (args.allow_risky_changes, "--allow-risky-changes"),
            (args.overwrite_edited_files, "--overwrite-edited-files"),
        ];
        let request = Request {
            config: config.as_ref(),
            mode: args.mode.map(Mode::from),
            resume: args.resume,
            plan_id: args.plan_id.as_deref(),
            agreed: agreed
                .into_iter()
                .filter_map(|(is_set, flag)| is_set.then_some(flag))
                .collect(),
            secrets: &secrets,
            install_tools: args.auto_install_tools,
            format: args.log_format.into(),
        };
        if let Some(toolbox) = &args.toolbox {
            return in_toolbox(args, &request, toolbox, json, verbose);
        }
        match exec::apply(&request) {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Installs inside the toolbox, which prints the results itself.
    fn in_toolbox(
        args: &ApplyArgs,
        request: &Request,
        toolbox: &Path,
        json: bool,
        verbose: bool,
    ) -> Reply {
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
        match exec::toolbox::apply(request, toolbox, options, &files) {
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
            format: args.log_format.into(),
        });
        match result {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Installs what the wizard made. Asks for each consent and secret the plan needs, then
    /// does what "apply" does.
    pub(in crate::cli) fn from_wizard(mut draft: Draft, save_to: &Path) -> Reply {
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
        agree_and_apply(&plan, config.as_ref(), other_way)
    }

    /// Asks for each consent and secret the plan needs, then does what "apply" does. `other_way`
    /// says how to do it when the questions can't be answered.
    pub(in crate::cli) fn agree_and_apply(
        plan: &Plan,
        config: Option<&Config>,
        other_way: String,
    ) -> Reply {
        let mut secrets = match Secrets::load(None) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(false, &[*problem], INVALID),
        };
        let agreed = match consent(plan, &mut secrets, ask, ask_secret) {
            Ok(Some(agreed)) => agreed,
            Ok(None) => return Reply::success("Nothing was changed.\n".to_owned()),
            Err(error) => {
                let message = format!("Couldn't read your answer: {error}.");
                let problem = Diagnostic::general("terminal", message).fix(other_way);
                return Reply::failure(false, &[problem], FAILED);
            }
        };
        let result = exec::apply(&Request {
            config,
            mode: Some(plan.mode),
            resume: false,
            plan_id: Some(&plan.plan_id),
            agreed,
            secrets: &secrets,
            install_tools: false,
            format: Format::Text,
        });
        match result {
            Ok(outcome) => Reply::result(false, &outcome, text::outcome),
            Err(stop) => stopped(&stop, false),
        }
    }

    /// Asks for what the plan needs. Returns the flags agreed to, or `None` to stop.
    fn consent(
        plan: &Plan,
        secrets: &mut Secrets,
        mut ask: impl FnMut(&str) -> io::Result<String>,
        mut ask_secret: impl FnMut(&str) -> io::Result<Option<String>>,
    ) -> io::Result<Option<Vec<&'static str>>> {
        let mut agreed = Vec::new();
        for need in &plan.needs {
            // Without it, the config has to change, and "apply" says how.
            let Some(provide_with) = need.provide_with.as_deref() else {
                continue;
            };
            match need.kind {
                NeedKind::Secret => {
                    let Some(name) = provide_with.strip_prefix(SecretRef::VARIABLE_PREFIX) else {
                        continue;
                    };
                    if secrets.has(name) {
                        continue;
                    }
                    let Some(value) = ask_secret(&need.reason)? else {
                        return Ok(None);
                    };
                    secrets.add(name, value);
                }
                NeedKind::Confirmation => {
                    let Some(flag) = FLAGS.into_iter().find(|flag| *flag == provide_with) else {
                        continue;
                    };
                    if flag == "--allow-scripts" {
                        show_scripts(plan);
                    }
                    let word = if flag == "--i-understand-data-risk" {
                        show_disks(plan);
                        "erase"
                    } else {
                        "yes"
                    };
                    println!("\n{}", need.reason);
                    if ask(&format!("Type {word} to agree: "))? != word {
                        return Ok(None);
                    }
                    agreed.push(flag);
                }
            }
        }
        // "apply" requires it besides what the plan needs.
        let question = match plan.mode {
            Mode::Install => "\nType yes to install: ",
            Mode::Manage => "\nType yes to change the system: ",
        };
        if ask(question)? != "yes" {
            return Ok(None);
        }
        agreed.push("--yes");
        Ok(Some(agreed))
    }

    /// Asks a question and returns the answer, trimmed. An empty one when there's no more input.
    fn ask(prompt: &str) -> io::Result<String> {
        print!("{prompt}");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line.trim().to_owned())
    }

    /// Asks for a secret twice without showing it. An empty answer stops.
    fn ask_secret(reason: &str) -> io::Result<Option<String>> {
        println!("\n{reason}");
        loop {
            let value = rpassword::prompt_password("Type it (leave empty to stop): ")?;
            if value.is_empty() {
                return Ok(None);
            }
            if rpassword::prompt_password("Type it again: ")? == value {
                return Ok(Some(value));
            }
            println!("They don't match. Try again.");
        }
    }

    /// Shows the code the config runs, so it can be read before agreeing.
    fn show_scripts(plan: &Plan) {
        for code in &plan.runs_code {
            println!("\n{} (runs as {})", code.source, code.user);
            if code.kind == CodeKind::Script {
                match std::fs::read_to_string(&code.source) {
                    Ok(script) => println!("{script}"),
                    Err(error) => println!("Couldn't read it: {error}."),
                }
            }
        }
    }

    /// Shows what happens to each disk, as "plan" does, so it can be read before agreeing.
    fn show_disks(plan: &Plan) {
        let mut shown = String::new();
        for disk in &plan.disks {
            text::affected_disk(&mut shown, disk);
        }
        print!("\n{shown}");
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

    #[cfg(test)]
    mod tests {
        use jiff::civil::Date;
        use serde_json::json;

        use super::*;

        fn plan() -> Plan {
            let document = json!({
                "extends": "omarchy-like",
                "disk": {
                    "target": "image",
                    "image": {"path": "a.raw", "format": "raw", "size": "30G"},
                },
                "users": {"accounts": [
                    {"name": "me", "admin": true, "password": {"secret": "password"}},
                ]},
            });
            let draft = Draft::new(document, None, Date::constant(2026, 12, 21));
            draft.plan().unwrap().clone()
        }

        fn agree(answer: &'static str) -> Option<Vec<&'static str>> {
            consent(
                &plan(),
                &mut Secrets::default(),
                |_| Ok(answer.to_owned()),
                |_| Ok(Some("value-typed".to_owned())),
            )
            .unwrap()
        }

        #[test]
        fn saying_yes_gives_apply_the_consent_it_requires() {
            let agreed = agree("yes").unwrap();
            assert!(agreed.contains(&"--yes"), "{agreed:?}");
        }

        #[test]
        fn secrets_are_asked_and_erasing_needs_its_own_word() {
            let document = json!({
                "extends": "omarchy-like",
                "disk": {"target": "/dev/disk/by-id/nvme-Example"},
                "users": {"accounts": [
                    {"name": "me", "admin": true, "password": {"secret": "password"}},
                ]},
            });
            let draft = Draft::new(document, None, Date::constant(2026, 12, 21));
            let plan = draft.plan().unwrap().clone();
            let answer = |word: &'static str| {
                move |prompt: &str| {
                    let wants_erase = prompt.contains("erase");
                    Ok(if wants_erase { word } else { "yes" }.to_owned())
                }
            };
            let typed = |_: &str| Ok(Some("value-typed".to_owned()));
            let mut secrets = Secrets::default();
            let agreed = consent(&plan, &mut secrets, answer("erase"), typed).unwrap();
            let agreed = agreed.unwrap();
            assert!(agreed.contains(&"--i-understand-data-risk"), "{agreed:?}");
            assert!(secrets.has("password"));
            let refused = consent(&plan, &mut Secrets::default(), answer("yes"), typed).unwrap();
            assert_eq!(refused, None);
        }

        #[test]
        fn anything_else_stops() {
            assert_eq!(agree("no"), None);
            assert_eq!(agree(""), None);
        }
    }
}
