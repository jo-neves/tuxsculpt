//! The base system: distro, kernel, init, boot, language, services and post-install steps.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::skip_serializing_none;

use super::{
    check::Check,
    text::{
        AbsolutePath, CatalogId, CompilerFlags, FileMode, HttpsUrl, ItemName, LicenseName,
        PortageName, UseFlag, UserName,
    },
};

/// The base distro. Can't be changed after install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Distro {
    /// The distro to install.
    pub name: Option<DistroName>,
    /// Release or channel, such as `13` or `26.04`. Arch and Gentoo have none.
    pub release: Option<String>,
    /// Package mirrors to use instead of the default ones.
    pub mirrors: Option<Vec<HttpsUrl>>,
    /// Allow a release that no longer gets updates in `validate` and `plan`. `apply` still refuses
    /// it, because its packages have moved off the default servers.
    pub allow_unsupported: Option<bool>,
}

/// A supported distro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DistroName {
    /// Arch Linux.
    Arch,
    /// Debian.
    Debian,
    /// Ubuntu.
    Ubuntu,
    /// Fedora.
    Fedora,
    /// Alpine Linux.
    Alpine,
    /// Gentoo, to choose every part of the system yourself.
    Gentoo,
}

impl DistroName {
    /// Every supported distro.
    pub const ALL: [Self; 6] = [
        Self::Arch,
        Self::Debian,
        Self::Ubuntu,
        Self::Fedora,
        Self::Alpine,
        Self::Gentoo,
    ];

    /// Returns whether its packages come from apt.
    #[must_use]
    pub fn uses_apt(self) -> bool {
        matches!(self, Self::Debian | Self::Ubuntu)
    }

    /// Returns whether it signs the files that start it, so that Secure Boot allows them.
    #[must_use]
    pub fn has_signed_files(self) -> bool {
        matches!(self, Self::Debian | Self::Ubuntu | Self::Fedora)
    }
}

impl std::fmt::Display for DistroName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Arch => "Arch",
            Self::Debian => "Debian",
            Self::Ubuntu => "Ubuntu",
            Self::Fedora => "Fedora",
            Self::Alpine => "Alpine",
            Self::Gentoo => "Gentoo",
        })
    }
}

/// Options for Gentoo's package manager, Portage. Only for Gentoo.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gentoo {
    /// Build every package with extra protection against attacks. Can't be changed after install.
    pub hardened: Option<bool>,
    /// Where packages come from. `prebuilt` when no config sets it.
    pub packages: Option<GentooPackages>,
    /// Use package versions that Gentoo is still testing, for the whole system.
    pub testing: Option<bool>,
    /// Packages to use testing versions of, such as `app-editors/neovim`.
    pub testing_packages: Option<Vec<PortageName>>,
    /// USE flags for the whole system, which turn features of packages on, or off with a `-` first.
    #[serde(rename = "use")]
    pub use_flags: Option<Vec<UseFlag>>,
    /// USE flags for single packages, by the package's name, such as `media-video/mpv`.
    pub package_use: Option<BTreeMap<PortageName, Vec<UseFlag>>>,
    /// Options for the C and C++ compilers.
    pub cflags: Option<CompilerFlags>,
    /// Number of parallel build jobs. As many as the processor and the memory allow when no config
    /// sets it.
    #[schemars(range(min = 1))]
    pub jobs: Option<std::num::NonZeroU16>,
    /// Licenses you accept, besides the ones of free software. Some packages need one, such as
    /// firmware.
    pub accept_licenses: Option<Vec<LicenseName>>,
}

/// Where Gentoo's packages come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GentooPackages {
    /// Download the packages that Gentoo compiled where they fit, and compile the rest.
    Prebuilt,
    /// Compile every package on this computer. It can take many hours.
    Compile,
}

