//! Plans a change to an installed system: only what differs from what was applied last.

use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{
    Mode, Plan, Step,
    action::{Action, Manager, PasswordSource, Phase},
    plan_id,
    review::{self, CodeKind, Need, NeedKind, RunsCode},
    steps, upgrades,
};
use crate::{
    catalog::{CATALOG_VERSION, FIXED_AFTER_INSTALL, RISKY_TO_CHANGE, is_below},
    config::{
        Config,
        hardware::{Network, NetworkManager},
        security::{Account, AmnesicHome, SESSION_USER},
        software::GitSshKey,
        storage::DualBoot,
        system::{DistroName, SnapshotTool},
    },
    detect::Hardware,
    diagnostic::{Diagnostic, Severity},
    resolve::{Resolved, resolve},
    text::{count, hex},
    validate::validate,
};

/// What to do about a release that stops getting updates.
pub(crate) const USE_UPGRADE: &str = "Upgrade it with \"tuxsculpt system-upgrade\".";

/// Only an upgrade changes it.
const RELEASE: &str = "distro.release";

/// More options that a change can't touch. They follow from the fixed ones, or need other work than
/// `tuxsculpt` can do on a running system.
const ALSO_FIXED: [&str; 5] = [
    "boot.firmware",
    "boot.secure_boot",
    RELEASE,
    "dual_boot.linux_size",
    "dual_boot.system",
];

/// The options that each step reads besides its own section. It runs again when one changes.
const READS: [(&str, &[&str]); 14] = [
    (
        "configure.gentoo",
        &[
            "audio.server",
            "boot.loader",
            "desktop.environments",
            "distro.mirrors",
            "kernel",
            "shell.desktop_shell",
        ],
    ),
    ("configure.apple", &["kernel"]),
    ("configure.audio", &[NEW_USERS]),
    ("configure.graphics", &["kernel"]),
    (
        "configure.desktop",
        &[
            "themes",
            "shell",
            "locale.keyboard_layouts",
            "audio",
            NEW_USERS,
        ],
    ),
    ("configure.fonts", &["desktop.environments"]),
    ("configure.shell", &["themes", NEW_USERS]),
    (
        "configure.themes",
        &["desktop", RELEASE, NEW_USERS, THEMED_APP],
    ),
    ("configure.boot", &["kernel"]),
    (HANDOVER, &[NEW_USERS]),
    (
        "configure.privacy",
        &["apps.catalog", "network.manager", NEW_USERS],
    ),
    (
        "configure.security",
        &[
            "printing.discovery",
            "privacy.tor",
            "privacy.tor_apps",
            "privacy.tor_bridges",
        ],
    ),
    (
        "boot.install",
        &[
            "apple.fn_keys",
            "kernel",
            "hardware.microcode",
            "locale.console_keymap",
            "locale.keyboard_layouts",
            RELEASE,
            NVIDIA,
        ],
    ),
    ("users.", &["users.privilege_tool"]),
];

/// Stands for every package with a kernel that `tuxsculpt` compiled, whose names depend on the version.
pub(crate) const COMPILED_KERNEL: &str = "linux-tuxsculpt";

/// Warnings about compiling a kernel, which only matter to a change that does.
const ABOUT_COMPILING: [&str; 3] = ["compiles_kernel", "little_memory", "only_drivers_in_use"];

/// Recipes that replace the version from before, instead of keeping both.
const REPLACED: [&str; 5] = ["clojure", "go", "ocaml", "scala", "zig"];
/// The step that sets up Git.
pub(crate) const GIT_STEP: &str = "configure.apps.git";
/// What decides whether a change creates an SSH key, which is when it needs the passphrase.
const NEW_SSH_KEY: [&str; 3] = [
    "apps.git.ssh_key",
    "apps.git.ssh_key_passphrase",
    "apps.git.user",
];

/// Where apt and apk have their repos, which name the release. dnf fills it in by itself.
const REPO_FILES: [&str; 2] = ["/etc/apt/", "/etc/apk/repositories"];

/// The step that writes the files of Ansible and Nix.
const HANDOVER: &str = "configure.config_management";

/// These aren't options. They're changes that follow from the steps instead of from 1 option.
const NEW_USERS: &str = "(new users)";
const THEMED_APP: &str = "(new app with colors)";
/// Its modules are in the initramfs.
const NVIDIA: &str = "(nvidia)";

/// Apps that get their colors from the theme, by package name. Installing one applies the theme
/// again.
pub(crate) const THEMED_APPS: [&str; 7] = [
    "alacritty",
    "foot",
    "ghostty",
    "kitty",
    "wezterm",
    "neovim",
    "slick-greeter",
];

/// Returns what Asahi's installer leaves on a Mac with Apple's own processor, as if `config` had
/// only asked for that. Setting up the rest is then a change like any other. `None` when the config
/// doesn't name a distro.
#[must_use]
pub fn installed_by_asahi(config: &Config, hardware: &Hardware) -> Option<Applied> {
    let config = resolve(config, Some(hardware))?.config;
    let config = Config {
        distro: config.distro,
        init: config.init,
        disk: config.disk,
        dual_boot: config.dual_boot.map(|dual_boot| DualBoot {
            clock: None,
            ..dual_boot
        }),
        boot: config.boot,
        network: Some(Network {
            manager: Some(NetworkManager::Networkmanager),
            ..Network::default()
        }),
        ..Config::default()
    };
    let resolved = resolve(&config, Some(hardware))?;
    let steps = steps::steps(&resolved, false);
    let plan_id = plan_id(&resolved.config, &[], &steps);
    Some(Applied {
        plan_id,
        config: resolved.config,
        password_digests: BTreeMap::new(),
        steps,
    })
}

/// What was applied to a system last. Changes start from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Applied {
    /// The plan's ID.
    pub plan_id: String,
    /// The config with its defaults filled in, and without password hashes.
    pub config: Config,
    /// A digest of each user's password hash, to notice a new one. Hashes have a salt, so nobody can
    /// use the digest to look for the password.
    pub password_digests: BTreeMap<String, String>,
    /// Every step that makes the system what it is.
    pub steps: Vec<Step>,
}

impl Applied {
    /// Remembers a whole plan and the resolved `config` it's for.
    #[must_use]
    pub fn new(plan: &Plan, config: &Config) -> Self {
        let digests = accounts(config).filter_map(|account| {
            let hash = account.password_hash.as_ref()?;
            let digest = hex(&Sha256::digest(hash.as_str()));
            Some((account.name.as_str().to_owned(), digest))
        });
        Self {
            plan_id: plan.plan_id.clone(),
            password_digests: digests.collect(),
            config: {
                let mut config = Config {
                    schema: None,
                    extends: None,
                    ..config.without_password_hashes()
                };
                forget_kept(&mut config);
                config
            },
            steps: plan.steps.clone(),
        }
    }

