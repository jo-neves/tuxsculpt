//! The command that installs Linux on a Mac with Apple's own processor, from macOS.

use std::{fmt::Write as _, path::PathBuf};

use clap::Args;
use jiff::Zoned;
use serde::Serialize;

use super::{
    SystemInputs,
    reply::{
        FAILED, INVALID, NEEDS_CONFIRMATION, NOT_READY, Refusal, Reply, UNSUPPORTED_HOST, to_json,
    },
    text,
};
use crate::{
    config::layers,
    diagnostic::Diagnostic,
    host::asahi::{self, CONFIG_FILE, EXTRAS, Handover, PROGRAM_FILE},
    plan::{Need, NeedKind, plan},
};

const AGREE: &str = "--yes";
const AGREE_TO_EXPERIMENT: &str = "--allow-experimental-mac";

#[derive(Debug, Args)]
pub(super) struct PrepareArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE")]
    set: Vec<String>,
    /// Put this tuxsculpt on the new system, instead of downloading it. It has to be the one for Linux
    /// on ARM ("aarch64").
    #[arg(long, value_name = "FILE")]
    linux_program: Option<PathBuf>,
    /// Agree to download Asahi's installer and run it as root.
    #[arg(long)]
    yes: bool,
    /// Agree to use a Mac that Asahi Linux doesn't fully support yet.
    #[arg(long)]
    allow_experimental_mac: bool,
}

/// What's left to do after Asahi's installer.
#[derive(Debug, Serialize)]
struct Prepared {
    /// The command that finishes the setup, on the new system.
    then_run: String,
    /// What that command needs.
    needs: Vec<Need>,
}

impl Prepared {
    /// Says what to do after Asahi's installer, which turns the Mac off when it's done.
    fn text(&self) -> String {
        let mut text = format!(
            "Asahi's installer starts now, and asks its own questions. Choose to make macOS smaller, then to install Fedora.\n\n\
             Write this down, because the Mac turns off at the end:\n\
             1. Do what the installer says about holding the power button. Linux doesn't start without it.\n\
             2. On the first start, Fedora asks a few questions. Only set a root password.\n\
             3. Sign in as root, connect to the internet with \"nmtui\", and run:\n     {}\n",
            self.then_run
        );
        if !self.needs.is_empty() {
            text.push_str("\nWhat that command needs:\n");
            for need in &self.needs {
                // Writing to a string can't fail.
                let _ = writeln!(text, "  {}", text::need_line(need));
            }
        }
        text.push('\n');
        text
    }
}

pub(super) fn prepare(args: &PrepareArgs, json: bool) -> Reply {
    if !is_macos() {
        let message = "Asahi's installer only runs on macOS.".to_owned();
        let problem = Diagnostic::general("unsupported_host", message)
            .fix("Run this in macOS, on the Mac you're installing.");
        return Reply::failure(json, &[problem], UNSUPPORTED_HOST);
    }
    let (handover, prepared, warnings) = match check(args) {
        Ok(checked) => checked,
        Err(refusal) => return Reply::refused(json, &refusal),
    };
    // Now, because the installer ends by turning the Mac off.
    eprint!("{}{}", text::problems(&warnings), prepared.text());
    match asahi::install(handover) {
        Ok(()) => Reply::result(json, &prepared, |_| String::new()),
        Err(problem) => Reply::failure(json, &[problem], FAILED),
    }
}

/// The tests run on any computer.
fn is_macos() -> bool {
    #[cfg(debug_assertions)]
    if std::env::var_os("TUXSCULPT_TEST_MACOS").is_some() {
        return true;
    }
    cfg!(target_os = "macos")
}

type Checked = (Handover, Prepared, Vec<Diagnostic>);

/// Checks everything that can be wrong before the installer runs.
fn check(args: &PrepareArgs) -> Result<Checked, Refusal> {
    let invalid = |problem| (vec![problem], INVALID);
    let config = layers::load(&args.config, &args.set, &SystemInputs).map_err(invalid)?;
    let mac = asahi::this_mac().map_err(|problem| (vec![problem], NOT_READY))?;
    let config = asahi::for_this_mac(config).map_err(invalid)?;
    let plan =
        plan(&config, Some(&mac), Zoned::now().date()).map_err(|problems| (problems, INVALID))?;
    let local: Vec<_> = layers::local_files(&config)
        .into_iter()
        .map(|field| {
            let message = "This file is only on this computer, and the new system can't read it.";
            Diagnostic::error("local_file", &field, message.to_owned())
                .fix("Remove it. After the first start, add it to the config on the new system.")
        })
        .collect();
    if !local.is_empty() {
        return Err((local, INVALID));
    }
    let program = args.linux_program.as_deref().map(asahi::read_program);
    let program = program.transpose().map_err(invalid)?;

    let is_experimental = plan
        .warnings
        .iter()
        .any(|found| found.code == "experimental_mac");
    let agreements = [
        (
            true,
            args.yes,
            AGREE,
            "This downloads Asahi's installer from the internet and runs it as root. It makes macOS smaller and installs Fedora next to it.",
        ),
        (
            is_experimental,
            args.allow_experimental_mac,
            AGREE_TO_EXPERIMENT,
            "Linux on this Mac is experimental, and graphics aren't accelerated.",
        ),
    ];
    let missing: Vec<_> = agreements
        .into_iter()
        .filter(|(is_needed, is_given, ..)| *is_needed && !is_given)
        .map(|(_, _, flag, message)| {
            Diagnostic::general("needs_confirmation", message.to_owned())
                .fix(format!("If that's OK, add {flag}."))
        })
        .collect();
    if !missing.is_empty() {
        return Err((missing, NEEDS_CONFIRMATION));
    }

    let program = match program {
        Some(program) => program,
        None => asahi::download_program().map_err(|problem| (vec![problem], FAILED))?,
    };
    let is_agreed = |need: &Need| {
        need.kind == NeedKind::Confirmation && need.provide_with.as_deref() == Some(AGREE)
    };
    let prepared = Prepared {
        then_run: format!("{EXTRAS}/{PROGRAM_FILE} apply -c {EXTRAS}/{CONFIG_FILE} {AGREE}"),
        needs: plan
            .needs
            .into_iter()
            .filter(|need| !is_agreed(need))
            .collect(),
    };
    let handover = Handover {
        config: to_json(&config),
        program,
    };
    Ok((handover, prepared, plan.warnings))
}
