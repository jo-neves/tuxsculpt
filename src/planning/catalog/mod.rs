//! What can be installed: package names for each distro, repos, releases and help texts.
//!
//! The data lives in `catalog/*.toml`. Entries are named after the config option they belong to,
//! such as `audio.server.pipewire` or `apps.catalog.firefox`, so the config, the help texts and the
//! planner all use the same names.

mod explain;
mod options;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use jiff::civil::Date;
use serde::{
    Deserialize, Deserializer,
    de::{self, IntoDeserializer},
};

use crate::config::system::{DistroName, Firmware, Init};

pub use self::explain::{ExplainError, Explanation, ValueHelp, explain};
pub use self::options::option_paths;

/// The entries for fonts.
pub(crate) const FONTS: &str = "fonts.families";
/// Accepts the monospaced fonts among [`FONTS`].
pub(crate) const MONOSPACE: &str = "fonts.monospace";

/// Returns where the entries that `option` accepts are in the catalog. Most are below its own path.
pub(crate) fn entries_for(option: &str) -> &str {
    if option == MONOSPACE { FONTS } else { option }
}

/// Changes when installed systems have to change too: a package or option was renamed, replaced or
/// dropped, or `tuxsculpt` writes a file somewhere else. `tuxsculpt migrate` then does it.
pub const CATALOG_VERSION: u32 = 1;

const ENTRY_FILES: [&str; 5] = [
    include_str!("../../../catalog/system.toml"),
    include_str!("../../../catalog/desktop.toml"),
    include_str!("../../../catalog/hardware.toml"),
    include_str!("../../../catalog/apps.toml"),
    include_str!("../../../catalog/dev.toml"),
];
const REPOS_FILE: &str = include_str!("../../../catalog/repos.toml");
const RELEASES_FILE: &str = include_str!("../../../catalog/releases.toml");
const RECOMMENDED_FILE: &str = include_str!("../../../catalog/recommended.toml");

/// Everything in `catalog/*.toml`.
#[derive(Debug)]
pub struct Catalog {
    entries: BTreeMap<String, Entry>,
    repos: BTreeMap<String, Repo>,
    releases: BTreeMap<String, Releases>,
    /// Paths of the values to recommend, such as `disk.filesystem.ext4`.
    recommended: BTreeSet<String>,
}