    /// Returns the same system before its kernel was compiled, so that a change to its config compiles
    /// the kernel again. `None` when it doesn't have a compiled one.
    #[must_use]
    pub fn without_compiled_kernel(&self) -> Option<Self> {
        let mut before = self.clone();
        before
            .steps
            .retain(|step| !matches!(step.action, Action::BuildKernel { .. }));
        if before.steps.len() == self.steps.len() {
            return None;
        }
        // What starts the kernel and what's built for it depend on its options.
        before.config.kernel.as_mut()?.version = None;
        Some(before)
    }

    /// Returns the names of what was installed with `managers`.
    #[must_use]
    pub fn packages(&self, managers: &[Manager]) -> BTreeSet<&str> {
        packages(&self.steps, managers, |_| true)
    }

    /// Returns the services that were turned on.
    #[must_use]
    pub fn services(&self) -> Vec<&str> {
        services(&self.steps, true)
    }
}

/// A planned change.
#[derive(Debug, Clone)]
pub struct Change {
    /// What the change does.
    pub plan: Plan,
    /// Everything that makes the system what it is afterwards.
    pub complete: Plan,
    /// What to remember afterwards.
    pub applied: Applied,
    /// The new config, with every choice made.
    pub resolved: Resolved,
}

/// The programs that remove packages: on Arch, `pacman` also removes what came from the AUR.
const REMOVERS: [(Manager, &[Manager]); 2] = [
    // First, because the program itself goes with the last app.
    (Manager::Flatpak, &[Manager::Flatpak]),
    (Manager::Native, &[Manager::Native, Manager::Aur]),
];

/// Plans the change from what was applied last to `config`, which can leave out what can't change.
/// `edited` has the files that were edited since, with the steps that wrote each one.
///
/// # Errors
///
/// Returns every problem found, including warnings, when at least one is an error.
pub fn change(
    from: &Applied,
    config: &Config,
    hardware: Option<&Hardware>,
    edited: &BTreeMap<String, Vec<String>>,
    today: Date,
) -> Result<Change, Vec<Diagnostic>> {
    change_to(from, config, hardware, edited, today, Goal::Config)
}

/// What a change leads to.
#[derive(Clone, Copy)]
enum Goal<'a> {
    /// What a config asks for.
    Config,
    /// The steps that made the system what it was. A newer catalog could plan others.
    Recorded(&'a [Step]),
    /// Another release of the distro, or only newer packages without one. With the repos that the
    /// system has files of.
    Upgrade(Option<&'a str>, &'a BTreeSet<String>),
}

/// Plans the upgrade to `release`, or to the newest one when it's left out. `None` when the system
/// has it already. `edited` is as in [`change`], and `repos` has the IDs of the repos from outside the
/// distro that the system still uses.
///
/// # Errors
///
/// Fails like [`change`], and when the distro doesn't support the upgrade.
pub fn upgrade(
    from: &Applied,
    release: Option<&str>,
    hardware: Option<&Hardware>,
    edited: &BTreeMap<String, Vec<String>>,
    today: Date,
    repos: &BTreeSet<String>,
) -> Result<Option<Change>, Vec<Diagnostic>> {
    let mut config = from.config.clone();
    let Some(distro) = &mut config.distro else {
        return Ok(None);
    };
    let Some(name) = distro.name else {
        return Ok(None);
    };
    let current = distro.release.as_deref().unwrap_or_default();
    let target =
        upgrades::target(name, current, release, today).map_err(|problem| vec![problem])?;
    if target.is_none() && !matches!(name, DistroName::Arch | DistroName::Gentoo) {
        return Ok(None);
    }
    if target.is_some() {
        distro.release.clone_from(&target);
    }
    let goal = Goal::Upgrade(target.as_deref(), repos);
    change_to(from, &config, hardware, edited, today, goal).map(Some)
}

/// Removes the folders to keep, which only say how to install.
fn forget_kept(config: &mut Config) {
    if let Some(disk) = &mut config.disk {
        disk.keep = None;
    }
}

fn change_to(
    from: &Applied,
    config: &Config,
    hardware: Option<&Hardware>,
    edited: &BTreeMap<String, Vec<String>>,
    today: Date,
    goal: Goal,
) -> Result<Change, Vec<Diagnostic>> {
    let mut config = with_fixed(&from.config, config);
    forget_kept(&mut config);
    // It may be on or off since the install, which decided what the system starts with.
    let hardware = hardware.map(|hardware| Hardware {
        secure_boot: None,
        ..hardware.clone()
    });
    let hardware = hardware.as_ref();
    let found = validate(&config, hardware, today);
    let Some(resolved) = resolve(&config, hardware) else {
        return Err(found);
    };
    let (old, new) = (leaves(&from.config), leaves(&resolved.config));
    let mut changed = differences(&old, &new);
    // An upgrade is only undone without a snapshot while the packages are still the old ones, so what
    // depends on the release is still the same.
    let has_new_release = !matches!(goal, Goal::Config) && changed.remove(RELEASE);
    let fixed = fixed_problems(&changed, &old);
    if !fixed.is_empty() {
        return Err(fixed);
    }
    if has_new_release && matches!(goal, Goal::Upgrade(..)) {
        changed.insert(RELEASE.to_owned());
    }
    // The disk is in use and has data, which only matters to an install.
    let mut found: Vec<_> = found
        .into_iter()
        .filter_map(|problem| about_change(problem, goal))
        .collect();
    let mut all = match goal {
        Goal::Config | Goal::Upgrade(..) => steps::steps(&resolved, false),
        Goal::Recorded(steps) => steps.to_vec(),
    };
    found.extend(loader_problem(&resolved, &from.steps, &all));
    changed.extend(derived_differences(from, &resolved.config, &all));
    let mut work = Work::new(from, &resolved, &changed, &all);
    if let Goal::Upgrade(release, repos) = goal {
        work.upgrade = upgrades::steps(resolved.target.distro, release, &all, repos);
        found.extend(upgrades::about_dropped_repos(&work.upgrade));
        if !takes_snapshots(&from.config) {
            found.push(no_way_back());
        }
    }
    found.extend(disk_problem(&resolved, hardware, &work));
    if found.iter().any(Diagnostic::is_error) {
        return Err(found);
    }
    found.extend(kept(from, &resolved.config, &all));
    found.extend(handed_over(from, &resolved.config, &work));
    found.extend(forgotten(from, &resolved.config, &work, &all));

    let is_same = work.is_empty() && changed.iter().all(|path| is_reference_only(path));
    let steps = if is_same {
        Vec::new()
    } else {
        work.into_steps(takes_snapshots(&from.config))
    };
    let compiles = compiles_kernel(&steps);
    found.retain(|problem| compiles || !ABOUT_COMPILING.contains(&problem.code));
    let runs_code = new_code(from, &resolved, hardware, &steps);
    let needs = needs(&resolved, &steps, &runs_code, &changed, edited);
    // The partitions are what they were, whatever the defaults are by now.
    let is_storage = |step: &Step| (Phase::Partition..=Phase::Mount).contains(&step.phase);
    all.retain(|step| !is_storage(step));
    all.splice(
        1..1,
        from.steps.iter().filter(|step| is_storage(step)).cloned(),
    );
    let plan = Plan {
        mode: Mode::Manage,
        plan_id: plan_id(&resolved.config, &[], &steps),
        catalog_version: CATALOG_VERSION,
        erases_data: false,
        disks: Vec::new(),
        steps,
        runs_code,
        needs,
        warnings: found,
    };
    let complete = Plan {
        steps: all,
        ..plan.clone()
    };
    Ok(Change {
        applied: Applied::new(&complete, &resolved.config),
        plan,
        complete,
        resolved,
    })
}

