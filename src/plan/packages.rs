//! Groups what to install by phase and by where it comes from.

use std::collections::BTreeMap;

use super::action::{Manager, Phase};
use crate::{
    catalog::{Availability, Catalog, Source},
    config::{
        Config,
        software::{AurHelper, DevEnvManager, PackageManager, VersionManager},
        system::DistroName,
    },
    resolve::{Resolved, Selection},
};

const HOMEBREW_INSTALLER: &str =
    "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
/// `makepkg` expects these to be installed.
const AUR_BUILD_TOOLS: [&str; 2] = ["base-devel", "git"];
const DEV_ENVS: &str = "dev_envs.envs.";
/// Environments that always use the distro's packages. No version manager covers them well.
const DISTRO_ONLY_ENVS: [&str; 3] = ["cpp", "lua", "php"];
/// What each phase installs, by the start of the entry's path. Anything else is an app.
const PHASES: [(&str, Phase); 17] = [
    ("boot.", Phase::Bootloader),
    ("config_management.", Phase::ConfigManagement),
    ("desktop.", Phase::Desktop),
    ("disk.", Phase::Configure),
    ("dotfiles.", Phase::Desktop),
    ("encryption.", Phase::Configure),
    ("fonts.", Phase::Desktop),
    ("hardware.firmware", Phase::Configure),
    ("hardware.microcode", Phase::Configure),
    ("init.", Phase::Configure),
    ("kernel.", Phase::Configure),
    ("locale.", Phase::Desktop),
    ("network.", Phase::Configure),
    ("shell.", Phase::Desktop),
    ("system_libs.", Phase::Configure),
    ("users.", Phase::Configure),
    ("themes.", Phase::Desktop),
];

/// Everything to install in one phase, without duplicates and in the order it was chosen.
#[derive(Debug, Default)]
pub(super) struct Group {
    /// Packages by manager. Repo packages are in `repos`.
    pub(super) packages: BTreeMap<Manager, Vec<String>>,
    /// Packages by repo ID.
    pub(super) repos: BTreeMap<String, Vec<String>>,
    /// Addresses of install scripts.
    pub(super) installers: Vec<String>,
    /// Addresses of releases to download.
    pub(super) releases: Vec<String>,
    /// Git repositories to clone.
    pub(super) repositories: Vec<String>,
}

impl Group {
    fn add(&mut self, source: Source) {
        let (list, item) = match source {
            Source::Package(name) => (self.manager(Manager::Native), name),
            Source::Aur(name) => (self.manager(Manager::Aur), name),
            Source::Flatpak(name) => (self.manager(Manager::Flatpak), name),
            Source::Snap(name) => (self.manager(Manager::Snap), name),
            Source::Npm(name) => (self.manager(Manager::Npm), name),
            Source::Repo { repo, package } => (self.repos.entry(repo).or_default(), package),
            Source::Script(url) => (&mut self.installers, url),
            Source::Release(url) => (&mut self.releases, url),
            Source::Git(url) => (&mut self.repositories, url),
        };
        if !list.contains(&item) {
            list.push(item);
        }
    }

    fn manager(&mut self, manager: Manager) -> &mut Vec<String> {
        self.packages.entry(manager).or_default()
    }
}

/// Returns what to install, by phase.
pub(super) fn groups(resolved: &Resolved) -> BTreeMap<Phase, Group> {
    let mut groups: BTreeMap<Phase, Group> = BTreeMap::new();
    for selection in &resolved.selections {
        if uses_version_manager(&resolved.config, selection) {
            continue;
        }
        let group = groups.entry(phase_of(&selection.key)).or_default();
        for source in sources(resolved, selection) {
            group.add(source);
        }
    }
    let apps = groups.entry(Phase::Packages).or_default();
    add_managers(apps, resolved);
    add_custom(apps, &resolved.config);
    for group in groups.values_mut() {
        if group.packages.contains_key(&Manager::Aur) {
            for tool in AUR_BUILD_TOOLS {
                group.add(Source::Package(tool.to_owned()));
            }
        }
    }
    groups
}