impl Catalog {
    /// Returns the catalog built into this program.
    #[must_use]
    pub fn get() -> &'static Self {
        static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
            let entries = ENTRY_FILES
                .iter()
                .flat_map(|file| {
                    toml::from_str::<BTreeMap<String, Entry>>(file)
                        .expect("built-in catalog entries are valid")
                })
                .collect();
            let recommended: BTreeMap<String, Vec<String>> =
                toml::from_str(RECOMMENDED_FILE).expect("built-in recommendations are valid");
            Catalog {
                entries,
                repos: toml::from_str(REPOS_FILE).expect("built-in repos are valid"),
                releases: toml::from_str(RELEASES_FILE).expect("built-in releases are valid"),
                recommended: recommended
                    .iter()
                    .flat_map(|(field, values)| {
                        values.iter().map(move |value| format!("{field}.{value}"))
                    })
                    .collect(),
            }
        });
        &CATALOG
    }

    /// Returns the entry for an option, such as `apps.catalog.firefox`.
    #[must_use]
    pub fn entry(&self, path: &str) -> Option<&Entry> {
        self.entries.get(path)
    }

    /// Returns the entry for an option, with the catalog's own copy of its path.
    pub(crate) fn entry_with_path(&self, path: &str) -> Option<(&str, &Entry)> {
        let (path, entry) = self.entries.get_key_value(path)?;
        Some((path, entry))
    }

    /// Returns the release of an option to download on distros that don't package it.
    #[must_use]
    pub fn pinned(&self, path: &str) -> Option<&PinnedRelease> {
        self.entry(path)?.pinned.as_ref()
    }

    /// Returns the option whose pinned release comes from the project at `homepage`, and the release.
    #[must_use]
    pub fn pinned_from(&self, homepage: &str) -> Option<(&str, &PinnedRelease)> {
        self.entries().find_map(|(path, entry)| {
            let release = entry.pinned.as_ref()?;
            (release.homepage == homepage).then_some((path, release))
        })
    }

    /// Returns every entry with its path.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.entries
            .iter()
            .map(|(path, entry)| (path.as_str(), entry))
    }

    /// Returns the entries directly below `parent`, by their last name.
    pub fn children<'a>(&'a self, parent: &'a str) -> impl Iterator<Item = (&'a str, &'a Entry)> {
        self.entries().filter_map(move |(path, entry)| {
            let id = path.strip_prefix(parent)?.strip_prefix('.')?;
            (!id.contains('.')).then_some((id, entry))
        })
    }

    /// Returns whether a value, such as `disk.filesystem.ext4`, suits someone who isn't sure.
    #[must_use]
    pub fn recommends(&self, path: &str) -> bool {
        self.recommended.contains(path)
    }

    /// Returns the paths of the values that suit someone who isn't sure.
    pub fn recommended(&self) -> impl Iterator<Item = &str> {
        self.recommended.iter().map(String::as_str)
    }

    /// Returns an extra package repo.
    #[must_use]
    pub fn repo(&self, id: &str) -> Option<&Repo> {
        self.repos.get(id)
    }

    /// Returns every extra package repo with its ID.
    pub fn repos(&self) -> impl Iterator<Item = (&str, &Repo)> {
        self.repos.iter().map(|(id, repo)| (id.as_str(), repo))
    }

    /// Returns a distro's releases. Arch and Gentoo have none.
    #[must_use]
    pub fn releases(&self, distro: DistroName) -> Option<&Releases> {
        self.releases.get(&distro.to_string().to_lowercase())
    }
}

