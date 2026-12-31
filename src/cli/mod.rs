//! The command line. Results go to standard output and notes to standard error. With `--json`,
//! results and problems are JSON on standard output.

mod asahi;
#[cfg(target_os = "linux")]
mod boot_options;
mod consent;
#[cfg(target_os = "linux")]
mod continuing;
mod host;
mod inputs;
mod install;
mod manage;
mod rescue;
mod text;
mod wizard;

use std::{
    ffi::OsString,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Parser, Subcommand, error::ErrorKind as UsageError};
use jiff::Zoned;
use serde::Serialize;
use serde_json::json;

use self::{
    asahi::PrepareArgs,
    host::{DualBootArgs, MakeUsbArgs},
    inputs::SystemInputs,
    install::{ApplyArgs, ModeArg, PreflightArgs},
    manage::{
        ForgetArgs, KernelCommand, ManageArgs, MigrateArgs, StatusArgs, UndoArgs, UpgradeArgs,
    },
    rescue::RescueArgs,
    wizard::WizardArgs,
};
use crate::{
    catalog::{Catalog, ExplainError, Explanation, explain},
    config::{Config, layers, system::DistroName},
    detect::{self, Hardware, Host},
    diagnostic::{Diagnostic, Severity},
    host::with_portable_names,
    plan::{Plan, plan},
    record::{
        crash::{self, Crash},
        log,
        report::{self, Parts, Records},
    },
    update,
};

#[cfg(target_os = "linux")]
use crate::{config::text::SecretRef, exec, record::secret};

/// The config, or the command itself, is wrong.
const INVALID: u8 = 2;
/// This computer isn't ready, or the plan changed.
const NOT_READY: u8 = 3;
/// The command failed while it ran.
const FAILED: u8 = 4;
/// The user still has to agree to something, or a secret is missing.
const NEEDS_CONFIRMATION: u8 = 5;
/// The command doesn't work on this operating system.
const UNSUPPORTED_HOST: u8 = 7;
/// There's a bug in `tuxsculpt`.
const CRASHED: u8 = 10;

/// Installs the Linux system you describe, and helps you change it later.
#[derive(Debug, Parser)]
#[command(name = "tuxsculpt", version, arg_required_else_help = true)]
struct Cli {
    /// Print results and problems as JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Print what tuxsculpt does to standard error.
    #[arg(long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Answer questions to make a config, then save or install it.
    Wizard(WizardArgs),
    /// Change this system by answering questions. For a system that tuxsculpt installed.
    Manage(ManageArgs),
    /// Show this computer's hardware.
    Detect,
    /// Print the JSON Schema of the config format.
    Schema,
    /// Check a config. Changes nothing.
    Validate(ConfigArgs),
    /// Show every step that applying a config would take. Changes nothing.
    Plan(ConfigArgs),
    /// Check that this computer can run an install. Changes nothing on its disks.
    Preflight(PreflightArgs),
    /// Install a system, or change this one. Never asks anything.
    Apply(ApplyArgs),
    /// Write the live ISO to a USB stick, with your config on it. Erases the USB stick.
    MakeUsb(MakeUsbArgs),
    /// Make room for Linux on the disk with Windows or macOS, from there.
    PrepareDualboot(DualBootArgs),
    /// Continue what was prepared in Windows or macOS. The toolbox runs it when it starts.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    Continue(continuing::ContinueArgs),
    /// Install Linux on this Mac with Apple's own processor. Runs Asahi's installer, which asks its
    /// own questions, and leaves the config on the new system.
    AppleSiliconPrepare(PrepareArgs),
    /// Compare this system with what tuxsculpt applied last. Changes nothing.
    Status(StatusArgs),
    /// Bring this system up to date after an update of tuxsculpt itself.
    Migrate(MigrateArgs),
    /// Upgrade this system to a newer release of its distro, or update every package on Arch.
    SystemUpgrade(UpgradeArgs),
    /// Replace tuxsculpt with its newest release.
    SelfUpdate,
    /// Work with a kernel that tuxsculpt compiled from source.
    #[command(subcommand)]
    Kernel(KernelCommand),
    /// Go back to how this system was before a change.
    Undo(UndoArgs),
    /// Delete what tuxsculpt remembers about this system. Changes nothing else.
    Forget(ForgetArgs),
    /// Find out why an installed system doesn't start, and repair it from another one.
    Rescue(RescueArgs),
    /// Explain a config option or one of its values.
    Explain {
        /// The option, like "audio.server" or "pipewire".
        option: String,
    },
    /// Look through everything that can be installed.
    #[command(subcommand)]
    Catalog(CatalogCommand),
    /// Look at the built-in presets.
    #[command(subcommand)]
    Presets(PresetsCommand),
    /// Save a problem report, with secrets and personal details removed. Uploads nothing.
    Report(ReportArgs),
}

