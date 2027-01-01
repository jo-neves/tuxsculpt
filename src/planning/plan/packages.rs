//! Groups what to install by phase and by where it comes from.

use std::collections::BTreeMap;

use super::action::{Manager, Phase};
use crate::{
    catalog::{Availability, Catalog, Entry, Extra, Source},
    config::{
        Config,
        hardware::{ComputePlatform, HybridGraphics},
        software::{AurHelper, PackageManager},
        system::DistroName,
    },
    resolve::{Resolved, Selection},
};

const HOMEBREW_INSTALLER: &str =
    "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
/// `makepkg` expects these to be installed.
const AUR_BUILD_TOOLS: [&str; 2] = ["base-devel", "git"];
/// What install scripts and recipes for users expect to be there, with its category on Gentoo. The
/// other distros use the same names.
const USER_TOOLS: [(&str, &str); 6] = [
    ("app-shells", "bash"),
    ("app-misc", "ca-certificates"),
    ("net-misc", "curl"),
    ("dev-vcs", "git"),
    ("app-arch", "tar"),
    ("app-arch", "unzip"),
];
const RUST: &str = "dev_envs.envs.rust";
/// Brings a kernel of its own.
const SURFACE_KERNEL: &str = "hardware.surface";
/// What each phase installs, by the start of the entry's path. Anything else is an app.
const PHASES: [(&str, Phase); 20] = [
    // Checked by the section, together with the kernels.
    ("apple.broadcom_wifi", Phase::Configure),
    ("apple.firmware", Phase::Configure),
    // The section starts it with the rest of the system.
    ("apple.wifi_firmware", Phase::Configure),
    ("boot.", Phase::Bootloader),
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
    /// Address of the installer of Homebrew, when the config needs it.
    pub(super) homebrew: Option<String>,
    /// Addresses of install scripts, for each user.
    pub(super) installers: Vec<String>,
    /// Tools that mise installs for each user, with their versions.
    pub(super) mise: Vec<String>,
    /// Recipes to run for each user, in this order.
    pub(super) recipes: Vec<String>,
    /// Packages from npm, for each user.
    pub(super) npm: Vec<String>,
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
            Source::Npm(name) => (&mut self.npm, name),
            Source::Mise(tool) => (&mut self.mise, tool),
            Source::Recipe(recipe) => (&mut self.recipes, recipe),
            Source::Repo { repo, package } => (self.repos.entry(repo).or_default(), package),
            Source::Script(url) => (&mut self.installers, url),
            Source::Release(url) => return self.add_release(url, None),
            Source::Git(url) => (&mut self.repositories, url),
            // Only a menu entry, which has a step of its own.
            Source::Web(_) => return,
        };
        if !list.contains(&item) {
            list.push(item);
        }
    }

    /// Adds what an entry of the catalog installs.
    fn add_entry(&mut self, key: &str, resolved: &Resolved) {
        let entry = Catalog::get().entry(key);
        match entry.map(|entry| entry.availability(&resolved.target)) {
            Some(Availability::Available(sources)) => {
                for source in sources {
                    self.add(source);
                }
            }
            // Validation refuses the config before.
            Some(Availability::Unavailable(_)) | None => {}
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
        let group = groups.entry(phase_of(&selection.key)).or_default();
        for source in sources(resolved, selection) {
            match source {
                Source::Release(url) => {
                    let version = pinned_version(&resolved.config, &selection.key);
                    let version = version.or_else(|| catalog_version(&url));
                    group.add_release(url, version);
                }
                source => group.add(source),
            }
        }
    }
    let apps = groups.entry(Phase::Packages).or_default();
    keep_chosen_versions(&mut apps.mise);
    let has_none = [&apps.installers, &apps.mise, &apps.recipes, &apps.npm]
        .iter()
        .all(|list| list.is_empty());
    if !has_none {
        for (category, tool) in USER_TOOLS {
            apps.add(Source::Package(named(resolved, category, tool)));
        }
    }
    if !resolved.web_apps().is_empty() {
        // Opens the browser from their menu entries.
        apps.add(Source::Package(named(resolved, "x11-misc", "xdg-utils")));
    }
    add_managers(apps, resolved);
    add_custom(apps, &resolved.config);
    if resolved.has_font_in_dconf() {
        // Compiles the settings with the font. Debian's Cinnamon doesn't bring it.
        let desktop = groups.entry(Phase::Desktop).or_default();
        desktop.add(Source::Package(if resolved.target.distro.uses_apt() {
            "dconf-cli".to_owned()
        } else {
            named(resolved, "gnome-base", "dconf")
        }));
    }
    for group in groups.values_mut() {
        if group.packages.contains_key(&Manager::Aur) {
            for tool in AUR_BUILD_TOOLS {
                group.add(Source::Package(tool.to_owned()));
            }
        }
    }
    groups
}