/// One option: how to install it and how to explain it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a line of the catalog that is either there or not"
)]
pub struct Entry {
    /// Its name in the menu, for apps that open in the browser.
    pub name: Option<String>,
    /// For monospaced fonts: the name that apps know it by.
    pub monospace: Option<String>,
    /// Group shown in lists.
    pub category: Option<String>,
    /// What it is. Config fields and values use their description in the schema instead.
    pub summary: Option<String>,
    /// More about it.
    pub details: Option<String>,
    /// Who should pick it.
    pub pick_if: Option<String>,
    /// Something to know before picking it.
    pub warning: Option<String>,
    /// Paths of other entries it needs.
    #[serde(default)]
    pub requires: Vec<String>,
    /// For kernels: older versions stay available, so a version can be pinned.
    #[serde(default)]
    pub keeps_old_versions: bool,
    /// Distros where installing it compiles a kernel module, which needs the kernel's headers.
    /// Fedora isn't listed, because akmods installs them itself.
    #[serde(default)]
    pub builds_modules: Vec<DistroName>,
    /// x86-64 levels its packages are built for, lowest first. `{x86_level}` in a package becomes
    /// the highest one the processor runs, or the lowest when the processor is unknown.
    #[serde(default)]
    pub x86_levels: Vec<u8>,
    /// Nobody builds it for Macs with Apple's own processor.
    #[serde(default)]
    pub not_on_apple_silicon: bool,
    /// The release to download on distros that don't package it.
    pinned: Option<PinnedRelease>,
    #[serde(default)]
    unsupported: PerDistro<String>,
    #[serde(default, deserialize_with = "package_lists")]
    install: PerDistro<Vec<String>>,
    /// For programming environments: what to install when mise manages the language. An empty list
    /// says that mise doesn't work well there, so the next way is used.
    #[serde(default, deserialize_with = "package_lists")]
    mise: PerDistro<Vec<String>>,
    /// For programming environments: what to install when the language's own tool manages it. An
    /// empty list says that the distro's packages are better there.
    #[serde(default, deserialize_with = "package_lists")]
    native: PerDistro<Vec<String>>,
    /// Whether it gives editors code completion, so `dev_envs.language_servers` adds it.
    #[serde(default)]
    pub language_server: bool,
    /// What to install instead without systemd.
    #[serde(default, deserialize_with = "package_lists")]
    without_systemd: PerDistro<Vec<String>>,
    /// Its programs only exist for glibc.
    #[serde(default)]
    pub needs_glibc: bool,
    /// For Gentoo: the packages that only have versions it's still testing.
    #[serde(default)]
    pub testing: Vec<String>,
    /// For Gentoo: the licenses of its packages that aren't for free software.
    #[serde(default)]
    pub licenses: Vec<String>,
    /// What to install instead on BIOS computers.
    #[serde(default, deserialize_with = "package_lists")]
    install_bios: PerDistro<Vec<String>>,
    /// For drivers: what to install instead on kernels that the distro has a compiled module for,
    /// by the kernel's path.
    #[serde(default)]
    prebuilt: PerDistro<BTreeMap<String, Vec<String>>>,
    #[serde(default)]
    services: PerDistro<Vec<String>>,
    /// The services without systemd, on distros that also have it, when they have other names.
    #[serde(default)]
    init_scripts: PerDistro<Vec<String>>,
    #[serde(default, deserialize_with = "package_lists")]
    headers: PerDistro<Vec<String>>,
    /// For graphics drivers: what `graphics.video_acceleration` adds.
    #[serde(default, deserialize_with = "package_lists")]
    video_acceleration: PerDistro<Vec<String>>,
    /// For graphics drivers: what `graphics.lib32` adds.
    #[serde(default, deserialize_with = "package_lists")]
    lib32: PerDistro<Vec<String>>,
    /// For graphics drivers: what setting `graphics.hybrid` to `offload` adds.
    #[serde(default, deserialize_with = "package_lists")]
    offload: PerDistro<Vec<String>>,
    /// For graphics drivers: what CUDA needs from this driver's series.
    #[serde(default, deserialize_with = "package_lists")]
    cuda: PerDistro<Vec<String>>,
}

/// A release of a project, checked against its checksum.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedRelease {
    /// Address of the project.
    pub homepage: String,
    /// The version.
    pub version: String,
    /// The release's name in its address, when it isn't "v" and the version.
    tag: Option<String>,
    /// Address of the folder with the files, when they aren't on GitHub.
    folder: Option<String>,
    files: PerDistro<PinnedFile>,
}

/// A file of a [`PinnedRelease`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedFile {
    /// Its name.
    pub name: String,
    /// Its SHA-256 checksum.
    pub sha256: String,
}

impl PinnedRelease {
    /// Returns the file for a distro.
    #[must_use]
    pub fn file(&self, distro: DistroName) -> Option<&PinnedFile> {
        self.files.for_distro(distro)
    }

    /// Returns the address of one of its files.
    #[must_use]
    pub fn url(&self, file: &PinnedFile) -> String {
        let name = &file.name;
        if let Some(folder) = &self.folder {
            return format!("{folder}/{name}");
        }
        let tag = self.tag.clone();
        let tag = tag.unwrap_or_else(|| format!("v{}", self.version));
        format!("{}/releases/download/{tag}/{name}", self.homepage)
    }
}

/// What an entry adds only when another option asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extra {
    /// For kernels: what drivers need to compile a module for it.
    Headers,
    /// For graphics drivers: playing and recording video on the GPU.
    VideoAcceleration,
    /// For graphics drivers: 32-bit libraries.
    Lib32,
    /// For graphics drivers: running only chosen apps on the second GPU.
    Offload,
    /// For graphics drivers: running CUDA apps.
    Cuda,
}

impl Entry {
    /// Returns whether it needs something below `section`, such as `gaming.launchers`.
    pub(crate) fn requires_any(&self, section: &str) -> bool {
        let mut required = self.requires.iter();
        required.any(|required| required.starts_with(section))
    }