#[derive(Debug, Args)]
struct ConfigArgs {
    /// A config: a file, a preset, an HTTPS address with its hash, or "-" for standard input.
    /// Repeat it to change earlier configs with later ones.
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    config: Vec<String>,
    /// Change 1 value, like "kernel.variant=lts".
    #[arg(long, value_name = "FIELD=VALUE")]
    set: Vec<String>,
    /// Check against another computer, using the output of "tuxsculpt detect --json" from it.
    #[arg(long, value_name = "FILE")]
    hardware: Option<PathBuf>,
    /// Install a system, or change this one. Decided by the config when left out.
    #[arg(long, value_enum, conflicts_with = "hardware")]
    mode: Option<ModeArg>,
}

#[derive(Debug, Args)]
struct ReportArgs {
    /// The config that has the problem, as in "tuxsculpt plan".
    #[arg(short, long = "config", value_name = "CONFIG")]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE")]
    set: Vec<String>,
    /// Use the output of "tuxsculpt detect --json" from another computer.
    #[arg(long, value_name = "FILE")]
    hardware: Option<PathBuf>,
    /// Read the logs of an installed system that doesn't start, from its disk.
    #[arg(long, value_name = "DISK")]
    from: Option<String>,
    /// Add a crash file. The newest one next to the log is added when left out.
    #[arg(long, value_name = "FILE")]
    crash: Option<PathBuf>,
    /// Where to save the report. A new file in this folder when left out.
    #[arg(long, value_name = "FILE")]
    output: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum CatalogCommand {
    /// List everything.
    List {
        /// Only what this distro has.
        #[arg(long, value_parser = parse_distro)]
        distro: Option<DistroName>,
    },
    /// Find entries by name or description.
    Search {
        /// What to look for.
        text: String,
        /// Only what this distro has.
        #[arg(long, value_parser = parse_distro)]
        distro: Option<DistroName>,
    },
}

#[derive(Debug, Subcommand)]
enum PresetsCommand {
    /// List the presets.
    List,
    /// Print a preset's config.
    Show {
        /// The preset's name.
        name: String,
    },
}

/// What a command prints, and its exit code.
struct Reply {
    stdout: String,
    stderr: String,
    code: u8,
}

impl Reply {
    fn success(stdout: String) -> Self {
        Self {
            stdout,
            stderr: String::new(),
            code: 0,
        }
    }

    /// Prints a result as JSON, or as text for people.
    fn result<T: Serialize>(json: bool, value: &T, text: impl FnOnce(&T) -> String) -> Self {
        Self::success(if json { to_json(value) } else { text(value) })
    }