/// Returns what validating a config found, when it matters to a change. The disk and other fixed parts
/// only matter to an install.
fn about_change(problem: Diagnostic, goal: Goal) -> Option<Diagnostic> {
    if !problem.path.as_deref().is_some_and(is_fixed) {
        return Some(problem);
    }
    let is_about_end = matches!(problem.code, "release_ended" | "release_ends_soon");
    let is_wanted = is_about_end && !matches!(goal, Goal::Recorded(_));
    is_wanted.then(|| {
        // The system has it already, so it's no reason to refuse the change here.
        Diagnostic {
            severity: Severity::Warning,
            ..problem
        }
        .fix(USE_UPGRADE)
    })
}

/// What the config of a change doesn't say, and going back needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    /// The files that were replaced or added.
    pub files: Vec<String>,
    /// The services that were on and got turned off.
    pub services: Vec<String>,
    /// Whether every package was updated.
    pub updated_packages: bool,
}

/// Plans going back from `after` to `before`, without a snapshot. `edited` is as in [`change`]. Never
/// runs scripts again, and leaves passwords as they are.
///
/// # Errors
///
/// Fails like [`change`].
pub fn undo(
    after: &Applied,
    before: &Applied,
    hardware: Option<&Hardware>,
    recorded: &Recorded,
    edited: &BTreeMap<String, Vec<String>>,
    today: Date,
) -> Result<Change, Vec<Diagnostic>> {
    let goal = Goal::Recorded(&before.steps);
    let mut change = change_to(after, &before.config, hardware, edited, today, goal)?;
    let plan = &mut change.plan;
    plan.steps.retain(|step| {
        !matches!(
            step.action,
            Action::RunScript { .. }
                | Action::CopyFile { .. }
                | Action::ApplyDotfiles { .. }
                | Action::CloneRepository { .. }
        )
    });
    for step in &mut plan.steps {
        if let Action::CreateUser { password, .. } = &mut step.action {
            *password = PasswordSource::Unchanged;
        }
    }
    let on = services(&plan.steps, true);
    let services = without(&recorded.services, |name| {
        on.contains(&name) || !from_off(after, name)
    });
    let mut restores = Vec::new();
    if !services.is_empty() {
        restores.push(Step::new(
            Phase::Services,
            "services.restore",
            format!(
                "Turn on {}: {}",
                count(services.len(), "service"),
                services.join(", ")
            ),
            Action::EnableServices { services },
        ));
    }
    if !recorded.files.is_empty() {
        let paths = recorded.files.clone();
        restores.push(Step::new(
            Phase::PostInstall,
            "files.restore",
            format!("Put back {}", count(paths.len(), "file")),
            Action::RestoreFiles { paths },
        ));
    }
    if plan.steps.is_empty() {
        // Also when nothing differs, so that the change counts as undone.
        plan.steps.push(record_step());
    }
    // Before the boot menu is written, because the files can be a part of it.
    let is_after = |step: &Step| {
        matches!(step.action, Action::InstallBootloader { .. }) || step.phase == Phase::State
    };
    let position = plan.steps.iter().position(is_after);
    let position = position.unwrap_or(plan.steps.len());
    plan.steps.splice(position..position, restores);
    let release = |applied: &Applied| applied.config.distro.clone()?.release;
    let is_offline = change.resolved.target.distro == DistroName::Fedora;
    if is_offline && release(after) != release(before) {
        let position = plan
            .steps
            .iter()
            .position(|step| step.phase > Phase::BackUp);
        let position = position.unwrap_or(plan.steps.len());
        plan.steps.insert(position, upgrades::cancel());
    }
    let has_packages = |step: &Step| {
        matches!(
            step.action,
            Action::InstallPackages { .. } | Action::RemovePackages { .. }
        )
    };
    if plan.steps.iter().any(has_packages) {
        let message = "There's no snapshot to go back to, so packages are removed and installed again. Removed packages may come back in a newer version, and without the data they deleted.";
        plan.warnings.push(limit("undo_without_snapshot", message));
    }
    if recorded.updated_packages {
        let message = "There's no snapshot to go back to, so packages that were updated keep their newer versions.";
        plan.warnings.push(limit("packages_stay_new", message));
    }
    plan.needs.clear();
    plan.runs_code.clear();
    plan.needs.extend(replaces_edited(&plan.steps, edited));
    plan.plan_id = plan_id(&change.resolved.config, &[], &plan.steps);
    change.applied = Applied {
        password_digests: after.password_digests.clone(),
        ..before.clone()
    };
    Ok(change)
}

/// Plans going back from `after` to `before` with the snapshot that was taken before `number`, the
/// number of the change. `edited` is as in [`change`].
///
/// # Errors
///
/// Fails like [`change`].
pub fn restore(
    after: &Applied,
    before: &Applied,
    number: u32,
    hardware: Option<&Hardware>,
    recorded: &Recorded,
    edited: &BTreeMap<String, Vec<String>>,
    today: Date,
) -> Result<Change, Vec<Diagnostic>> {
    let mut change = undo(after, before, hardware, recorded, edited, today)?;
    let plan = &mut change.plan;
    let is_cancel = |step: &Step| step.action == Action::CancelUpgrade;
    let cancel = plan.steps.iter().position(is_cancel);
    let mut steps = vec![check_step()];
    steps.extend(snapshot_steps());
    steps.extend(cancel.map(|position| plan.steps.remove(position)));
    steps.push(Step::new(
        Phase::PostInstall,
        "snapshot.restore",
        format!("Go back to the snapshot from before change {number}"),
        Action::RestoreSnapshot { change: number },
    ));
    steps.push(record_step());
    let message = "Users, passwords, logs and the files in /home and /root stay as they are now.";
    plan.warnings = vec![limit("undo_from_snapshot", message)];
    plan.steps = steps;
    plan.plan_id = plan_id(&change.resolved.config, &[], &plan.steps);
    Ok(change)
}

/// Says what going back can't do.
fn limit(code: &'static str, message: &str) -> Diagnostic {
    Diagnostic {
        severity: Severity::Warning,
        ..Diagnostic::general(code, message.to_owned())
    }
}

/// Says that packages can't go back without a snapshot.
fn no_way_back() -> Diagnostic {
    let message = "This system takes no snapshots, so an upgrade can't be undone once its packages are installed.";
    limit("no_way_back", message).fix("Back up your files first.")
}

/// Returns whether a config turned a service off.
fn from_off(applied: &Applied, service: &str) -> bool {
    services(&applied.steps, false).contains(&service)
}