    /// Returns the x86-64 levels that it has different packages for, and `None` for any other
    /// processor.
    pub fn processors(&self) -> impl Iterator<Item = Option<u8>> {
        let levels = self.x86_levels.iter().copied();
        std::iter::once(None).chain(levels.map(Some))
    }

    /// Returns what to install on `target`, or why it isn't available there.
    #[must_use]
    pub fn availability(&self, target: &Target) -> Availability {
        if let Some(reason) = self.unsupported.for_target(target) {
            return Availability::Unavailable(Some(reason.clone()));
        }
        if target.is_apple_silicon && self.not_on_apple_silicon {
            let reason = "There's no version for Macs with Apple's own processor.";
            return Availability::Unavailable(Some(reason.to_owned()));
        }
        if let Some(needed) = self.needs_newer_processor(target) {
            return Availability::Unavailable(Some(format!(
                "It needs an x86-64-v{needed} processor or newer."
            )));
        }
        if self.install.is_empty() {
            return Availability::Available(Vec::new());
        }
        let for_bios = self
            .install_bios
            .for_target(target)
            .filter(|_| target.firmware == Firmware::Bios);
        let without_systemd = self
            .without_systemd
            .for_target(target)
            .filter(|_| target.init != Init::Systemd);
        let sources = for_bios
            .or(without_systemd)
            .or_else(|| self.install.for_target(target));
        let Some(sources) = sources else {
            return Availability::Unavailable(None);
        };
        Availability::Available(
            sources
                .iter()
                .map(|source| self.source(target, source))
                .collect(),
        )
    }

    /// Returns what to install on `target` when `route` manages the language, or why it isn't
    /// available there. The ways after it are used where it doesn't work.
    #[must_use]
    pub fn availability_by(&self, target: &Target, route: Route) -> Availability {
        let routes: &[_] = match route {
            Route::Mise => &[&self.mise, &self.native],
            Route::Native => &[&self.native],
            Route::Distro => &[],
        };
        // An empty list for Alpine says that there's no version for musl.
        let is_for_glibc = |route: &PerDistro<Vec<String>>| {
            let alpine = route.for_distro(DistroName::Alpine);
            alpine.is_some_and(Vec::is_empty)
        };
        let mut lists = routes
            .iter()
            .filter(|route| !(target.is_musl && is_for_glibc(route)))
            .filter_map(|route| route.for_target(target));
        let Some(sources) = lists.find(|sources| !sources.is_empty()) else {
            return self.availability(target);
        };
        let sources = sources.iter().map(|source| self.source(target, source));
        Availability::Available(sources.collect())
    }

    /// Returns whether mise installs it on some distro.
    #[must_use]
    pub fn uses_mise(&self) -> bool {
        !self.mise.is_empty()
    }

    /// Returns whether another way than the distro's packages installs it on some distro.
    #[must_use]
    pub fn has_version_manager(&self) -> bool {
        !self.mise.is_empty() || !self.native.is_empty()
    }

    /// Returns the lowest x86-64 level it's built for, when `target`'s processor is older than
    /// that.
    #[must_use]
    pub fn needs_newer_processor(&self, target: &Target) -> Option<u8> {
        let &lowest = self.x86_levels.first()?;
        let level = target.x86_level?;
        (level < lowest).then_some(lowest)
    }

    /// Returns the highest x86-64 level it's built for that `target`'s processor runs, or the
    /// lowest when the processor is unknown. `None` when it has one build for every processor.
    fn x86_build(&self, target: &Target) -> Option<u8> {
        let &lowest = self.x86_levels.first()?;
        let Some(level) = target.x86_level else {
            return Some(lowest);
        };
        self.x86_levels
            .iter()
            .copied()
            .filter(|&built| built <= level)
            .max()
    }