/// Returns the name of a package that only Gentoo puts in a category.
fn named(resolved: &Resolved, category: &str, name: &str) -> String {
    if resolved.target.distro == DistroName::Gentoo {
        return format!("{category}/{name}");
    }
    name.to_owned()
}

/// Leaves out the tools that are also in the list with a version. Several languages need any Java, but
/// the config can ask for a certain one.
fn keep_chosen_versions(tools: &mut Vec<String>) {
    let chosen: Vec<_> = tools
        .iter()
        .filter_map(|tool| tool.rsplit_once('@'))
        .map(|(name, _)| name.to_owned())
        .collect();
    tools.retain(|tool| tool.contains('@') || !chosen.contains(tool));
}

/// Fills in the version that the config asks for. Without one, a recipe installs the newest.
fn with_version(resolved: &Resolved, selection: &Selection, source: Source) -> Source {
    let env = resolved.dev_env(&selection.key);
    let version = env.and_then(|env| {
        // Only Rust has toolchains. Validation says that the others don't use it.
        let toolchain = env.toolchain.as_ref().filter(|_| selection.key == RUST);
        env.version.as_ref().or(toolchain)
    });
    match source {
        Source::Mise(tool) => {
            let version = version.map_or("latest", String::as_str);
            Source::Mise(tool.replace(Source::VERSION, version))
        }
        Source::Recipe(recipe) => {
            let recipe = recipe.replace(Source::VERSION, version.map_or("", String::as_str));
            Source::Recipe(recipe.trim_end().to_owned())
        }
        source => source,
    }
}

/// Returns where a selection is installed from, with the extras that other options ask for.
pub(super) fn sources(resolved: &Resolved, selection: &Selection) -> Vec<Source> {
    let Some(entry) = Catalog::get().entry(&selection.key) else {
        return Vec::new();
    };
    let mut sources = match (
        prebuilt(resolved, entry),
        resolved.availability(selection, entry),
    ) {
        (Some(sources), _) | (None, Availability::Available(sources)) => sources,
        // Validation rejects these before planning.
        (None, Availability::Unavailable(_)) => Vec::new(),
    };
    for extra in extras(resolved) {
        sources.extend(entry.extra(extra, &resolved.target));
    }
    let sources = sources.into_iter();
    sources
        .map(|source| with_version(resolved, selection, source))
        .collect()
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
    let is_chosen_kernel = key.starts_with("kernel.") && !kernel.is_from_source();
    kernel.version.clone().filter(|_| is_chosen_kernel)
}

/// Returns the version that the catalog pins of the project at `homepage`.
fn catalog_version(homepage: &str) -> Option<String> {
    let (_, pinned) = Catalog::get().pinned_from(homepage)?;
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
    let keys = || resolved.selections.iter().map(|selection| &selection.key);
    if resolved.compiled_kernel().is_some() || keys().any(|key| key.starts_with(SURFACE_KERNEL)) {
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
        group.add(Source::Package(named(resolved, "sys-apps", "flatpak")));
    }
    let needs_snap = options.is_some_and(|options| options.snap == Some(true))
        || group.packages.contains_key(&Manager::Snap)
        || custom(PackageManager::Snap);
    if needs_snap {
        group.add_entry("package_management.snap", resolved);
    }
    let needs_homebrew = options.is_some_and(|options| options.homebrew == Some(true))
        || custom(PackageManager::Homebrew);
    if needs_homebrew {
        group.add_entry("package_management.homebrew", resolved);
        group.homebrew = Some(HOMEBREW_INSTALLER.to_owned());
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
            | PackageManager::Apk
            | PackageManager::Portage => Manager::Native,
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