/// The steps of a change, in groups that decide their order.
#[derive(Default)]
struct Work {
    /// The upgrade to another release, before everything else.
    upgrade: Vec<Step>,
    /// Services that nothing asks for anymore.
    stopped: Vec<String>,
    /// Removed first, because new packages may conflict with them.
    removed_first: Vec<(Manager, Vec<String>)>,
    steps: Vec<Step>,
    /// Kernels and other parts that the system starts from. Removed once the new ones can start.
    removed_last: Vec<String>,
    /// Whether a step that wrote files or unpacked a release isn't needed anymore.
    leaves_files: bool,
}

impl Work {
    /// Returns whether a step that adds or sets up something fits `is_wanted`.
    fn has_step(&self, is_wanted: impl Fn(&Step) -> bool) -> bool {
        self.steps.iter().any(is_wanted)
    }

    /// Returns whether it turns off services or removes apps, and not only what the system starts from.
    fn removes_early(&self) -> bool {
        !self.stopped.is_empty() || !self.removed_first.is_empty()
    }

    fn new(from: &Applied, resolved: &Resolved, changed: &BTreeSet<String>, all: &[Step]) -> Self {
        let mut work = Self::default();
        let on = services(all, true);
        work.stopped = services(&from.steps, true)
            .into_iter()
            .filter(|service| !on.contains(service))
            .map(str::to_owned)
            .collect();
        for (remover, managers) in REMOVERS {
            let wanted = packages(all, managers, |_| true);
            let gone = |is_base: bool| -> Vec<String> {
                let had = packages(&from.steps, managers, |phase| {
                    (phase <= Phase::Bootloader) == is_base
                });
                let gone = had.difference(&wanted);
                // The same package can come from the backports of another release.
                let is_wanted = |name: &str| {
                    let distro = resolved.target.distro;
                    wanted.iter().any(|other| same_package(distro, name, other))
                };
                gone.filter(|name| !is_wanted(name))
                    .map(|name| (*name).to_owned())
                    .collect()
            };
            let first = gone(false);
            if !first.is_empty() {
                work.removed_first.push((remover, first));
            }
            work.removed_last.extend(gone(true));
        }
        if compiles_kernel(&from.steps) && !compiles_kernel(all) {
            work.removed_last.push(COMPILED_KERNEL.to_owned());
        }
        // An app can move from one phase to another.
        let last = &work.removed_last;
        for (_, names) in &mut work.removed_first {
            names.retain(|name| !last.contains(name));
        }
        work.removed_first.retain(|(_, names)| !names.is_empty());
        work.leaves_files = from.steps.iter().any(|old| {
            matches!(
                old.action,
                Action::Configure { .. } | Action::CopyFile { .. }
            ) && !all.iter().any(|step| step.id == old.id)
        }) || from.steps.iter().any(|old| {
            matches!(old.action, Action::InstallRelease { .. })
                && !all.iter().any(|step| step.action == old.action)
        });
        let steps = all.iter();
        work.steps = steps
            .filter_map(|step| needed(from, resolved, changed, step))
            .collect();
        work
    }

    fn is_empty(&self) -> bool {
        self.upgrade.is_empty()
            && self.stopped.is_empty()
            && self.removed_first.is_empty()
            && self.removed_last.is_empty()
            && self.steps.is_empty()
            && !self.leaves_files
    }

    fn touches_boot(&self) -> bool {
        let changes_boot = |step: &Step| matches!(step.action, Action::InstallBootloader { .. });
        !self.removed_last.is_empty() || self.steps.iter().any(changes_boot)
    }

    /// Puts everything in order. The steps before the first change make it possible to go back.
    fn into_steps(self, takes_snapshot: bool) -> Vec<Step> {
        if self.is_empty() {
            return vec![record_step()];
        }
        let mut steps = vec![check_step()];
        if takes_snapshot {
            steps.extend(snapshot_steps());
        }
        steps.extend(self.upgrade);
        if !self.stopped.is_empty() {
            let names = self.stopped.join(", ");
            steps.push(Step::new(
                Phase::Services,
                "services.stop",
                format!("Turn off {}: {names}", count(self.stopped.len(), "service")),
                Action::DisableServices {
                    services: self.stopped,
                },
            ));
        }
        for (manager, packages) in self.removed_first {
            let id = match manager {
                Manager::Flatpak => "packages.remove.flatpak",
                _ => "packages.remove",
            };
            steps.push(removal(Phase::Packages, id, manager, packages));
        }
        let boot = self.steps.iter().find(|step| step.id == "boot.install");
        // A menu entry may still start what's removed last.
        let refresh = boot.filter(|_| !self.removed_last.is_empty()).cloned();
        steps.extend(self.steps);
        if !self.removed_last.is_empty() {
            let (phase, packages) = (Phase::Packages, self.removed_last);
            steps.push(removal(phase, "system.remove", Manager::Native, packages));
        }
        steps.extend(refresh.map(|step| Step {
            id: "boot.refresh".to_owned(),
            description: "Write the boot menu again".to_owned(),
            ..step
        }));
        steps.push(Step::new(
            Phase::State,
            "settings.remove",
            "Remove settings that nothing uses anymore".to_owned(),
            Action::RemoveOldSettings,
        ));
        steps.push(record_step());
        steps
    }
}

/// Returns whether 2 names are the same package. apt's names can end in the release it comes from.
fn same_package(distro: DistroName, one: &str, other: &str) -> bool {
    // Gentoo's names start with a category, and may end with the version to use.
    let end = if distro == DistroName::Gentoo {
        ':'
    } else {
        '/'
    };
    one.split(end).next() == other.split(end).next()
}

/// Returns whether a package is the one that most distros call `name`. Gentoo's has a category
/// before it, and maybe a version after it.
pub(crate) fn is_named(package: &str, name: &str) -> bool {
    let without_category = package.split_once('/').map(|(_, rest)| rest);
    package == name || without_category.and_then(|rest| rest.split(':').next()) == Some(name)
}

fn compiles_kernel(steps: &[Step]) -> bool {
    let mut actions = steps.iter().map(|step| &step.action);
    actions.any(|action| matches!(action, Action::BuildKernel { .. }))
}

/// Returns the settings of a compiled kernel that decide what it is. The others are about how it's
/// compiled, and what's next to it.
fn kernel_itself(settings: &Value) -> Value {
    let mut settings = settings.clone();
    if let Some(settings) = settings.as_object_mut() {
        settings.remove("jobs");
        settings.remove("fallback_kernel");
    }
    settings
}

fn check_step() -> Step {
    Step::new(
        Phase::Preflight,
        "preflight.check",
        "Check the computer".to_owned(),
        Action::Check,
    )
}

/// Returns the steps that make going back quick. Without a snapshot, the packages keep their newer
/// versions, so an older copy of what starts the system wouldn't fit them.
fn snapshot_steps() -> [Step; 2] {
    [
        Step::new(
            Phase::BackUp,
            "change.snapshot",
            "Take a snapshot".to_owned(),
            Action::TakeSnapshot,
        ),
        Step::new(
            Phase::BackUp,
            "change.back_up",
            "Copy the files that start the system".to_owned(),
            Action::BackUpBoot,
        ),
    ]
}