    fn source(&self, target: &Target, source: &str) -> Source {
        let filled = target.fill_in(source);
        Source::parse(&match self.x86_build(target) {
            Some(level) => filled.replace("{x86_level}", &level.to_string()),
            None => filled,
        })
    }

    /// Returns the distros it can be installed on.
    #[must_use]
    pub fn distros(&self) -> Vec<DistroName> {
        DistroName::ALL
            .into_iter()
            .filter(|&distro| {
                self.unsupported.for_distro(distro).is_none()
                    && (self.install.is_empty() || self.install.has(distro))
            })
            .collect()
    }

    /// Returns whether `distro` can have it in some way: from its packages, or from what manages a
    /// programming language.
    #[must_use]
    pub fn is_offered_on(&self, distro: DistroName) -> bool {
        let is_managed = [&self.mise, &self.native].into_iter().any(|sources| {
            let sources = sources.for_distro(distro);
            sources.is_some_and(|sources| !sources.is_empty())
        });
        is_managed || self.distros().contains(&distro)
    }

    /// Returns what to add for an option that isn't always wanted.
    #[must_use]
    pub fn extra(&self, extra: Extra, target: &Target) -> Vec<Source> {
        let sources = match extra {
            Extra::Headers => &self.headers,
            Extra::VideoAcceleration => &self.video_acceleration,
            Extra::Lib32 => &self.lib32,
            Extra::Offload => &self.offload,
            Extra::Cuda => &self.cuda,
        };
        sources
            .for_target(target)
            .into_iter()
            .flatten()
            .map(|source| self.source(target, source))
            .collect()
    }

    /// Returns the paths of the kernels that the distro has a compiled module for.
    pub fn prebuilt_kernels(&self, distro: DistroName) -> impl Iterator<Item = &str> {
        let kernels = self.prebuilt.for_distro(distro);
        kernels.into_iter().flatten().map(|(path, _)| path.as_str())
    }

    /// Returns what to install so that nothing has to be compiled for `kernels`, or `None` if one
    /// of them has no compiled module.
    #[must_use]
    pub fn prebuilt(&self, target: &Target, kernels: &[&str]) -> Option<Vec<Source>> {
        let prebuilt = self.prebuilt.for_target(target)?;
        let sources: Option<Vec<_>> = kernels.iter().map(|&path| prebuilt.get(path)).collect();
        let sources = sources?.into_iter().flatten();
        Some(sources.map(|source| self.source(target, source)).collect())
    }

    /// Returns the services to turn on, by the names that `init` knows them by.
    #[must_use]
    pub fn services(&self, distro: DistroName, init: Init) -> &[String] {
        self.init_scripts
            .for_distro(distro)
            .filter(|_| init != Init::Systemd)
            .or_else(|| self.services.for_distro(distro))
            .map_or(&[], Vec::as_slice)
    }
}

/// What manages a programming language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// mise, or the next ones for what it doesn't cover.
    Mise,
    /// The language's own tool, or the distro's packages when there's none.
    Native,
    /// The distro's packages.
    Distro,
}

/// The system an entry is installed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The distro.
    pub distro: DistroName,
    /// Its release. Empty on Arch and Gentoo.
    pub release: String,
    /// NVIDIA driver series, for distros that package several.
    pub nvidia_branch: String,
    /// The firmware type.
    pub firmware: Firmware,
    /// The processor's x86-64 level. `None` when it's unknown, such as for a disk image.
    pub x86_level: Option<u8>,
    /// Whether it's a Mac with Apple's own processor, which runs other packages.
    pub is_apple_silicon: bool,
    /// The init system.
    pub init: Init,
    /// Whether its C library is musl instead of glibc.
    pub is_musl: bool,
}

impl Target {
    fn fill_in(&self, source: &str) -> String {
        let codename = Catalog::get()
            .releases(self.distro)
            .and_then(|releases| releases.codenames.get(&self.release))
            .map_or("", String::as_str);
        source
            .replace("{release}", &self.release)
            .replace("{codename}", codename)
            .replace("{nvidia}", &self.nvidia_branch)
    }
}

