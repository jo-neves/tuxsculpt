//! Groups what to install by phase and by where it comes from.

use std::collections::BTreeMap;

use super::action::{Manager, Phase};
use crate::{
    catalog::{Availability, Catalog, Entry, Extra, Source},
    config::{
        Config,
        hardware::{ComputePlatform, HybridGraphics},
        software::{AurHelper, PackageManager},
        system::{DistroName, KernelBuild},
    },
    resolve::{Resolved, Selection},
};

const HOMEBREW_INSTALLER: &str =
    "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
const NIX: &str = "config_management.nix.install";
/// `makepkg` expects these to be installed.
const AUR_BUILD_TOOLS: [&str; 2] = ["base-devel", "git"];
/// Brings a kernel of its own.
const SURFACE_KERNEL: &str = "hardware.surface";
/// What each phase installs, by the start of the entry's path. Anything else is an app.
const PHASES: [(&str, Phase); 18] = [
    ("boot.", Phase::Bootloader),
    ("config_management.", Phase::ConfigManagement),
    ("desktop.", Phase::Desktop),
    ("disk.", Phase::Configure),
    ("dotfiles.", Phase::Desktop),
    ("encryption.", Phase::Configure),
    ("fonts.", Phase::Desktop),
    ("hardware.firmware", Phase::Configure),
    ("hardware.microcode", Phase::Configure),
    // Its kernel has to be there when the bootloader is set up.
    (SURFACE_KERNEL, Phase::Configure),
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
    /// Releases to download.
    pub(super) releases: Vec<Release>,
    /// Git repositories to clone.
    pub(super) repositories: Vec<String>,
}

/// A release to download from a project's site.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Release {
    /// Address.
    pub(super) url: String,
    /// The version to install, instead of the latest one.
    pub(super) version: Option<String>,
}

impl Group {
    /// Adds a source to its list, unless it's there already.
    fn add(&mut self, source: Source) {
        let (list, item) = match source {
            Source::Package(name) => (self.manager(Manager::Native), name),
            Source::Aur(name) => (self.manager(Manager::Aur), name),
            Source::Flatpak(name) => (self.manager(Manager::Flatpak), name),
            Source::Snap(name) => (self.manager(Manager::Snap), name),
            Source::Npm(name) => (self.manager(Manager::Npm), name),
            Source::Repo { repo, package } => (self.repos.entry(repo).or_default(), package),
            Source::Script(url) => (&mut self.installers, url),
            Source::Release(url) => return self.add_release(url, None),
            Source::Git(url) => (&mut self.repositories, url),
        };
        if !list.contains(&item) {
            list.push(item);
        }
    }

    /// Adds a release to download, unless it's there already.
    fn add_release(&mut self, url: String, version: Option<String>) {
        let release = Release { url, version };
        if !self.releases.contains(&release) {
            self.releases.push(release);
        }
    }

    /// Returns the packages of one manager.
    fn manager(&mut self, manager: Manager) -> &mut Vec<String> {
        self.packages.entry(manager).or_default()
    }
}