fn record_step() -> Step {
    Step::new(
        Phase::State,
        "state.write",
        "Record what was changed".to_owned(),
        Action::WriteState,
    )
}

fn removal(phase: Phase, id: &str, manager: Manager, packages: Vec<String>) -> Step {
    let description = format!("Remove {}", count(packages.len(), "package"));
    let action = Action::RemovePackages { manager, packages };
    Step::new(phase, id, description, action)
}

/// Returns the part of an install's step that the change still has to do.
fn needed(
    from: &Applied,
    resolved: &Resolved,
    changed: &BTreeSet<String>,
    step: &Step,
) -> Option<Step> {
    let is_new = |action: &Action| !from.steps.iter().any(|old| old.action == *action);
    match &step.action {
        Action::Check
        | Action::CreateImage { .. }
        | Action::FinishImage { .. }
        | Action::Shrink { .. }
        | Action::Partition { .. }
        | Action::Raid { .. }
        | Action::Encrypt { .. }
        | Action::CreateVolumes { .. }
        | Action::Format { .. }
        | Action::Mount
        | Action::Bootstrap { .. }
        | Action::WriteState
        | Action::Unmount => None,
        Action::InstallPackages { manager, packages } => {
            let had = from.packages(&[*manager]);
            let new = without(packages, |name| had.contains(name));
            let action = |packages| Action::InstallPackages {
                manager: *manager,
                packages,
            };
            part_of(step, "package", packages, new, action)
        }
        Action::EnableServices { services } => {
            let had = from.services();
            let new = without(services, |name| had.contains(&name));
            let action = |services| Action::EnableServices { services };
            part_of(step, "service", services, new, action)
        }
        Action::DisableServices { services: names } => {
            let had = services(&from.steps, false);
            let new = without(names, |name| had.contains(&name));
            let action = |services| Action::DisableServices { services };
            part_of(step, "service", names, new, action)
        }
        Action::CreateUser { name, .. } => user_step(from, resolved, changed, step, name),
        Action::CloneRepository { users, .. }
        | Action::InstallTool { users, .. }
        | Action::InstallWithMise { users, .. }
        | Action::RunInstaller { users, .. } => for_new_users(from, step, users),
        Action::Configure { .. } | Action::InstallBootloader { .. } => {
            let reads = READS.iter().find(|(id, _)| step.id.starts_with(id));
            let reads = reads.map_or(&[][..], |(_, reads)| *reads);
            let is_affected = changed.iter().any(|path| is_below(path, reads));
            (is_new(&step.action) || is_affected).then(|| step.clone())
        }
        Action::BuildKernel { settings } => {
            let wanted = kernel_itself(settings);
            let had = from.steps.iter().any(|old| {
                matches!(&old.action, Action::BuildKernel { settings } if kernel_itself(settings) == wanted)
            });
            (!had).then(|| step.clone())
        }
        _ => is_new(&step.action).then(|| step.clone()),
    }
}

fn without(names: &[String], is_old: impl Fn(&str) -> bool) -> Vec<String> {
    let new = names.iter().filter(|name| !is_old(name));
    new.cloned().collect()
}

/// Returns the step for only the `new` ones of the names it's for.
fn part_of(
    step: &Step,
    noun: &str,
    all: &[String],
    new: Vec<String>,
    action: impl FnOnce(Vec<String>) -> Action,
) -> Option<Step> {
    if new.is_empty() {
        return None;
    }
    let description = step
        .description
        .replacen(&count(all.len(), noun), &count(new.len(), noun), 1)
        .replacen(&all.join(", "), &new.join(", "), 1);
    Some(Step {
        description,
        action: action(new),
        ..step.clone()
    })
}

/// Returns the step that does something for each user, only for the ones who don't have it yet.
fn for_new_users(from: &Applied, step: &Step, users: &[String]) -> Option<Step> {
    let everyone = for_users(&step.action, Vec::new());
    let is_same = |old: &Step| for_users(&old.action, Vec::new()) == everyone;
    if !from.steps.iter().any(is_same) {
        return Some(step.clone());
    }
    let had = |name: &str| accounts(&from.config).any(|old| old.name.as_str() == name);
    let users = without(users, had);
    if users.is_empty() {
        return None;
    }
    Some(Step {
        description: format!("{} for {}", step.description, users.join(", ")),
        action: for_users(&step.action, users)?,
        ..step.clone()
    })
}

/// Returns an action that does something for each user, for `users` instead. `None` for others.
fn for_users(action: &Action, users: Vec<String>) -> Option<Action> {
    let mut action = action.clone();
    match &mut action {
        Action::CloneRepository { users: old, .. }
        | Action::InstallTool { users: old, .. }
        | Action::InstallWithMise { users: old, .. }
        | Action::RunInstaller { users: old, .. } => *old = users,
        _ => return None,
    }
    Some(action)
}

/// Returns the step for a user who's new or whose settings changed. It only sets the password when
/// that's new too.
fn user_step(
    from: &Applied,
    resolved: &Resolved,
    changed: &BTreeSet<String>,
    step: &Step,
    name: &str,
) -> Option<Step> {
    let account = accounts(&resolved.config).find(|account| account.name.as_str() == name)?;
    let Some(old) = accounts(&from.config).find(|old| old.name == account.name) else {
        return Some(step.clone());
    };
    let digest = account
        .password_hash
        .as_ref()
        .map(|hash| hex(&Sha256::digest(hash.as_str())));
    // Without one in the new config, the user keeps the password.
    let has_new_hash = digest.is_some() && digest.as_ref() != from.password_digests.get(name);
    let has_new_secret = account.password.is_some() && account.password != old.password;
    // Another step adds users to their groups.
    let settings = |account: &Account| Account {
        groups: None,
        password: None,
        password_hash: None,
        ..account.clone()
    };
    let has_new_tool = changed.contains("users.privilege_tool");
    if settings(account) == settings(old) && !has_new_hash && !has_new_secret && !has_new_tool {
        return None;
    }
    let mut step = step.clone();
    step.description = format!("Change the user {name}");
    if let Action::CreateUser { password, .. } = &mut step.action
        && !has_new_hash
        && !has_new_secret
    {
        *password = PasswordSource::Unchanged;
    }
    Some(step)
}

fn accounts(config: &Config) -> impl Iterator<Item = &Account> {
    let users = config.users.as_ref();
    let accounts = users.and_then(|users| users.accounts.as_ref());
    accounts.into_iter().flatten()
}

/// Returns the names of the packages that `managers` install in the phases that `is_in` accepts.
fn packages<'a>(
    steps: &'a [Step],
    managers: &[Manager],
    is_in: impl Fn(Phase) -> bool,
) -> BTreeSet<&'a str> {
    let found = steps.iter().filter_map(|step| match &step.action {
        Action::InstallPackages { manager, packages }
            if managers.contains(manager) && is_in(step.phase) =>
        {
            Some(packages)
        }
        _ => None,
    });
    found.flatten().map(String::as_str).collect()
}