/// The kernel. `build` selects which other fields are allowed.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = kernel_rules)]
pub struct Kernel {
    /// How to get the kernel. `precompiled` when no config sets it.
    pub build: Option<KernelBuild>,
    /// Version to install or build. For `precompiled`, only where the source keeps old versions.
    pub version: Option<String>,
    /// Only for `precompiled`: where the package comes from, such as `official`, `backports` or
    /// `xanmod`.
    pub source: Option<CatalogId>,
    /// Only for `precompiled`: kernel variant, such as `lts`, `zen` or `hardened`.
    pub variant: Option<CatalogId>,
    /// Only for `source`: `kernel.org`, or the HTTPS address of a Git repository, whose tag or branch
    /// is then `version`. `kernel.org` when no config sets it.
    pub from: Option<ItemName>,
    /// Only for `source`: kernel build configuration.
    pub config: Option<KernelConfig>,
    /// Only for `source`: patch files to apply. Accepts `*` patterns.
    pub patches: Option<Vec<String>>,
    /// Only for `source`: number of parallel build jobs. As many as the processor and the memory
    /// allow when no config sets it.
    #[schemars(range(min = 1))]
    pub jobs: Option<std::num::NonZeroU16>,
    /// Only for `source`: also install the distro's own kernel, in case the custom one doesn't
    /// start. On by default.
    pub fallback_kernel: Option<bool>,
}

/// How to get the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum KernelBuild {
    /// Install a kernel package.
    Precompiled,
    /// Compile the kernel during the install.
    Source,
}

impl Kernel {
    /// Where released kernels come from. The value of `from` when no config sets it.
    pub(crate) const OFFICIAL_SOURCE: &str = "kernel.org";

    /// Returns whether it's compiled during the install.
    pub(crate) fn is_from_source(&self) -> bool {
        self.build == Some(KernelBuild::Source)
    }

    /// Returns the Git repository with the source code. `None` for a release from kernel.org.
    pub(crate) fn repository(&self) -> Option<&str> {
        let from = self.from.as_ref().map(ItemName::as_str);
        from.filter(|from| *from != Self::OFFICIAL_SOURCE)
    }

    /// Returns what the build configuration starts from.
    pub(crate) fn base(&self) -> KernelBase<'_> {
        let base = self
            .config
            .as_ref()
            .and_then(|config| config.base.as_deref());
        match base {
            None | Some("distro") => KernelBase::Distro,
            Some("defconfig") => KernelBase::Defconfig,
            Some("localmodconfig") => KernelBase::Localmodconfig,
            Some(path) => KernelBase::File(path),
        }
    }
}

/// What the build configuration of a kernel starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KernelBase<'a> {
    /// The configuration of the distro's own kernel.
    Distro,
    /// The kernel's defaults for the processor.
    Defconfig,
    /// The distro's, with only the drivers that are in use.
    Localmodconfig,
    /// A complete `.config` file, or a word that means nothing.
    File(&'a str),
}

impl KernelBase<'_> {
    /// Returns how many GB compiling a kernel takes while it runs.
    pub(crate) fn build_gigabytes(self) -> u64 {
        match self {
            Self::Defconfig | Self::Localmodconfig => 10,
            Self::Distro | Self::File(_) => 25,
        }
    }
}

impl Check for Kernel {
    fn check(&self) -> Result<(), &'static str> {
        let has_precompiled_fields = self.source.is_some() || self.variant.is_some();
        let has_source_fields = self.from.is_some()
            || self.config.is_some()
            || self.patches.is_some()
            || self.jobs.is_some()
            || self.fallback_kernel.is_some();
        match self.build {
            Some(KernelBuild::Precompiled) if has_source_fields => Err(
                "\"from\", \"config\", \"patches\", \"jobs\", and \"fallback_kernel\" only work when the kernel's \"build\" is \"source\".",
            ),
            Some(KernelBuild::Source) if has_precompiled_fields => Err(
                "\"source\" and \"variant\" only work when the kernel's \"build\" is \"precompiled\".",
            ),
            _ => Ok(()),
        }
    }
}

/// Adds the rules in [`Kernel::check`] to the schema. `null` stays allowed, because a layer uses it
/// to unset a field.
fn kernel_rules(schema: &mut schemars::Schema) {
    let only_null = json!({ "type": "null" });
    schema.insert(
        "allOf".to_owned(),
        json!([
            {
                "if": { "properties": { "build": { "const": "precompiled" } }, "required": ["build"] },
                "then": { "properties": {
                    "from": only_null,
                    "config": only_null,
                    "patches": only_null,
                    "jobs": only_null,
                    "fallback_kernel": only_null,
                } },
            },
            {
                "if": { "properties": { "build": { "const": "source" } }, "required": ["build"] },
                "then": { "properties": { "source": only_null, "variant": only_null } },
            },
        ]),
    );
}

/// Build configuration for a kernel compiled from source.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KernelConfig {
    /// `distro`, `defconfig`, `localmodconfig`, or the path of a full `.config` file.
    pub base: Option<String>,
    /// Config fragments merged on top of the base.
    pub fragments: Option<Vec<String>>,
}