    fn failure(json: bool, problems: &[Diagnostic], code: u8) -> Self {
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
}

/// Runs the command in `args`, whose first item is the program's name.
pub fn run(mut args: Vec<OsString>) -> ExitCode {
    // With no command, a person at a terminal gets the wizard, and everyone else the help.
    if args.len() == 1 && wizard::has_terminal() {
        args.push(if is_managed() { "manage" } else { "wizard" }.into());
    }
    let wants_json = args.iter().any(|arg| arg == "--json");
    let reply = crash::catch(|| match Cli::try_parse_from(args) {
        Ok(cli) => execute(cli),
        Err(error) => usage(&error, wants_json),
    })
    .unwrap_or_else(|crash| crashed(&crash, wants_json));
    // When standard error can't be written to, nowhere is left to say so.
    let _ = print(&mut std::io::stderr(), &reply.stderr);
    if let Err(error) = print(&mut std::io::stdout(), &reply.stdout) {
        let _ = writeln!(std::io::stderr(), "Couldn't write the output: {error}.");
        return ExitCode::from(FAILED);
    }
    ExitCode::from(reply.code)
}

/// Returns whether `tuxsculpt` installed this computer's system.
fn is_managed() -> bool {
    #[cfg(target_os = "linux")]
    return exec::is_managed();
    #[cfg(not(target_os = "linux"))]
    return false;
}

/// Writes text. A reader that stops early, as in `tuxsculpt schema | head`, isn't a failure.
fn print(stream: &mut impl Write, text: &str) -> io::Result<()> {
    let result = stream
        .write_all(text.as_bytes())
        .and_then(|()| stream.flush());
    match result {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn usage(error: &clap::Error, json: bool) -> Reply {
    if matches!(
        error.kind(),
        UsageError::DisplayHelp | UsageError::DisplayVersion
    ) {
        return Reply::success(error.render().to_string());
    }
    let text = error.render().to_string();
    if !json {
        return Reply {
            stdout: String::new(),
            stderr: text,
            code: INVALID,
        };
    }
    let message = text.lines().next().unwrap_or_default();
    let message = message.trim_start_matches("error: ").to_owned();
    let problem =
        Diagnostic::general("usage", message).fix("Run \"tuxsculpt --help\" for what you can use.");
    Reply::failure(json, &[problem], INVALID)
}

fn crashed(crash: &Crash, json: bool) -> Reply {
    let (stderr, fix) = match &crash.file {
        Some(file) => {
            let command = format!("tuxsculpt report --crash \"{}\"", file.display());
            let fix = format!(
                "Create a report with: {command}. Then send it to {}.",
                report::ISSUE_FORM
            );
            (text::crash(&command), fix)
        }
        None => (
            text::unsaved_crash(&crash.details),
            format!(
                "Send these details to {}: {}",
                report::ISSUE_FORM,
                crash.details
            ),
        ),
    };
    if !json {
        return Reply {
            stdout: String::new(),
            stderr,
            code: CRASHED,
        };
    }
    let problem = json!({
        "severity": Severity::Error,
        "code": "crash",
        "message": text::CRASHED,
        "fix": fix,
        "log": crash.file,
    });
    Reply {
        stdout: to_json(&json!({ "problems": [problem] })),
        stderr: String::new(),
        code: CRASHED,
    }
}

fn execute(cli: Cli) -> Reply {
    // The full-screen wizard has no room for log lines. They still go to the log file.
    let draws = match &cli.command {
        Command::Wizard(args) => args.draws(),
        Command::Manage(args) => !args.plain,
        _ => false,
    };
    log::start(cli.verbose && !draws);
    // For the tests, because there's no known way to make tuxsculpt crash.
    #[cfg(debug_assertions)]
    if let Ok(message) = std::env::var("TUXSCULPT_CRASH") {
        panic!("{message}");
    }
    let json = cli.json;
    match cli.command {
        Command::Wizard(args) => wizard::run(args, json),
        Command::Manage(args) => manage::manage(&args, json),
        Command::Detect => detect(json),
        Command::Schema => Reply::success(to_json(&crate::config::schema())),
        Command::Validate(args) => validate_config(&args, json),
        Command::Plan(args) => {
            let (result, note) = plan_config(&args);
            with_note(planned(result, json), &note)
        }
        Command::Preflight(args) => install::preflight(&args, json),
        Command::Apply(args) => install::apply(args, json, cli.verbose),
        Command::MakeUsb(args) => host::make_usb(&args, json),
        Command::PrepareDualboot(args) => host::prepare_dual_boot(&args, json),
        #[cfg(target_os = "linux")]
        Command::Continue(args) => continuing::run(&args, json),
        Command::AppleSiliconPrepare(args) => asahi::prepare(&args, json),
        Command::Status(args) => manage::status(&args, json),
        Command::SystemUpgrade(args) => manage::upgrade(&args, json),
        Command::SelfUpdate => self_update(json),
        Command::Migrate(args) => manage::migrate(&args, json),
        Command::Kernel(KernelCommand::Rebuild(args)) => manage::rebuild_kernel(&args, json),
        Command::Undo(args) => manage::undo(&args, json),
        Command::Forget(args) => manage::forget(&args, json),
        Command::Rescue(args) => rescue::run(&args, json),
        Command::Explain { option } => match explain(&option) {
            Ok(explanation) => Reply::result(json, &explanation, text::explanation),
            Err(error) => Reply::failure(json, &[unknown_option(&option, error)], INVALID),
        },
        Command::Catalog(CatalogCommand::List { distro }) => {
            Reply::result(json, &catalog_entries("", distro), |entries| {
                text::catalog(entries)
            })
        }
        Command::Catalog(CatalogCommand::Search {
            text: query,
            distro,
        }) => Reply::result(json, &catalog_entries(&query, distro), |entries| {
            if entries.is_empty() {
                return format!("Nothing in the catalog matches \"{query}\".\n");
            }
            text::catalog(entries)
        }),
        Command::Presets(PresetsCommand::List) => {
            let names: Vec<_> = layers::preset_names().collect();
            Reply::result(json, &names, |names| format!("{}\n", names.join("\n")))
        }
        Command::Presets(PresetsCommand::Show { name }) => show_preset(&name, json),
        Command::Report(args) => save_report(&args, json),
    }
}

/// The secret that unlocks a disk whose config isn't given.
#[cfg(target_os = "linux")]
const DISK_SECRET: &str = "disk_passphrase";
/// The environment variable with it.
#[cfg(target_os = "linux")]
const DISK_VARIABLE: &str = "tuxsculpt_disk_passphrase";

/// Finds the logs of an earlier install, on this computer or on the disk in `args`.
#[cfg(target_os = "linux")]
fn records(args: &ReportArgs, config: Option<&Config>) -> Result<Records, Diagnostic> {
    let Some(disk) = &args.from else {
        return Ok(exec::from_this_computer());
    };
    let named = config.and_then(|config| config.encryption.as_ref()?.passphrase.as_ref());
    let name = named.map_or(DISK_SECRET, |secret| secret.secret.as_str());
    let secrets = secret::from_environment();
    let passphrase = secrets.get(name).map(String::as_str);
    exec::from_disk(disk, passphrase).map_err(|failure| {
        let problem = failure.into_diagnostic();
        if problem.code != "missing_secret" {
            return problem;
        }
        let variable = format!("{}{name}", SecretRef::VARIABLE_PREFIX);
        problem.fix(format!(
            "Set the environment variable {variable}, then try again."
        ))
    })
}

#[cfg(not(target_os = "linux"))]
fn records(args: &ReportArgs, _config: Option<&Config>) -> Result<Records, Diagnostic> {
    if args.from.is_none() {
        return Ok(Records::missing(
            "Systems can only be installed from Linux.",
        ));
    }
    let message = "Disks can only be read on Linux.".to_owned();
    Err(Diagnostic::general("unsupported_host", message).fix("Use a Linux live system."))
}

/// Returns the exit code for logs that couldn't be read.
fn not_read(problem: &Diagnostic) -> u8 {
    match problem.code {
        "missing_secret" => NEEDS_CONFIRMATION,
        "needs_root" => NOT_READY,
        "unsupported_host" => UNSUPPORTED_HOST,
        _ => FAILED,
    }
}

/// Saves a report. Anything that can't be read is left out, because it may be the problem.
fn save_report(args: &ReportArgs, json: bool) -> Reply {
    let mut problems = Vec::new();
    let mut note = |problem: Diagnostic| {
        let reason = problem.message.clone();
        problems.push(problem);
        reason
    };
    let config = if args.config.is_empty() && args.set.is_empty() {
        Err("Add it with \"-c <config>\".".to_owned())
    } else {
        layers::load(&args.config, &args.set, &SystemInputs).map_err(&mut note)
    };
    let records = match records(args, config.as_ref().ok()) {
        Ok(records) => records,
        Err(problem) => {
            let code = not_read(&problem);
            return Reply::failure(json, &[problem], code);
        }
    };
    // What the install used is closer to the problem than what's there now.
    let config = match (config, &records.config) {
        (Err(_), Some(used)) if args.config.is_empty() && args.set.is_empty() => Ok(used.clone()),
        (config, _) => config,
    };
    let detected = match (&args.hardware, &records.hardware) {
        (None, Some(used)) => Ok((Some(used.clone()), String::new())),
        (report, _) => hardware(report.as_deref()),
    };
    let hardware = match detected {
        Ok((Some(hardware), _)) => Ok(hardware),
        Ok((None, reason)) => Err(reason.trim_end().to_owned()),
        Err(problem) => Err(note(problem)),
    };
    let plan = match &config {
        Ok(config) => plan(config, hardware.as_ref().ok(), Zoned::now().date()).map_err(|found| {
            problems.extend(found);
            "The config has errors.".to_owned()
        }),
        Err(_) => Err("It needs a config that can be read.".to_owned()),
    };
    let crash = match &args.crash {
        Some(file) => std::fs::read_to_string(file)
            .map_err(|error| format!("Couldn't read {}: {error}.", file.display())),
        None => records.crash.ok_or_else(|| {
            "If tuxsculpt crashed, add the file it saved with \"--crash <file>\".".to_owned()
        }),
    };
    let path = args.output.clone().unwrap_or_else(|| {
        let now = Zoned::now().strftime("%Y-%m-%d-%H%M%S").to_string();
        PathBuf::from(format!("tuxsculpt-report-{now}.tar.gz"))
    });
    let parts = Parts {
        log: records.log,
        journal: records.journal,
        used: (records.config, records.hardware),
        crash,
        sources: args.config.clone(),
        config,
        plan,
        hardware,
        problems,
    };
    match report::save(parts, &path) {
        Ok(report) => Reply::result(json, &report, text::report),
        Err(error) => {
            let problem = Diagnostic::general(
                "report_not_saved",
                format!("Couldn't save the report to {}: {error}.", path.display()),
            )
            .fix("Choose another place with \"--output <file>\". The file must not exist yet.");
            Reply::failure(json, &[problem], FAILED)
        }
    }
}

fn self_update(json: bool) -> Reply {
    match update::update() {
        Ok(updated) => Reply::result(json, &updated, |updated| {
            text::updated(updated, is_managed())
        }),
        Err(problem) => {
            // Only the last step changes anything, so everything else can just be tried again.
            let has_failed = problem.code == "program_not_replaced";
            let code = if has_failed { FAILED } else { NOT_READY };
            Reply::failure(json, &[problem], code)
        }
    }
}

fn show_preset(name: &str, json: bool) -> Reply {
    if let Some(preset) = layers::preset(name) {
        return Reply::success(preset.to_owned());
    }
    let problem = Diagnostic {
        // The name came from the command, not from a config field.
        path: None,
        ..layers::unknown_preset(name)
    };
    Reply::failure(json, &[problem], INVALID)
}

fn detect(json: bool) -> Reply {
    match detect::detect() {
        Ok(hardware) => Reply::result(json, &hardware, text::hardware),
        Err(reason) => {
            let mut problem = Diagnostic::general("detection_failed", reason);
            if Host::current().is_none() {
                problem = problem.fix("Install util-linux, which has lsblk, and try again.");
            }
            Reply::failure(json, &[problem], NOT_READY)
        }
    }
}

fn validate_config(args: &ConfigArgs, json: bool) -> Reply {
    let (result, note) = plan_config(args);
    let is_valid = result.is_ok();
    let (problems, runs_code) = match result {
        Ok(plan) => (plan.warnings, plan.runs_code),
        Err(unplanned) if unplanned.code != INVALID => {
            return Reply::failure(json, &unplanned.problems, unplanned.code);
        }
        Err(unplanned) => (unplanned.problems, Vec::new()),
    };
    let stdout = if json {
        to_json(&json!({ "valid": is_valid, "problems": problems, "runs_code": runs_code }))
    } else {
        text::validation(is_valid, &problems, &runs_code)
    };
    let reply = Reply {
        stdout,
        stderr: String::new(),
        code: if is_valid { 0 } else { INVALID },
    };
    with_note(reply, &note)
}

/// Why there's no plan, with the exit code for it.
struct Unplanned {
    problems: Vec<Diagnostic>,
    code: u8,
}

impl Unplanned {
    fn invalid(problems: Vec<Diagnostic>) -> Self {
        Self {
            problems,
            code: INVALID,
        }
    }
}

/// Prints a plan, or why there's none.
fn planned(result: Result<Plan, Unplanned>, json: bool) -> Reply {
    match result {
        Ok(plan) => Reply::result(json, &plan, text::plan),
        Err(unplanned) => Reply::failure(json, &unplanned.problems, unplanned.code),
    }
}

/// Loads and plans a config. Also returns a note to print, or an empty one.
fn plan_config(args: &ConfigArgs) -> (Result<Plan, Unplanned>, String) {
    let fail = |problem| (Err(Unplanned::invalid(vec![problem])), String::new());
    let config: Config = match layers::load(&args.config, &args.set, &SystemInputs) {
        Ok(config) => config,
        Err(problem) => return fail(problem),
    };
    // A hardware report is about another computer.
    if args.hardware.is_none() {
        match plan_change(&config, args.mode) {
            Ok(None) => {}
            Ok(Some(plan)) => return (Ok(plan), String::new()),
            Err(unplanned) => return (Err(unplanned), String::new()),
        }
    }
    let (mut hardware, note) = match hardware(args.hardware.as_deref()) {
        Ok(found) => found,
        Err(problem) => return fail(problem),
    };
    if let Some(hardware) = hardware.as_mut().filter(|_| args.hardware.is_none())
        && let Err(unplanned) = find_kept(&config, hardware)
    {
        return (Err(unplanned), note);
    }
    let config = match &hardware {
        // As "apply" does, so that the plan is the same one.
        Some(hardware) if args.hardware.is_none() && hardware.host.is_some() => {
            match with_portable_names(&config, hardware) {
                Ok(config) => config,
                Err(problems) => return (Err(Unplanned::invalid(problems)), note),
            }
        }
        _ => config,
    };
    let today = Zoned::now().date();
    let plan = plan(&config, hardware.as_ref(), today);
    (plan.map_err(Unplanned::invalid), note)
}

/// Plans the change to this computer's system. Returns `None` when the config is for a new one.
#[cfg(target_os = "linux")]
fn plan_change(config: &Config, mode: Option<ModeArg>) -> Result<Option<Plan>, Unplanned> {
    exec::plan_change(config, mode.map(Into::into)).map_err(|stop| Unplanned {
        code: install::exit_code(stop.reason),
        problems: stop.problems,
    })
}

/// Finds the folders to keep on this computer, and adds them to `hardware`.
#[cfg(target_os = "linux")]
fn find_kept(config: &Config, hardware: &mut Hardware) -> Result<(), Unplanned> {
    exec::find_kept(
        config,
        hardware,
        &crate::readiness::Secrets::from_environment(),
    )
    .map_err(|stop| Unplanned {
        code: install::exit_code(stop.reason),
        problems: stop.problems,
    })
}

#[cfg(not(target_os = "linux"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "looking for them on Linux can fail"
)]
fn find_kept(_config: &Config, _hardware: &mut Hardware) -> Result<(), Unplanned> {
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn plan_change(_config: &Config, mode: Option<ModeArg>) -> Result<Option<Plan>, Unplanned> {
    if !matches!(mode, Some(ModeArg::Manage)) {
        return Ok(None);
    }
    let message = "Only Linux systems can be changed.".to_owned();
    Err(Unplanned {
        problems: vec![Diagnostic::general("unsupported_host", message)],
        code: UNSUPPORTED_HOST,
    })
}

/// Returns the hardware in `report`, or this computer's when there's no report. A config can be
/// checked without hardware, so failing to detect it is only a note.
fn hardware(report: Option<&Path>) -> Result<(Option<Hardware>, String), Diagnostic> {
    if let Some(path) = report {
        return read_report(path).map(|hardware| (Some(hardware), String::new()));
    }
    Ok(match detect::detect() {
        Ok(hardware) => (Some(hardware), String::new()),
        Err(reason) => (None, format!("Hardware checks were skipped. {reason}\n")),
    })
}

fn read_report(path: &Path) -> Result<Hardware, Diagnostic> {
    let fail = |reason: String| {
        Diagnostic::general(
            "invalid_hardware_report",
            format!("Couldn't read the hardware report: {reason}."),
        )
        .in_file(&path.display().to_string())
        .fix("Create it with \"tuxsculpt detect --json\" on the computer you're installing.")
    };
    let text = std::fs::read_to_string(path).map_err(|error| fail(error.to_string()))?;
    serde_json::from_str(&text).map_err(|error| fail(error.to_string()))
}

fn with_note(mut reply: Reply, note: &str) -> Reply {
    reply.stderr.insert_str(0, note);
    reply
}

fn unknown_option(option: &str, error: ExplainError) -> Diagnostic {
    match error {
        ExplainError::Unknown(closest) => {
            let fix = closest.map_or_else(
                || "Run \"tuxsculpt catalog search <text>\" to find it.".to_owned(),
                |closest| format!("Did you mean \"{closest}\"?"),
            );
            Diagnostic::general(
                "unknown_option",
                format!("There's no option named \"{option}\"."),
            )
            .fix(fix)
        }
        ExplainError::Ambiguous(paths) => Diagnostic::general(
            "ambiguous_option",
            format!("Several options are named \"{option}\"."),
        )
        .fix(format!("Use the full name: {}.", paths.join(", "))),
    }
}

/// Returns the catalog entries that contain `query`, in any letter case.
fn catalog_entries(query: &str, distro: Option<DistroName>) -> Vec<Explanation> {
    let query = query.to_lowercase();
    Catalog::get()
        .entries()
        .filter(|(_, entry)| distro.is_none_or(|distro| entry.is_offered_on(distro)))
        .filter_map(|(path, _)| explain(path).ok())
        .filter(|entry| {
            entry.path.contains(&query) || entry.summary.to_lowercase().contains(&query)
        })
        .collect()
}

fn parse_distro(text: &str) -> Result<DistroName, String> {
    let names = DistroName::ALL.map(|distro| (distro.to_string().to_lowercase(), distro));
    if let Some((_, distro)) = names.iter().find(|(name, _)| name == text) {
        return Ok(*distro);
    }
    Err(format!(
        "use one of: {}",
        names.map(|(name, _)| name).join(", ")
    ))
}

fn to_json(value: &impl Serialize) -> String {
    // Results only hold text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_string_pretty(value).expect("a result converts to JSON");
    format!("{json}\n")
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn what_a_rescue_runs_on_the_other_system_is_a_command() {
        use crate::exec::rescue::repair::{APPLY, MIGRATE, OPEN_SOURCE_GRAPHICS, UNDO};
        let changed = [&APPLY[..], &OPEN_SOURCE_GRAPHICS].concat();
        let migrated = [&MIGRATE[..], &OPEN_SOURCE_GRAPHICS].concat();
        for args in [&UNDO[..], &APPLY, &MIGRATE, &changed, &migrated] {
            let parsed = Cli::try_parse_from(["tuxsculpt"].iter().chain(args));
            assert!(parsed.is_ok(), "{args:?}: {parsed:?}");
        }
        let values = OPEN_SOURCE_GRAPHICS.map(str::to_owned);
        let values: Vec<_> = values.into_iter().filter(|arg| arg.contains('=')).collect();
        let result = layers::load(&["gaming".to_owned()], &values, &SystemInputs);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn logs_that_cannot_be_read_have_the_documented_exit_codes() {
        for (code, expected) in [
            ("missing_secret", 5),
            ("needs_root", 3),
            ("unsupported_host", 7),
            ("no_records", 4),
        ] {
            let problem = Diagnostic::general(code, String::new());
            assert_eq!(not_read(&problem), expected, "{code}");
        }
    }

    #[test]
    fn arguments_are_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn distro_names_are_lowercase() {
        assert_eq!(parse_distro("arch"), Ok(DistroName::Arch));
        let error = parse_distro("slackware").unwrap_err();
        assert!(error.contains("alpine"), "{error}");
    }
}
