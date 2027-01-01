//! The `wizard` command.

use std::{
    io::{self, IsTerminal as _},
    path::{Path, PathBuf},
};

use clap::Args;
use jiff::Zoned;
use serde_json::json;

use super::{
    hardware, host,
    inputs::SystemInputs,
    reply::{FAILED, INVALID, Reply, config_not_saved},
    with_note,
};
use crate::{
    config::layers,
    detect::Host,
    diagnostic::Diagnostic,
    readiness::Secrets,
    wizard::{self, DEFAULT_FILE, Draft, End},
};

#[derive(Debug, Args)]
pub(super) struct WizardArgs {
    /// Start with the answers in this config: a file or a preset.
    #[arg(long, value_name = "CONFIG")]
    from: Option<String>,
    /// Ask one line at a time, without drawing. Works with screen readers.
    #[arg(long)]
    plain: bool,
    /// Keep help open, and list recommended choices first.
    #[arg(long)]
    beginner: bool,
    /// Use the output of "tuxsculpt detect --json" from another computer.
    #[arg(long, value_name = "FILE")]
    hardware: Option<PathBuf>,
}

impl WizardArgs {
    /// The wizard on the live ISO.
    #[cfg(target_os = "linux")]
    pub(super) const fn on_live_system(from: Option<String>, plain: bool) -> Self {
        Self {
            from,
            plain,
            beginner: false,
            hardware: None,
        }
    }

    /// Returns whether the wizard draws on the whole screen, where log lines would garble it.
    pub(super) const fn draws(&self) -> bool {
        !self.plain
    }
}

/// Returns whether a person can see the screen and type.
pub(super) fn has_terminal() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

fn refuse(json: bool, code: &'static str, message: &str, fix: &str) -> Reply {
    let problem = Diagnostic::general(code, message.to_owned()).fix(fix);
    Reply::failure(json, &[problem], INVALID)
}

/// Returns why the wizard can't open here, if it can't.
pub(super) fn refusal(plain: bool, json: bool) -> Option<Reply> {
    if json {
        return Some(refuse(
            json,
            "usage",
            "The wizard asks questions, so it has no JSON output.",
            "Run it without \"--json\", or use \"tuxsculpt plan --json\" with a config.",
        ));
    }
    (!plain && !has_terminal()).then(|| {
        refuse(
            json,
            "needs_terminal",
            "The wizard needs a terminal.",
            "Run it in a terminal, or add \"--plain\" to answer from standard input.",
        )
    })
}

/// Opens the wizard. Returns the draft to apply, or `None` when the user quit.
pub(super) fn open(
    draft: Draft,
    save_to: &Path,
    plain: bool,
    beginner: bool,
) -> Result<Option<Draft>, Reply> {
    let result = if plain {
        wizard::line_by_line(draft, save_to, beginner)
    } else {
        wizard::full_screen(draft, save_to.to_owned(), beginner)
    };
    match result {
        Ok((End::Quit, _)) => Ok(None),
        Ok((End::Install, draft)) => Ok(Some(draft)),
        Err(error) => {
            let message = format!("Couldn't use the terminal: {error}.");
            let problem = Diagnostic::general("terminal", message).fix("Try it with \"--plain\".");
            Err(Reply::failure(false, &[problem], FAILED))
        }
    }
}

/// Runs the wizard, then saves or installs what it made, as the user chose.
pub(super) fn run(args: WizardArgs, json: bool) -> Reply {
    run_with(args, json, Secrets::from_environment())
}

/// Does the same with secrets that are known already.
pub(super) fn run_with(args: WizardArgs, json: bool, given: Secrets) -> Reply {
    if let Some(refusal) = refusal(args.plain, json) {
        return refusal;
    }
    // The wizard reads its answers there, so a config can't come from it too.
    if args.from.as_deref() == Some("-") {
        return refuse(
            json,
            "usage",
            "The wizard can't read a config from standard input.",
            "Save the config to a file, then use \"--from <file>\".",
        );
    }
    let document = match &args.from {
        Some(source) => match layers::read_document(source, &SystemInputs) {
            Ok(document) => document,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        },
        None => json!({}),
    };
    let (mut found, note) = match hardware(args.hardware.as_deref()) {
        Ok(found) => found,
        Err(problem) => return Reply::failure(json, &[problem], INVALID),
    };
    let is_this_computer = args.hardware.is_none();
    // The questions don't set folders to keep, so it's enough to look for them once.
    let config = serde_json::from_value(document.clone());
    if let (Ok(config), Some(found), true) = (config, &mut found, is_this_computer)
        && let Err(unplanned) = super::find_kept(&config, found)
    {
        return Reply::failure(json, &unplanned.problems, unplanned.code);
    }
    let mut draft = Draft::new(document, found, Zoned::now().date());
    let opened = args.from.map(PathBuf::from).filter(|path| path.is_file());
    let save_to = opened
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_FILE));
    if let Some(file) = opened {
        draft.opened(file);
    }
    let reply = match open(draft, &save_to, args.plain, args.beginner) {
        Err(reply) => reply,
        Ok(None) => Reply::success(String::new()),
        Ok(Some(draft)) if is_this_computer => install(draft, &save_to, given),
        Ok(Some(mut draft)) => match draft.keep(&save_to) {
            Ok(file) => refuse(
                json,
                "another_computer",
                "These answers are for another computer, so nothing was installed.",
                &format!(
                    "Run \"tuxsculpt apply -c {}\" on that computer.",
                    file.display()
                ),
            ),
            Err(error) => Reply::failure(json, &[config_not_saved(&error)], FAILED),
        },
    };
    with_note(reply, &note)
}

fn install(draft: Draft, save_to: &Path, given: Secrets) -> Reply {
    if Host::current().is_some() {
        return install_from_host(draft, save_to);
    }
    install_here(draft, save_to, given)
}

/// Saves the config, then offers what Windows and macOS can do with it.
fn install_from_host(mut draft: Draft, save_to: &Path) -> Reply {
    let file = match draft.keep(save_to) {
        Ok(file) => file,
        Err(error) => return Reply::failure(false, &[config_not_saved(&error)], FAILED),
    };
    match draft.config() {
        Ok(config) => host::from_wizard(&config, &file.display().to_string()),
        Err(problem) => Reply::failure(false, &[problem], INVALID),
    }
}

#[cfg(not(target_os = "linux"))]
fn install_here(_draft: Draft, _save_to: &Path, _given: Secrets) -> Reply {
    Reply::unsupported_host(false)
}

#[cfg(target_os = "linux")]
use super::install::from_wizard as install_here;