/// Returns the services that the steps turn on, or off.
fn services(steps: &[Step], on: bool) -> Vec<&str> {
    let found = steps.iter().filter_map(|step| match &step.action {
        Action::EnableServices { services } if on => Some(services),
        Action::DisableServices { services } if !on => Some(services),
        _ => None,
    });
    found.flatten().map(String::as_str).collect()
}

/// Returns whether changes to a system with this config start with a snapshot.
pub(crate) fn takes_snapshots(config: &Config) -> bool {
    let snapshots = config.snapshots.as_ref();
    snapshots.is_some_and(|snapshots| snapshots.tool == Some(SnapshotTool::Snapper))
}

/// Returns whether Timeshift takes the snapshots. Its settings name the disk.
pub(crate) fn uses_timeshift(config: &Config) -> bool {
    let snapshots = config.snapshots.as_ref();
    snapshots.is_some_and(|snapshots| snapshots.tool == Some(SnapshotTool::Timeshift))
}

/// Returns the options that differ between 2 configs, each with its old and its new value.
pub(crate) fn changed_options(
    from: &Config,
    to: &Config,
) -> Vec<(String, Option<Value>, Option<Value>)> {
    let (old, new) = (leaves(from), leaves(to));
    let changed = differences(&old, &new).into_iter();
    let changed = changed.filter(|path| !is_reference_only(path));
    changed
        .map(|path| {
            let values = (old.get(&path).cloned(), new.get(&path).cloned());
            (path, values.0, values.1)
        })
        .collect()
}

/// Returns whether an option can't change after the install.
pub(crate) fn is_fixed(path: &str) -> bool {
    is_below(path, &FIXED_AFTER_INSTALL) || is_below(path, &ALSO_FIXED)
}

/// Editors and presets use these. They change nothing on the system.
fn is_reference_only(path: &str) -> bool {
    matches!(path, "$schema" | "extends")
}

/// Returns `config` with what can't change filled in from the installed one.
fn with_fixed(installed: &Config, config: &Config) -> Config {
    let old = to_json(installed);
    let mut merged = Value::Object(Map::new());
    for path in FIXED_AFTER_INSTALL.into_iter().chain(ALSO_FIXED) {
        let names: Vec<_> = path.split('.').collect();
        let value = old.pointer(&format!("/{}", names.join("/")));
        let Some(value) = value.filter(|value| !value.is_null()) else {
            continue;
        };
        let patch = names.iter().rev().fold(value.clone(), |inner, name| {
            Value::Object(Map::from_iter([((*name).to_owned(), inner)]))
        });
        json_patch::merge(&mut merged, &patch);
    }
    json_patch::merge(&mut merged, &to_json(config));
    // Both were valid, and merging only fills in fields that one of them left out.
    serde_json::from_value(merged).unwrap_or_else(|_| config.clone())
}

fn to_json(config: &Config) -> Value {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    serde_json::to_value(config).expect("a config converts to JSON")
}

/// Returns every option that a config sets, with its value. Lists count as 1 value.
pub(crate) fn options(config: &Config) -> BTreeMap<String, Value> {
    leaves(config)
}

/// Returns every value in a config by its path. Lists count as 1 value, and password hashes are left
/// out.
fn leaves(config: &Config) -> BTreeMap<String, Value> {
    fn collect(value: &Value, path: &str, found: &mut BTreeMap<String, Value>) {
        let Value::Object(fields) = value else {
            found.insert(path.to_owned(), value.clone());
            return;
        };
        for (name, value) in fields {
            let path = format!("{path}.{name}");
            collect(value, path.trim_start_matches('.'), found);
        }
    }
    let mut found = BTreeMap::new();
    collect(&to_json(&config.without_password_hashes()), "", &mut found);
    found
}

fn differences(old: &BTreeMap<String, Value>, new: &BTreeMap<String, Value>) -> BTreeSet<String> {
    let paths = old.keys().chain(new.keys());
    let changed = paths.filter(|path| old.get(*path) != new.get(*path));
    changed.cloned().collect()
}

/// Finds what changed and isn't an option by itself.
fn derived_differences(
    from: &Applied,
    config: &Config,
    all: &[Step],
) -> impl Iterator<Item = String> {
    let native = &[Manager::Native, Manager::Aur];
    let (old, new) = (from.packages(native), packages(all, native, |_| true));
    let is_known = |account: &Account| accounts(&from.config).any(|old| old.name == account.name);
    let found = [
        (NEW_USERS, !accounts(config).all(is_known)),
        (
            THEMED_APP,
            new.difference(&old)
                .any(|package| THEMED_APPS.iter().any(|name| is_named(package, name))),
        ),
        (
            NVIDIA,
            new.symmetric_difference(&old)
                .any(|name| name.contains("nvidia")),
        ),
    ];
    let found = found.into_iter().filter(|(_, is_changed)| *is_changed);
    found.map(|(name, _)| name.to_owned())
}

fn fixed_problems(changed: &BTreeSet<String>, old: &BTreeMap<String, Value>) -> Vec<Diagnostic> {
    let paths = changed.iter().filter(|path| is_fixed(path));
    let problems = paths.map(|path| {
        let message = format!("\"{path}\" can't be changed after install.");
        let keep = old.get(path).map_or_else(
            || "Remove it from the config".to_owned(),
            |value| format!("Set it back to {value}"),
        );
        Diagnostic::error("fixed_after_install", path, message)
            .fix(format!("{keep}, or reinstall the system."))
    });
    problems.collect()
}

/// Checks that another bootloader can use the partitions that are there.
fn loader_problem(resolved: &Resolved, old: &[Step], new: &[Step]) -> Option<Diagnostic> {
    let places = |steps: &[Step]| -> Vec<(String, Option<String>)> {
        let partitions = steps.iter().find_map(|step| match &step.action {
            Action::Partition { partitions, .. } => Some(partitions.iter()),
            _ => None,
        });
        let places = partitions.into_iter().flatten();
        places
            .map(|partition| (partition.name.clone(), partition.mount.clone()))
            .collect()
    };
    if places(old) == places(new) {
        return None;
    }
    let loader = to_json(&resolved.config)["boot"]["loader"].clone();
    let message = format!("{loader} needs other partitions than the installed system has.");
    let problem = Diagnostic::error("fixed_after_install", "boot.loader", message);
    Some(problem.fix("Keep the bootloader you have, or reinstall the system."))
}