/// Returns what to install, by phase.
pub(super) fn groups(resolved: &Resolved) -> BTreeMap<Phase, Group> {
    let mut groups: BTreeMap<Phase, Group> = BTreeMap::new();
    for selection in &resolved.selections {
        if resolved.uses_version_manager(selection) {
            continue;
        }
        let phase = if selection.key == NIX && uses_custom(&resolved.config, PackageManager::Nix) {
            // Before the packages it installs.
            Phase::Packages
        } else {
            phase_of(&selection.key)
        };
        let group = groups.entry(phase).or_default();
        for source in sources(resolved, selection) {
            match source {
                Source::Release(url) => {
                    let version = pinned_version(&resolved.config, &selection.key);
                    group.add_release(url, version.or_else(|| catalog_version(&selection.key)));
                }
                source => group.add(source),
            }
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

/// Returns where a selection is installed from, with the extras that other options ask for.
fn sources(resolved: &Resolved, selection: &Selection) -> Vec<Source> {
    let Some(entry) = Catalog::get().entry(&selection.key) else {
        return Vec::new();
    };
    let mut sources = match (
        prebuilt(resolved, entry),
        entry.availability(&resolved.target),
    ) {
        (Some(sources), _) | (None, Availability::Available(sources)) => sources,
        // Validation rejects these before planning.
        (None, Availability::Unavailable(_)) => Vec::new(),
    };
    for extra in extras(resolved) {
        sources.extend(entry.extra(extra, &resolved.target));
    }
    sources
}

/// Returns the extras that the config asks for.
fn extras(resolved: &Resolved) -> Vec<Extra> {
    let graphics = resolved.config.graphics.as_ref();
    let is_on = |option: Option<bool>| option == Some(true);
    [
        (Extra::Headers, builds_modules(resolved)),
        (
            Extra::VideoAcceleration,
            graphics.is_some_and(|graphics| is_on(graphics.video_acceleration)),
        ),
        (
            Extra::Lib32,
            graphics.is_some_and(|graphics| is_on(graphics.lib32)),
        ),
        (
            Extra::Offload,
            graphics.is_some_and(|graphics| graphics.hybrid == Some(HybridGraphics::Offload)),
        ),
        (
            Extra::Cuda,
            graphics
                .and_then(|graphics| graphics.compute.as_ref())
                .is_some_and(|compute| compute.contains(&ComputePlatform::Cuda)),
        ),
    ]
    .into_iter()
    .filter_map(|(extra, is_wanted)| is_wanted.then_some(extra))
    .collect()
}

/// Returns the version the config wants, for a kernel package that keeps old ones.
fn pinned_version(config: &Config, key: &str) -> Option<String> {
    let kernel = config.kernel.as_ref()?;
    let is_chosen_kernel = key.starts_with("kernel.") && kernel.build != Some(KernelBuild::Source);
    kernel.version.clone().filter(|_| is_chosen_kernel)
}

/// Returns the version of a download that the catalog pins.
fn catalog_version(key: &str) -> Option<String> {
    let pinned = Catalog::get().pinned(key)?;
    Some(pinned.version.clone())
}

/// Returns whether the config lists its own packages for a manager.
fn uses_custom(config: &Config, manager: PackageManager) -> bool {
    config
        .apps
        .as_ref()
        .and_then(|apps| apps.custom.as_ref())
        .is_some_and(|custom| custom.contains_key(&manager))
}

/// Returns the packages of a driver that's already compiled for every kernel in the plan. Compiling
/// it takes longer, also after each update, and can fail.
fn prebuilt(resolved: &Resolved, entry: &Entry) -> Option<Vec<Source>> {
    let kernel = resolved.config.kernel.as_ref();
    let is_from_source = kernel.is_some_and(|kernel| kernel.build == Some(KernelBuild::Source));
    let keys = || resolved.selections.iter().map(|selection| &selection.key);
    if is_from_source || keys().any(|key| key.starts_with(SURFACE_KERNEL)) {
        return None;
    }
    let kernels: Vec<_> = keys()
        .filter(|key| key.starts_with("kernel."))
        .map(String::as_str)
        .collect();
    entry.prebuilt(&resolved.target, &kernels)
}

/// Returns whether a driver in the plan compiles a kernel module, so the kernels need headers.
fn builds_modules(resolved: &Resolved) -> bool {
    resolved
        .selections
        .iter()
        .filter_map(|selection| Catalog::get().entry(&selection.key))
        .any(|entry| {
            entry.builds_modules.contains(&resolved.target.distro)
                && prebuilt(resolved, entry).is_none()
        })
}

/// Returns the phase that installs a catalog entry.
fn phase_of(key: &str) -> Phase {
    PHASES
        .iter()
        .find(|(start, _)| key.starts_with(start))
        .map_or(Phase::Packages, |(_, phase)| *phase)
}

/// Adds the package managers that the config or its apps need.
fn add_managers(group: &mut Group, resolved: &Resolved) {
    let options = resolved.config.package_management.as_ref();
    let custom = |manager| uses_custom(&resolved.config, manager);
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

/// Adds the packages that the config lists itself, by manager.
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
