//! Checks that a config is complete, and that its choices work together, on the distro and on the
//! computer.

mod apple;
pub(crate) use self::apple::is_set_by_asahi;
mod base;
mod dev_envs;
mod devices;
mod gentoo;
mod graphics;
mod network;
mod partitions;
mod privacy;
mod software;
mod storage;

use jiff::civil::Date;

use crate::{
    config::{Config, system::DistroName},
    detect::{Disk, Hardware},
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
    checker.gentoo();
    checker.kernel();
    checker.storage(hardware);
    checker.encryption();
    checker.boot();
    checker.computer();
    checker.network();
    checker.devices();
    checker.apple();
    checker.apple_silicon(config);
    checker.graphics();
    checker.catalog_choices();
    checker.dev_envs();
    checker.packages();
    checker.theme();
    checker.users();
    checker.privacy();
    found.append(&mut checker.found);
    found
}

fn required_fields(config: &Config) -> Vec<Diagnostic> {
    let mut found = Vec::new();
    let distro = config.distro.as_ref();
    if distro.and_then(|distro| distro.name).is_none() {
        let names = DistroName::ALL.map(|name| name.to_string().to_lowercase());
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

impl<'a> Checker<'a> {
    /// Returns what's known about the disk to install to.
    fn target_disk(&self) -> Option<&'a Disk> {
        let target = self.config.disk.as_ref()?.target.as_ref()?;
        self.known_disk(target.as_str())
    }

    fn known_disk(&self, path: &str) -> Option<&'a Disk> {
        self.resolved.hardware.as_ref()?.disk(path)
    }

    /// Returns whether 2 names are for the same disk.
    fn is_same_disk(&self, one: &str, other: &str) -> bool {
        one == other
            || self
                .known_disk(one)
                .is_some_and(|disk| self.known_disk(other) == Some(disk))
    }

    fn report(&mut self, problem: Diagnostic) {
        self.found.push(problem);
    }

    /// Reports a disk or partition that can't be changed while the system runs from it.
    fn in_use(&mut self, name: &str, path: &str) {
        self.report(
            Diagnostic::error(
                "disk_in_use",
                path,
                format!("{name} can't be changed, because it's in use."),
            )
            .fix("Unmount it, and close any LUKS, LVM, or RAID volumes on it. To replace the system that's running, start from a USB stick."),
        );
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

/// Returns whether a path names a partition. Stable names end in `-part` and a number.
fn is_partition(path: &str, hardware: Option<&Hardware>) -> bool {
    let is_named_like_one = path.starts_with("/dev/disk/")
        && path.rsplit_once("-part").is_some_and(|(_, number)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        });
    is_named_like_one || hardware.is_some_and(|hardware| hardware.partition(path).is_some())
}
