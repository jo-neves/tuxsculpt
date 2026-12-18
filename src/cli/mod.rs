//! The command line. Results go to standard output and notes to standard error. With `--json`,
//! results and problems are JSON on standard output.

mod inputs;
mod text;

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

use self::inputs::SystemInputs;
use crate::{
    catalog::{Catalog, ExplainError, Explanation, explain},
    config::{Config, layers, system::DistroName},
    detect::{Hardware, linux},
    diagnostic::Diagnostic,
    plan::{Plan, plan},
};

/// The config, or the command itself, is wrong.
const INVALID: u8 = 2;
/// The command failed while it ran.
const FAILED: u8 = 4;
/// The command doesn't work on this operating system.
const UNSUPPORTED_HOST: u8 = 7;

/// Installs a Linux system configured however you like.
#[derive(Debug, Parser)]
#[command(name = "tuxsculpt", version, arg_required_else_help = true)]
struct Cli {
    /// Print results and problems as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show this computer's hardware.
    Detect,
    /// Print the JSON Schema of the config format.
    Schema,
    /// Check a config. Changes nothing.
    Validate(ConfigArgs),
    /// Show every step an install would take. Changes nothing.
    Plan(ConfigArgs),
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
pub fn run(args: Vec<OsString>) -> ExitCode {
    let wants_json = args.iter().any(|arg| arg == "--json");
    let reply = match Cli::try_parse_from(args) {
        Ok(cli) => execute(cli),
        Err(error) => usage(&error, wants_json),
    };
    // When standard error can't be written to, nowhere is left to say so.
    let _ = print(&mut std::io::stderr(), &reply.stderr);
    if let Err(error) = print(&mut std::io::stdout(), &reply.stdout) {
        let _ = writeln!(std::io::stderr(), "Couldn't write the output: {error}.");
        return ExitCode::from(FAILED);
    }
    ExitCode::from(reply.code)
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

fn execute(cli: Cli) -> Reply {
    let json = cli.json;
    match cli.command {
        Command::Detect => detect(json),
        Command::Schema => Reply::success(to_json(&crate::config::schema())),
        Command::Validate(args) => validate_config(&args, json),
        Command::Plan(args) => {
            let (result, note) = plan_config(&args);
            let reply = match result {
                Ok(plan) => Reply::result(json, &plan, text::plan),
                Err(problems) => Reply::failure(json, &problems, INVALID),
            };
            with_note(reply, &note)
        }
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
    if !cfg!(target_os = "linux") {
        let problem = Diagnostic::general(
            "unsupported_host",
            "Hardware can only be detected on Linux.".to_owned(),
        )
        .fix("Run this on the computer you're installing, from a Linux live system.");
        return Reply::failure(json, &[problem], UNSUPPORTED_HOST);
    }
    match linux::detect() {
        Ok(hardware) => Reply::result(json, &hardware, text::hardware),
        Err(reason) => {
            let problem = Diagnostic::general("detection_failed", reason)
                .fix("Install util-linux, which has lsblk, and try again.");
            Reply::failure(json, &[problem], INVALID)
        }
    }
}

fn validate_config(args: &ConfigArgs, json: bool) -> Reply {
    let (result, note) = plan_config(args);
    let is_valid = result.is_ok();
    let (problems, runs_code) = match result {
        Ok(plan) => (plan.warnings, plan.runs_code),
        Err(problems) => (problems, Vec::new()),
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

/// Loads and plans a config. Also returns a note to print, or an empty one.
fn plan_config(args: &ConfigArgs) -> (Result<Plan, Vec<Diagnostic>>, String) {
    let config: Config = match layers::load(&args.config, &args.set, &SystemInputs) {
        Ok(config) => config,
        Err(problem) => return (Err(vec![problem]), String::new()),
    };
    let (hardware, note) = match hardware(args.hardware.as_deref()) {
        Ok(found) => found,
        Err(problem) => return (Err(vec![problem]), String::new()),
    };
    let today = Zoned::now().date();
    (plan(&config, hardware.as_ref(), today), note)
}

/// Returns the hardware in `report`, or this computer's when there's no report. A config can be
/// checked without hardware, so failing to detect it is only a note.
fn hardware(report: Option<&Path>) -> Result<(Option<Hardware>, String), Diagnostic> {
    if let Some(path) = report {
        return read_report(path).map(|hardware| (Some(hardware), String::new()));
    }
    if !cfg!(target_os = "linux") {
        return Ok((None, String::new()));
    }
    Ok(match linux::detect() {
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
        .filter(|(_, entry)| distro.is_none_or(|distro| entry.distros().contains(&distro)))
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
    fn arguments_are_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn distro_names_are_lowercase() {
        assert_eq!(parse_distro("arch"), Ok(DistroName::Arch));
        let error = parse_distro("gentoo").unwrap_err();
        assert!(error.contains("alpine"), "{error}");
    }
}