/// Refuses what would run on a guess: which disk a system starts from decides its bootloader and its
/// drivers.
fn disk_problem(
    resolved: &Resolved,
    hardware: Option<&Hardware>,
    work: &Work,
) -> Option<Diagnostic> {
    if resolved.is_image() {
        // Its settings name the disk, like the bootloader's.
        if work.has_step(|step| step.id == "configure.snapshots")
            && uses_timeshift(&resolved.config)
        {
            let message = "A system from a disk image can't change to Timeshift yet.";
            let problem =
                Diagnostic::error("not_supported_yet", "snapshots.tool", message.to_owned());
            return Some(problem.fix("Keep the settings under \"snapshots\" as they are."));
        }
        let message = "A system from a disk image can't change its kernel or bootloader yet.";
        let problem = Diagnostic::error("not_supported_yet", "boot", message.to_owned());
        return work
            .touches_boot()
            .then(|| problem.fix("Keep the settings under \"kernel\" and \"boot\" as they are."));
    }
    let disk = resolved.config.disk.as_ref()?.target.as_ref()?;
    if hardware.is_none() || resolved.hardware.is_some() {
        return None;
    }
    let message = format!(
        "The system was installed on {}, which isn't in this computer now.",
        disk.as_str()
    );
    let problem = Diagnostic::error("disk_not_found", "disk.target", message);
    Some(problem.fix("Names like /dev/sda depend on which disks are connected. Connect the same disks as before, and restart."))
}

/// Warns when Ansible or Nix, which got a copy of what to manage, would undo a part of the change.
fn handed_over(from: &Applied, config: &Config, work: &Work) -> Vec<Diagnostic> {
    let has_playbook = |config: &Config| {
        let tools = config.config_management.as_ref();
        let ansible = tools.and_then(|tools| tools.ansible.as_ref());
        ansible.is_some_and(|ansible| ansible.scaffold == Some(true))
    };
    let has_home_manager = |config: &Config| {
        let tools = config.config_management.as_ref();
        let nix = tools.and_then(|tools| tools.nix.as_ref());
        nix.is_some_and(|nix| nix.home_manager == Some(true))
    };
    let mut found = Vec::new();
    if work.removes_early() && has_playbook(&from.config) && has_playbook(config) {
        let message =
            "Ansible brings back what this change removes, because its playbook still has it.";
        let path = "config_management.ansible.scaffold";
        let problem = Diagnostic::warning("managed_by_ansible", path, message.to_owned());
        found.push(problem.fix("Change ~/ansible/playbook.yml too before you run it again."));
    }
    let writes_home = work.has_step(|step| {
        matches!(step.action, Action::ApplyDotfiles { .. })
            || [
                GIT_STEP,
                "configure.desktop",
                "configure.shell",
                "configure.themes",
            ]
            .contains(&step.id.as_str())
    });
    if writes_home && has_home_manager(&from.config) && has_home_manager(config) {
        let message = "This change writes settings in home folders, where Home Manager may manage the same files.";
        let path = "config_management.nix.home_manager";
        let problem = Diagnostic::warning("managed_by_nix", path, message.to_owned());
        found.push(problem.fix("Check ~/.config/home-manager/home.nix. Settings that are there replace these the next time you run \"home-manager switch\"."));
    }
    found
}

fn amnesic_home(config: &Config) -> Option<AmnesicHome> {
    config.privacy.as_ref()?.amnesic.as_ref()?.home
}

fn has_session_user(config: &Config) -> bool {
    amnesic_home(config) == Some(AmnesicHome::SessionUser)
}

/// Warns when the change writes or removes files in home folders whose changes are only in memory.
fn forgotten(from: &Applied, config: &Config, work: &Work, all: &[Step]) -> Option<Diagnostic> {
    const SECTIONS: [&str; 5] = [
        GIT_STEP,
        "configure.config_management",
        "configure.desktop",
        "configure.shell",
        "configure.themes",
    ];
    if amnesic_home(&from.config) != Some(AmnesicHome::Tmpfs) {
        return None;
    }
    let has_tor_apps = [&from.config, config].into_iter().any(|config| {
        let privacy = config.privacy.as_ref();
        privacy.is_some_and(|privacy| privacy.tor_apps.is_some())
    });
    let writes_settings = |step: &Step| match &step.action {
        Action::CopyFile { destination, .. } => destination.starts_with("/home/"),
        _ => {
            SECTIONS.contains(&step.id.as_str()) || (step.id == "configure.privacy" && has_tor_apps)
        }
    };
    let writes_home = work.has_step(|step| {
        matches!(
            step.action,
            Action::ApplyDotfiles { .. }
                | Action::CloneRepository { .. }
                | Action::CreateUser { .. }
                | Action::InstallTool { .. }
                | Action::InstallWithMise { .. }
                | Action::RunInstaller { .. }
        ) || writes_settings(step)
    });
    // What these wrote is removed, and the next restart brings it back.
    let is_gone = |old: &Step| !all.iter().any(|step| step.id == old.id);
    let removes_from_home = from
        .steps
        .iter()
        .any(|old| writes_settings(old) && is_gone(old));
    let message =
        "This change writes or removes files in home folders, and the next restart undoes that.";
    let problem = Diagnostic::warning("home_forgets", "privacy.amnesic.home", message.to_owned());
    (writes_home || removes_from_home).then(|| {
        problem.fix("Remove \"privacy.amnesic.home\", apply that, and restart. Then make this change, and add it again.")
    })
}

/// Finds what the new config doesn't have anymore, and stays on the system anyway.
fn kept(from: &Applied, config: &Config, all: &[Step]) -> Vec<Diagnostic> {
    let find = |name: &str| accounts(config).find(|account| account.name.as_str() == name);
    let mut found = Vec::new();
    for old in accounts(&from.config) {
        let name = old.name.as_str();
        let Some(account) = find(name) else {
            let message = format!("The user {name} stays, with their files.");
            let problem = Diagnostic::warning("user_kept", "users.accounts", message);
            found.push(problem.fix(format!(
                "To remove the user, run \"userdel --remove {name}\"."
            )));
            continue;
        };
        let has = |group| account.groups.iter().flatten().any(|other| other == group);
        for group in old.groups.iter().flatten().filter(|group| !has(*group)) {
            let group = group.as_str();
            let message = format!("The user {name} stays in the group {group}.");
            let problem = Diagnostic::warning("group_kept", "users.accounts", message);
            found.push(problem.fix(format!(
                "To remove them from it, run \"gpasswd --delete {name} {group}\"."
            )));
        }
    }
    let has_password = find(SESSION_USER)
        .is_some_and(|account| account.password.is_some() || account.password_hash.is_some());
    if has_session_user(&from.config) && !has_session_user(config) && !has_password {
        let message = format!(
            "The user {SESSION_USER} stays, and anyone can sign in as them without a password."
        );
        let problem = Diagnostic::warning("user_kept", "privacy.amnesic.home", message);
        found.push(problem.fix(format!(
            "To remove the user, run \"userdel --remove {SESSION_USER}\"."
        )));
    }
    let repos = |steps: &[Step]| -> BTreeSet<String> {
        let repos = steps.iter().filter_map(|step| match &step.action {
            Action::AddRepo { repo, .. } => Some(repo.clone()),
            _ => None,
        });
        repos.collect()
    };
    for repo in repos(&from.steps).difference(&repos(all)) {
        let message =
            format!("The package repo {repo} stays, because other packages may come from it.");
        let path = "package_management.third_party_repos";
        found.push(Diagnostic::warning("repo_kept", path, message));
    }
    let has_nix = |config: &Config| {
        let tools = config.config_management.as_ref();
        let nix = tools.and_then(|tools| tools.nix.as_ref());
        nix.is_some_and(|nix| nix.install == Some(true))
    };
    if has_nix(&from.config) && !has_nix(config) {
        let message = "The folder /nix stays, with what was installed with Nix.";
        let path = "config_management.nix.install";
        let problem = Diagnostic::warning("nix_kept", path, message.to_owned());
        found.push(problem.fix("To free the space, delete the folder."));
    }
    found.extend(tools_kept(&from.steps, all));
    if let Some(user) = new_key_user(&from.config)
        .filter(|user| new_key_user(config) != Some(user) && find(user).is_some())
    {
        let message = format!("The SSH key of {user} stays.");
        let problem = Diagnostic::warning("ssh_key_kept", "apps.git.ssh_key", message);
        found.push(problem.fix(format!(
            "If nothing uses it anymore, delete /home/{user}/.ssh/id_ed25519 and its .pub file."
        )));
    }
    let (on, off) = (services(all, true), services(all, false));
    for service in services(&from.steps, false) {
        if on.contains(&service) || off.contains(&service) {
            continue;
        }
        let message = format!("The service {service} stays off.");
        let problem = Diagnostic::warning("service_kept", "services.disable", message);
        found.push(problem.fix("To turn it on, add it to \"services.enable\"."));
    }
    found
}

