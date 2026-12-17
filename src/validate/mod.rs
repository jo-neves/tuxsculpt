//! Checks that a config is complete, and that its choices work together, on the distro and on the
//! computer.

mod base;
mod graphics;
mod software;
mod storage;

use jiff::civil::Date;

use crate::{
    config::{Config, system::DistroName},
    detect::Hardware,
    diagnostic::Diagnostic,
    resolve::{Resolved, resolve},
};

/// Returns every problem with a config, errors and warnings, in config order within each topic.
///
/// Checks against `hardware` only run when the target disk is in that computer. `today` decides
/// which releases still get updates.
#[must_use]
pub fn validate(config: &Config, hardware: Option<&Hardware>, today: Date) -> Vec<Diagnostic> {
    let mut found = required_fields(config);
    let Some(resolved) = resolve(config, hardware) else {
        // Everything else depends on the distro.
        return found;
    };
    let mut checker = Checker {
        config: &resolved.config,
        resolved: &resolved,
        distro: resolved.target.distro,
        today,
        found: Vec::new(),
    };
    checker.distro();
    checker.init();
    checker.kernel();
    checker.storage(hardware);
    checker.encryption();
    checker.boot();
    checker.computer();
    checker.graphics();
    checker.catalog_choices();
    checker.packages();
    checker.users();
    checker.privacy();
    found.append(&mut checker.found);
    found
}

fn required_fields(config: &Config) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let distro = config.distro.as_ref();
    if distro.and_then(|distro| distro.name).is_none() {
        let names = DistroName::ALL.map(|name| format!("\"{}\"", name.to_string().to_lowercase()));
        found.push(
            missing(
                "distro.name",
                "The config doesn't say which distro to install.",
            )
            .fix(format!("Set it to {}, or start from a preset.", or(&names))),
        );
    }
    let disk = config.disk.as_ref();
    if disk.and_then(|disk| disk.target.as_ref()).is_none() {
        found.push(
            missing("disk.target", "The config doesn't say where to install.").fix(
                "Set it to a disk, like \"/dev/disk/by-id/…\", or to \"image\". Run \"tuxsculpt detect\" to list your disks.",
            ),
        );
    }
    found
}

/// Collects problems, with one method for each topic.
struct Checker<'a> {
    /// The config with defaults filled in.
    config: &'a Config,
    resolved: &'a Resolved,
    distro: DistroName,
    today: Date,
    found: Vec<Diagnostic>,
}

impl Checker<'_> {
    fn report(&mut self, problem: Diagnostic) {
        self.found.push(problem);
    }

    /// Reports a field that another field needs.
    fn require(&mut self, is_set: bool, path: &str, message: &str, fix: &str) {
        if !is_set {
            self.report(missing(path, message).fix(fix));
        }
    }
}

fn missing(path: &str, message: &str) -> Diagnostic {
    Diagnostic::error("missing_field", path, message.to_owned())
}

/// Joins words as "a, b, or c".
fn or(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [word] => word.clone(),
        [first, second] => format!("{first} or {second}"),
        [first @ .., last] => format!("{}, or {last}", first.join(", ")),
    }
}
