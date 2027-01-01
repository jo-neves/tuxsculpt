//! Plans the upgrade to another release of a distro.

use std::collections::BTreeSet;

use jiff::civil::Date;

use super::{Action, Phase, Step};
use crate::{
    catalog::{Catalog, Releases},
    config::system::DistroName,
    diagnostic::Diagnostic,
};

/// The numbers of a release, such as 26 and 4 for `26.04`.
type Number = (u32, u32);

fn number(release: &str) -> Option<Number> {
    let (major, minor) = release.split_once('.').unwrap_or((release, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Returns the release to upgrade `current` to: `wanted`, or the newest one that the distro allows
/// from there. `None` when the system already has it.
pub(super) fn target(
    distro: DistroName,
    current: &str,
    wanted: Option<&str>,
    today: Date,
) -> Result<Option<String>, Diagnostic> {
    let Some(releases) = Catalog::get().releases(distro) else {
        return match wanted {
            Some(_) => Err(problem(
                "unknown_release",
                format!("{distro} has no releases, only newer packages."),
                "Upgrade without \"--to\".".to_owned(),
            )),
            None => Ok(None),
        };
    };
    let newest = newest(distro, current, releases, today);
    let Some(wanted) = wanted else {
        return Ok(newest);
    };
    if wanted == current {
        return Ok(None);
    }
    let use_newest = newest.as_ref().map_or_else(
        || format!("Stay on {current} for now."),
        |newest| format!("Use \"{newest}\"."),
    );
    let Some(&end) = releases.ends.get(wanted) else {
        let message = format!("{distro} {wanted} isn't a release tuxsculpt can upgrade to.");
        return Err(problem("unknown_release", message, use_newest));
    };
    if number(wanted) < number(current) {
        let message = format!("This system already has {distro} {current}, which is newer.");
        let fix = "To go back to an older release, reinstall the system.".to_owned();
        return Err(problem("older_release", message, fix));
    }
    if end < today {
        let message = format!("{distro} {wanted} stopped getting updates on {end}.");
        return Err(problem("release_ended", message, use_newest));
    }
    if !is_reachable(distro, current, wanted, releases) {
        let message = format!("{distro} {current} can't be upgraded to {wanted} directly.");
        let first = newest.map_or(use_newest, |newest| {
            format!("Upgrade to {newest} first, then to {wanted}.")
        });
        return Err(problem("unreachable_release", message, first));
    }
    Ok(Some(wanted.to_owned()))
}

fn problem(code: &'static str, message: String, fix: String) -> Diagnostic {
    Diagnostic::general(code, message).fix(fix)
}

/// Returns the newest release that `current` can be upgraded to and that still gets updates. Never
/// one that's newer than what `tuxsculpt` installs, because that's the one it's tested with.
fn newest(distro: DistroName, current: &str, releases: &Releases, today: Date) -> Option<String> {
    let (current_number, default) = (number(current), number(&releases.default));
    let allowed = releases.ends.iter().filter(|(name, end)| {
        let number = number(name);
        **end >= today
            && number > current_number
            && number <= default
            && is_reachable(distro, current, name, releases)
    });
    let newest = allowed.max_by_key(|(name, _)| number(name))?;
    Some(newest.0.clone())
}

/// Returns whether the distro supports the upgrade without other releases in between.
fn is_reachable(distro: DistroName, current: &str, next: &str, releases: &Releases) -> bool {
    let (Some(from), Some(to)) = (number(current), number(next)) else {
        return false;
    };
    match distro {
        DistroName::Debian => {
            let known = releases.ends.keys().filter_map(|name| number(name));
            known.filter(|known| *known > from).min() == Some(to)
        }
        DistroName::Ubuntu => {
            // One every 6 months, and every 2 years one with long support.
            let following = match from {
                (year, 4) => (year, 10),
                (year, _) => (year + 1, 4),
            };
            let has_long_support = |(year, month): Number| year % 2 == 0 && month == 4;
            to == following || (has_long_support(from) && to == (from.0 + 2, 4))
        }
        DistroName::Fedora => to.0.saturating_sub(from.0) <= 2,
        DistroName::Alpine => from < to,
        DistroName::Arch | DistroName::Gentoo => false,
    }
}

/// Returns the steps of an upgrade to `release`. Without a release, the packages only get newer.
/// `all` has every step of the system, and `there` the repos that it has files of.
pub(super) fn steps(
    distro: DistroName,
    release: Option<&str>,
    all: &[Step],
    there: &BTreeSet<String>,
) -> Vec<Step> {
    let update = Step::new(
        Phase::Packages,
        "upgrade.update",
        "Update every package".to_owned(),
        Action::UpdateSystem,
    );
    let Some(release) = release else {
        return vec![update];
    };
    let repos = all.iter().filter_map(|step| match &step.action {
        // Flathub is the same for every release, and its steps have other IDs.
        Action::AddRepo { repo, .. } if step.id.starts_with("repo.") => Some(repo.clone()),
        _ => None,
    });
    let repos: Vec<_> = repos.collect();
    let dropped = there.iter().filter(|repo| !repos.contains(repo));
    let dropped_repos = dropped.cloned().collect();
    let prepare = Step::new(
        Phase::Packages,
        "upgrade.prepare",
        format!("Prepare the upgrade to {distro} {release}"),
        Action::PrepareUpgrade {
            distro,
            release: release.to_owned(),
            repos,
            dropped_repos,
        },
    );
    let is_offline = distro == DistroName::Fedora;
    let when = if is_offline {
        " during the next restart"
    } else {
        ""
    };
    let install = Step::new(
        Phase::Packages,
        "upgrade.install",
        format!("Upgrade to {distro} {release}{when}"),
        Action::UpgradeSystem {
            distro,
            release: release.to_owned(),
        },
    );
    let restart = is_offline.then(|| {
        Step::new(
            Phase::Packages,
            "upgrade.restart",
            "Restart this computer".to_owned(),
            Action::Restart,
        )
    });
    [update, prepare, install]
        .into_iter()
        .chain(restart)
        .collect()
}

/// Says what happens to the repos that stayed after the config dropped them.
pub(super) fn about_dropped_repos(steps: &[Step]) -> Vec<Diagnostic> {
    let prepared = steps.iter().find_map(|step| match &step.action {
        Action::PrepareUpgrade {
            distro,
            release,
            dropped_repos,
            ..
        } => Some((distro, release, dropped_repos)),
        _ => None,
    });
    let Some((distro, release, dropped)) = prepared else {
        return Vec::new();
    };
    let about = |repo: &String| {
        let message = format!(
            "The package repo {repo} is still on this system, but not in the config. The upgrade turns it off if it has nothing for {distro} {release} yet."
        );
        let path = "package_management.third_party_repos";
        Diagnostic::warning("repo_not_in_config", path, message)
    };
    dropped.iter().map(about).collect()
}

/// Returns the step that stops an upgrade which waits for a restart.
pub(super) fn cancel() -> Step {
    Step::new(
        Phase::Packages,
        "upgrade.cancel",
        "Remove the prepared upgrade".to_owned(),
        Action::CancelUpgrade,
    )
}