/// Points out the tools in home folders that nothing asks for anymore. Only their own programs can
/// remove them. mise removes its own, unless it's removed too.
fn tools_kept(from: &[Step], all: &[Step]) -> Option<Diagnostic> {
    let uses_mise = |step: &Step| matches!(step.action, Action::InstallWithMise { .. });
    let tools = |steps: &[Step]| -> BTreeSet<String> {
        let tools = steps.iter().filter_map(|step| match &step.action {
            Action::InstallTool { recipe, .. } => Some(recipe.clone()),
            Action::RunInstaller { url, .. } => Some(url.clone()),
            _ => None,
        });
        tools.collect()
    };
    let wanted = tools(all);
    let kind = |recipe: &str| recipe.split(' ').next().unwrap_or_default().to_owned();
    let is_replaced = |recipe: &str| {
        let own = kind(recipe);
        REPLACED.contains(&own.as_str()) && wanted.iter().any(|other| kind(other) == own)
    };
    let had = tools(from);
    let kept = had.difference(&wanted);
    let mut kept: Vec<_> = kept.filter(|tool| !is_replaced(tool)).cloned().collect();
    if from.iter().any(uses_mise) && !all.iter().any(uses_mise) {
        kept.push("~/.local/share/mise".to_owned());
    }
    if kept.is_empty() {
        return None;
    }
    let message = format!(
        "These tools stay in the users' home folders: {}.",
        kept.join(", ")
    );
    let problem = Diagnostic::warning("tools_kept", "dev_envs.envs", message);
    Some(problem.fix("Nothing to change if they aren't in the way. Each user can remove them."))
}

/// Returns the user that a config creates an SSH key for.
fn new_key_user(config: &Config) -> Option<&str> {
    let git = config.apps.as_ref()?.git.as_ref()?;
    let user = git.user.as_ref()?;
    (git.ssh_key == Some(GitSshKey::Generate)).then_some(user.as_str())
}

/// Returns the code that this change runs, without what already ran.
fn new_code(
    from: &Applied,
    resolved: &Resolved,
    hardware: Option<&Hardware>,
    steps: &[Step],
) -> Vec<RunsCode> {
    let old = resolve(&from.config, hardware).map_or_default(|old| review::runs_code(&old));
    let has_dotfiles = steps
        .iter()
        .any(|step| matches!(step.action, Action::ApplyDotfiles { .. }));
    let mut code = review::runs_code(resolved);
    code.retain(|code| {
        !old.contains(code) || (code.kind == CodeKind::DotfilesScript && has_dotfiles)
    });
    code
}

fn needs(
    resolved: &Resolved,
    steps: &[Step],
    code: &[RunsCode],
    changed: &BTreeSet<String>,
    edited: &BTreeMap<String, Vec<String>>,
) -> Vec<Need> {
    let mut needs = review::needs(resolved, false, code);
    needs.retain(|need| {
        let path = need.path.as_deref().unwrap_or_default();
        need.kind != NeedKind::Secret || uses_secret(resolved, steps, changed, path)
    });
    if let Some(path) = changed.iter().find(|path| is_below(path, &RISKY_TO_CHANGE)) {
        let reason = format!("It changes \"{path}\". The system may not start if that goes wrong.");
        needs.push(review::confirmation(path, &reason, "--allow-risky-changes"));
    }
    needs.extend(replaces_edited(steps, edited));
    needs
}

/// Returns whether a change from one config to the other may create an SSH key. Otherwise, the key was
/// made earlier, and the plan didn't ask for a passphrase.
#[cfg(target_os = "linux")]
pub(crate) fn may_create_ssh_key(from: &Config, to: &Config) -> bool {
    asks_for_ssh_key(&differences(&leaves(from), &leaves(to)))
}

fn asks_for_ssh_key(changed: &BTreeSet<String>) -> bool {
    changed.iter().any(|path| is_below(path, &NEW_SSH_KEY))
}

/// Returns whether one of the steps reads the secret that the config names at `path`.
fn uses_secret(
    resolved: &Resolved,
    steps: &[Step],
    changed: &BTreeSet<String>,
    path: &str,
) -> bool {
    if is_below(path, &["apps.git"]) {
        return asks_for_ssh_key(changed);
    }
    steps.iter().any(|step| match &step.action {
        Action::CreateUser { name, password, .. } => {
            let position = accounts(&resolved.config).position(|user| user.name.as_str() == name);
            *password == PasswordSource::Secret
                && position.is_some_and(|index| path == format!("users.accounts[{index}].password"))
        }
        Action::Configure { section, .. } => is_below(path, &[section.as_str()]),
        _ => false,
    })
}

/// Asks before files are replaced that someone edited.
fn replaces_edited(steps: &[Step], edited: &BTreeMap<String, Vec<String>>) -> Option<Need> {
    let is_replaced = |path: &String, writers: &[String]| {
        steps.iter().any(|step| match &step.action {
            Action::RestoreFiles { paths } => paths.contains(path),
            Action::PrepareUpgrade { .. } => REPO_FILES.iter().any(|start| path.starts_with(start)),
            _ => writers.contains(&step.id),
        })
    };
    let replaced: Vec<_> = edited
        .iter()
        .filter(|(path, writers)| is_replaced(path, writers))
        .map(|(path, _)| path.as_str())
        .collect();
    if replaced.is_empty() {
        return None;
    }
    let reason = format!(
        "It may replace files that were edited outside tuxsculpt: {}. The edited files are kept for \"tuxsculpt undo\".",
        replaced.join(", ")
    );
    Some(Need {
        path: None,
        ..review::confirmation("", &reason, "--overwrite-edited-files")
    })
}
