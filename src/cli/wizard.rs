//! The `wizard` command.

use std::{
    io::{self, IsTerminal as _},
    path::{Path, PathBuf},
};

use clap::Args;
use jiff::Zoned;
use serde_json::json;

use super::{
    FAILED, INVALID, Reply, hardware, inputs::SystemInputs, install::not_saved, with_note,
};
use crate::{
    config::layers,
    diagnostic::Diagnostic,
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
    let (found, note) = match hardware(args.hardware.as_deref()) {
        Ok(found) => found,
        Err(problem) => return Reply::failure(json, &[problem], INVALID),
    };
    let is_this_computer = args.hardware.is_none();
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
        Ok(Some(draft)) if is_this_computer => install(draft, &save_to),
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
            Err(error) => Reply::failure(json, &[not_saved(&error)], FAILED),
        },
    };
    with_note(reply, &note)
}

#[cfg(not(target_os = "linux"))]
fn install(mut draft: Draft, save_to: &Path) -> Reply {
    let file = match draft.keep(save_to) {
        Ok(file) => file,
        Err(error) => return Reply::failure(false, &[not_saved(&error)], FAILED),
    };
    let problem = Diagnostic::general(
        "unsupported_host",
        "Systems can only be installed from Linux so far.".to_owned(),
    )
    .fix(format!(
        "Run \"tuxsculpt apply -c {}\" from a Linux live system.",
        file.display()
    ));
    Reply::failure(false, &[problem], super::UNSUPPORTED_HOST)
}

#[cfg(target_os = "linux")]
use super::install::from_wizard as install;