/// Returns where a selection is installed from. Kernels bring their headers when a driver needs
/// them.
fn sources(resolved: &Resolved, selection: &Selection) -> Vec<Source> {
    let Some(entry) = Catalog::get().entry(&selection.key) else {
        return Vec::new();
    };
    let mut sources = match entry.availability(&resolved.target) {
        Availability::Available(sources) => sources,
        // Validation rejects these before planning.
        Availability::Unavailable(_) => Vec::new(),
    };
    if builds_modules(resolved) {
        sources.extend(entry.headers(resolved.target.distro));
    }
    sources
}

fn builds_modules(resolved: &Resolved) -> bool {
    resolved
        .selections
        .iter()
        .filter_map(|selection| Catalog::get().entry(&selection.key))
        .any(|entry| entry.builds_modules.contains(&resolved.target.distro))
}

fn phase_of(key: &str) -> Phase {
    PHASES
        .iter()
        .find(|(start, _)| key.starts_with(start))
        .map_or(Phase::Packages, |(_, phase)| *phase)
}

/// Returns whether a version manager installs this language, instead of the distro's packages.
fn uses_version_manager(config: &Config, selection: &Selection) -> bool {
    let Some(name) = selection.key.strip_prefix(DEV_ENVS) else {
        return false;
    };
    if selection.added_by.is_some() || DISTRO_ONLY_ENVS.contains(&name) {
        return false;
    }
    let Some(dev_envs) = &config.dev_envs else {
        return false;
    };
    let manager = dev_envs
        .envs
        .iter()
        .flatten()
        .find(|(env, _)| format!("{env:?}").eq_ignore_ascii_case(name))
        .and_then(|(_, env)| env.manager);
    match manager {
        Some(DevEnvManager::Distro) => false,
        Some(DevEnvManager::Mise | DevEnvManager::Native) => true,
        None => dev_envs.version_manager != Some(VersionManager::None),
    }
}

/// Adds the package managers that the config or its apps need.
fn add_managers(group: &mut Group, resolved: &Resolved) {
    let options = resolved.config.package_management.as_ref();
    let custom = |manager| {
        resolved
            .config
            .apps
            .as_ref()
            .and_then(|apps| apps.custom.as_ref())
            .is_some_and(|custom| custom.contains_key(&manager))
    };
    let needs_flatpak = options
        .is_some_and(|options| options.flatpak == Some(true) || options.flathub == Some(true))
        || group.packages.contains_key(&Manager::Flatpak)
        || custom(PackageManager::Flatpak);
    if needs_flatpak {
        group.add(Source::Package("flatpak".to_owned()));
    }
    let needs_snap = options.is_some_and(|options| options.snap == Some(true))
        || group.packages.contains_key(&Manager::Snap)
        || custom(PackageManager::Snap);
    if needs_snap {
        let name = "snapd".to_owned();
        group.add(if resolved.target.distro == DistroName::Arch {
            Source::Aur(name)
        } else {
            Source::Package(name)
        });
    }
    let needs_homebrew = options.is_some_and(|options| options.homebrew == Some(true))
        || custom(PackageManager::Homebrew);
    if needs_homebrew {
        group.add(Source::Script(HOMEBREW_INSTALLER.to_owned()));
    }
    match options.and_then(|options| options.aur_helper) {
        Some(AurHelper::Paru) => group.add(Source::Aur("paru".to_owned())),
        Some(AurHelper::Yay) => group.add(Source::Aur("yay".to_owned())),
        Some(AurHelper::None) | None => {}
    }
}

fn add_custom(group: &mut Group, config: &Config) {
    let custom = config.apps.as_ref().and_then(|apps| apps.custom.as_ref());
    for (manager, names) in custom.into_iter().flatten() {
        let manager = match manager {
            PackageManager::Pacman
            | PackageManager::Apt
            | PackageManager::Dnf
            | PackageManager::Apk => Manager::Native,
            PackageManager::Aur => Manager::Aur,
            PackageManager::Flatpak => Manager::Flatpak,
            PackageManager::Snap => Manager::Snap,
            PackageManager::Homebrew => Manager::Homebrew,
            PackageManager::Nix => Manager::Nix,
        };
        let list = group.manager(manager);
        for name in names {
            if !list.iter().any(|listed| listed == name.as_str()) {
                list.push(name.as_str().to_owned());
            }
        }
    }
}