/// The init system. Support depends on the distro. Can't be changed after install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Init {
    /// systemd. The default everywhere except Alpine and Gentoo.
    Systemd,
    /// `OpenRC`. The default on Alpine and Gentoo.
    Openrc,
    /// runit.
    Runit,
    /// s6.
    S6,
    /// dinit.
    Dinit,
}

/// Core system libraries.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SystemLibs {
    /// The C library. A choice on Gentoo, where it's glibc when no config sets it. Fixed by the
    /// other distros: musl on Alpine, glibc elsewhere.
    pub libc: Option<Libc>,
    /// More libraries to install.
    pub extra: Option<Vec<CatalogId>>,
}

/// A C library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Libc {
    /// GNU C library.
    Glibc,
    /// musl.
    Musl,
}

/// How the computer starts.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Boot {
    /// The bootloader. GRUB unless you or a preset choose another.
    pub loader: Option<Bootloader>,
    /// Firmware type. Detected when left out.
    pub firmware: Option<Firmware>,
    /// How to sign the boot files for Secure Boot.
    pub secure_boot: Option<SecureBoot>,
    /// Show a splash screen while starting.
    pub splash: Option<bool>,
    /// Seconds to show the boot menu.
    pub timeout_seconds: Option<u16>,
    /// Extra kernel parameters.
    pub kernel_parameters: Option<Vec<String>>,
}

/// A bootloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Bootloader {
    /// Most compatible. Supports BIOS and an encrypted `/boot`.
    Grub,
    /// Simple and fast on UEFI with systemd.
    SystemdBoot,
    /// Small and modern. Good for dual-boot and btrfs snapshots.
    Limine,
    /// Graphical boot picker.
    Refind,
    /// Start the kernel directly from the firmware.
    EfiStub,
}

/// Firmware type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Firmware {
    /// UEFI.
    Uefi,
    /// BIOS, or UEFI in legacy mode.
    Bios,
}

/// How boot files are signed for Secure Boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SecureBoot {
    /// Don't set up Secure Boot.
    None,
    /// Your own keys, managed with sbctl.
    Sbctl,
    /// The distro's signed shim.
    Shim,
}

/// Language, time and keyboard.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Locale {
    /// System language, such as `en_US.UTF-8`.
    pub language: Option<String>,
    /// Time zone, such as `Europe/Lisbon`.
    pub timezone: Option<String>,
    /// Keyboard layout for the text console.
    pub console_keymap: Option<String>,
    /// Keyboard layouts for the desktop. The first one is the default.
    pub keyboard_layouts: Option<Vec<String>>,
    /// Input method, for languages such as Chinese, Japanese and Korean.
    pub input_method: Option<InputMethod>,
    /// Set the clock from the network.
    pub ntp: Option<bool>,
}

/// An input method.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputMethod {
    /// The framework to install.
    pub framework: Option<InputFramework>,
    /// Engines to install, such as `mozc`.
    pub engines: Option<Vec<CatalogId>>,
}

/// An input method framework.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum InputFramework {
    /// Fcitx 5.
    Fcitx5,
    /// `IBus`.
    Ibus,
}

/// System services.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Services {
    /// Install cloud-init, so each copy of an image can be set up on first start.
    pub cloud_init: Option<bool>,
    /// Services to turn on.
    pub enable: Option<Vec<ItemName>>,
    /// Services to turn off.
    pub disable: Option<Vec<ItemName>>,
}

/// System snapshots.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Snapshots {
    /// The tool that takes snapshots.
    pub tool: Option<SnapshotTool>,
    /// Add snapshots to the boot menu.
    pub boot_entries: Option<bool>,
}

/// A snapshot tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotTool {
    /// No snapshots.
    None,
    /// Snapper.
    Snapper,
    /// Timeshift.
    Timeshift,
}

/// Your own scripts and files, applied at the end of the install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PostInstall {
    /// Scripts to run as root on the new system. Needs `--allow-scripts`.
    pub scripts: Option<Vec<String>>,
    /// Files to copy to the new system.
    pub files: Option<Vec<FileCopy>>,
}

/// A file to copy to the new system.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileCopy {
    /// Path of the file to copy.
    pub source: String,
    /// Where to put it on the new system.
    pub destination: AbsolutePath,
    /// User who owns the file. `root` by default.
    pub owner: Option<UserName>,
    /// Permissions, such as `0644`.
    pub mode: Option<FileMode>,
}