/// Whether an entry can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// It can, from these sources. Empty when there's nothing to install.
    Available(Vec<Source>),
    /// It can't, with the reason if there's a specific one.
    Unavailable(Option<String>),
}

/// Where something is installed from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// The distro's own packages.
    Package(String),
    /// An extra package repo.
    Repo {
        /// The repo's ID.
        repo: String,
        /// The package.
        package: String,
    },
    /// The Arch User Repository.
    Aur(String),
    /// Flathub.
    Flatpak(String),
    /// The Snap Store.
    Snap(String),
    /// npm, for each user.
    Npm(String),
    /// mise, for each user.
    Mise(String),
    /// A recipe in `assets/dev_envs/tools.sh`, with its arguments, for each user.
    Recipe(String),
    /// The vendor's install script, for each user.
    Script(String),
    /// A download from the project's site.
    Release(String),
    /// A Git repository to clone.
    Git(String),
    /// A site that a menu entry opens in the browser, for services without an app.
    Web(String),
}

impl Source {
    /// What a source says where the version in the config goes.
    pub const VERSION: &str = "{version}";

    /// Returns whether it's installed in the home folder of each user, with their permissions.
    #[must_use]
    pub fn is_for_users(&self) -> bool {
        matches!(
            self,
            Self::Npm(_) | Self::Mise(_) | Self::Recipe(_) | Self::Script(_)
        )
    }

    /// Reads the catalog's short form, such as `aur:paru` or `repo:docker/docker-ce`. Text with no
    /// known prefix is a distro package.
    fn parse(text: &str) -> Self {
        let Some((kind, value)) = text.split_once(':') else {
            return Self::Package(text.to_owned());
        };
        let value = value.to_owned();
        match kind {
            "repo" => {
                let (repo, package) = value
                    .split_once('/')
                    .expect("repo sources have a repo and a package");
                Self::Repo {
                    repo: repo.to_owned(),
                    package: package.to_owned(),
                }
            }
            "aur" => Self::Aur(value),
            "flatpak" => Self::Flatpak(value),
            "snap" => Self::Snap(value),
            "npm" => Self::Npm(value),
            "mise" => Self::Mise(value),
            "recipe" => Self::Recipe(value),
            "script" => Self::Script(value),
            "release" => Self::Release(value),
            "git" => Self::Git(value),
            "web" => Self::Web(value),
            _ => Self::Package(text.to_owned()),
        }
    }
}

/// An extra package repo.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    /// Its name.
    pub name: String,
    /// Who runs it.
    pub owner: RepoOwner,
    /// A page about it.
    pub homepage: String,
    /// The fingerprints of the primary keys that may sign its packages. A downloaded key file is
    /// only used for these, so a changed file can't make other keys trusted.
    #[serde(default)]
    pub keys: Vec<String>,
    /// For apt: the `Origin` in the repo's `Release` file, to only take the packages from it that the
    /// distro doesn't have. It's another distro's repo, whose versions of the rest would replace this
    /// one's.
    #[serde(default)]
    pub only_missing_from: Option<String>,
    /// For dnf: its packages win over the distro's, whatever their versions.
    #[serde(default)]
    pub replaces_distro_packages: bool,
    /// Nobody signs its packages, so they can't be checked. Only pacman can add it.
    #[serde(default)]
    pub unsigned: bool,
    /// Where its packages are, for the distros that `tuxsculpt` adds it to with [`RepoSource`]s.
    #[serde(default)]
    sources: PerDistro<Vec<RepoSource>>,
}

impl Repo {
    /// Returns whether the config has to allow it first.
    #[must_use]
    pub fn needs_consent(&self) -> bool {
        self.owner == RepoOwner::Community
    }

    /// Returns whether `tuxsculpt` adds it to `distro` from its [`RepoSource`]s.
    #[must_use]
    pub fn has_sources(&self, distro: DistroName) -> bool {
        self.sources.has(distro)
    }

    /// Returns where its packages are for `target`, with `{codename}` filled in. Empty when it's
    /// added another way.
    #[must_use]
    pub fn sources(&self, target: &Target) -> Vec<RepoSource> {
        let sources = self.sources.for_target(target).into_iter().flatten();
        sources
            .map(|source| RepoSource {
                url: target.fill_in(&source.url),
                suite: source.suite.as_ref().map(|suite| target.fill_in(suite)),
                ..source.clone()
            })
            .collect()
    }
}

/// 1 address of a package repo.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoSource {
    /// Its address. For dnf, the folder with `repodata`, which may use dnf's `$releasever` and
    /// `$basearch`. For pacman, it may use `$arch` and `$repo`. For apt, it may contain
    /// `{codename}`.
    pub url: String,
    /// apt's suite, which may contain `{codename}`. One that ends with `/` is a folder, and has no
    /// components. `None` for dnf and pacman.
    #[serde(default)]
    pub suite: Option<String>,
    /// apt's components.
    #[serde(default)]
    pub components: Vec<String>,
    /// The key file's address. Without it, the distro's own keys sign the repo.
    #[serde(default)]
    pub key: Option<String>,
}

/// Who runs a package repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepoOwner {
    /// The distro.
    Official,
    /// The company that makes the app.
    Vendor,
    /// A community. These must be allowed in the config.
    Community,
}

/// A distro's releases.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Releases {
    /// The release to use when the config doesn't set one.
    pub default: String,
    /// The names that apt repos use for the releases, such as "trixie".
    #[serde(default)]
    pub codenames: BTreeMap<String, String>,
    /// The last day each release gets updates.
    pub ends: BTreeMap<String, Date>,
}

/// A value for each distro, or one for all of them. A key such as `ubuntu@24.04` holds the value
/// for one release, because package names can change between releases.
#[derive(Debug)]
struct PerDistro<T> {
    any: Option<T>,
    arch: Option<T>,
    debian: Option<T>,
    ubuntu: Option<T>,
    fedora: Option<T>,
    alpine: Option<T>,
    gentoo: Option<T>,
    releases: Vec<ForRelease<T>>,
}

/// The value for one release of a distro.
#[derive(Debug)]
struct ForRelease<T> {
    distro: DistroName,
    release: String,
    value: T,
}

// Derived `Default` would need `T: Default`.
impl<T> Default for PerDistro<T> {
    fn default() -> Self {
        Self {
            any: None,
            arch: None,
            debian: None,
            ubuntu: None,
            fedora: None,
            alpine: None,
            gentoo: None,
            releases: Vec::new(),
        }
    }
}

// Release keys can't be fields, so the keys are read by hand.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for PerDistro<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut per_distro = Self::default();
        for (key, value) in BTreeMap::<String, T>::deserialize(deserializer)? {
            if key == "any" {
                per_distro.any = Some(value);
                continue;
            }
            let (name, release) = match key.split_once('@') {
                Some((name, release)) => (name, Some(release)),
                None => (key.as_str(), None),
            };
            let distro = DistroName::deserialize(name.into_deserializer()).map_err(
                |_: de::value::Error| de::Error::custom(format!("unknown distro in \"{key}\"")),
            )?;
            match release {
                Some("") => {
                    return Err(de::Error::custom(format!(
                        "no release after \"@\" in \"{key}\""
                    )));
                }
                Some(release) => per_distro.releases.push(ForRelease {
                    distro,
                    release: release.to_owned(),
                    value,
                }),
                None => *per_distro.own_mut(distro) = Some(value),
            }
        }
        Ok(per_distro)
    }
}

/// Reads lists of packages. A list for `any` distro only counts for Gentoo when nothing in it comes
/// from the distro, because Gentoo's packages have other names.
fn package_lists<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<PerDistro<Vec<String>>, D::Error> {
    const FOR_EVERY_DISTRO: [&str; 8] = [
        "flatpak:", "git:", "mise:", "npm:", "recipe:", "release:", "script:", "web:",
    ];
    let mut lists = PerDistro::<Vec<String>>::deserialize(deserializer)?;
    let is_shared = |source: &String| FOR_EVERY_DISTRO.iter().any(|kind| source.starts_with(kind));
    if !lists.applies_to_all(is_shared) {
        lists.leave_out(DistroName::Gentoo);
    }
    Ok(lists)
}

impl PerDistro<Vec<String>> {
    /// Returns whether everything in the list for any distro is `shared` by all of them.
    fn applies_to_all(&self, is_shared: impl Fn(&String) -> bool) -> bool {
        let sources = self.any.as_ref();
        sources.is_none_or(|sources| sources.iter().all(is_shared))
    }

    /// Gives the list for any distro to each one that has none, except for `other`.
    fn leave_out(&mut self, other: DistroName) {
        let any = self.any.take();
        for distro in DistroName::ALL {
            let own = self.own_mut(distro);
            if distro != other && own.is_none() {
                own.clone_from(&any);
            }
        }
    }
}

impl<T> PerDistro<T> {
    fn own(&self, distro: DistroName) -> Option<&T> {
        match distro {
            DistroName::Arch => self.arch.as_ref(),
            DistroName::Debian => self.debian.as_ref(),
            DistroName::Ubuntu => self.ubuntu.as_ref(),
            DistroName::Fedora => self.fedora.as_ref(),
            DistroName::Alpine => self.alpine.as_ref(),
            DistroName::Gentoo => self.gentoo.as_ref(),
        }
    }

    fn own_mut(&mut self, distro: DistroName) -> &mut Option<T> {
        match distro {
            DistroName::Arch => &mut self.arch,
            DistroName::Debian => &mut self.debian,
            DistroName::Ubuntu => &mut self.ubuntu,
            DistroName::Fedora => &mut self.fedora,
            DistroName::Alpine => &mut self.alpine,
            DistroName::Gentoo => &mut self.gentoo,
        }
    }

    /// Returns the distro's value, ignoring the values for single releases.
    fn for_distro(&self, distro: DistroName) -> Option<&T> {
        self.own(distro).or(self.any.as_ref())
    }

    /// Returns whether the distro, or one of its releases, has a value.
    fn has(&self, distro: DistroName) -> bool {
        let mut releases = self.releases.iter();
        self.for_distro(distro).is_some() || releases.any(|release| release.distro == distro)
    }

    /// Returns the value for the target's release, or else for its distro.
    fn for_target(&self, target: &Target) -> Option<&T> {
        self.releases
            .iter()
            .find(|release| release.distro == target.distro && release.release == target.release)
            .map(|release| &release.value)
            .or_else(|| self.for_distro(target.distro))
    }

    fn is_empty(&self) -> bool {
        self.releases.is_empty()
            && DistroName::ALL
                .into_iter()
                .all(|distro| self.for_distro(distro).is_none())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn package_names_of_other_distros_are_not_used_on_gentoo() {
        let lists = |value| package_lists(value).unwrap();
        let names = lists(json!({ "any": ["git"], "fedora": ["git-core"] }));
        assert!(!names.has(DistroName::Gentoo));
        assert_eq!(names.for_distro(DistroName::Arch).unwrap(), &["git"]);
        assert_eq!(names.for_distro(DistroName::Fedora).unwrap(), &["git-core"]);

        let shared = lists(json!({ "any": ["flatpak:org.example.App"] }));
        assert!(shared.has(DistroName::Gentoo));

        let own = lists(json!({ "any": ["git"], "gentoo": ["dev-vcs/git"] }));
        assert_eq!(
            own.for_distro(DistroName::Gentoo).unwrap(),
            &["dev-vcs/git"]
        );
    }
}
