//! Turns a config into concrete choices: defaults filled in, catalog entries looked up, and a
//! driver for each GPU. Validation and planning both start from this.

mod apple;
mod defaults;
mod graphics;
mod secure_boot;
mod selection;

use serde::Serialize;

use crate::{
    catalog::{Availability, Catalog, Entry, Source, Target},
    config::{
        Config,
        desktop::DesktopEnvironment,
        hardware::NetworkManager,
        security::TorLevel,
        software::DevEnv,
        storage::{Filesystem, OtherSystem, SwapKind},
        system::{Bootloader, DistroName, Init, Kernel, Libc, SecureBoot},
        text::Size,
    },
    detect::Hardware,
};

pub(crate) use self::apple::{T2_KERNEL, keeps_macos};
pub use self::graphics::{CURRENT_NVIDIA_BRANCH, GraphicsDriver, NvidiaGeneration};
pub(crate) use self::secure_boot::Unsigned;
pub use self::selection::Selection;

const GIB: u64 = 1 << 30;
/// Gentoo's package for the settings of Qt apps, which can't be installed next to Plasma's.
const REFUSED_BY_PLASMA: &str = "gui-apps/qt6ct";
/// What connects a system without a network manager in the config.
pub(crate) const DEFAULT_NETWORK: &str = "network.default";
/// Swap never needs more than this unless memory is saved to it.
const MAX_SWAP_GIB: u64 = 8;
const UNKNOWN_MEMORY_SWAP_GIB: u64 = 4;
/// The size of a swap file when the config doesn't say.
pub(crate) const DEFAULT_SWAP_FILE_GIB: u64 = 4;

/// The entry of Ollama, whose service depends on the distro.
const OLLAMA: &str = "apps.catalog.ollama";

/// Returns how many jobs compile a kernel at once: what the config says, or as many as the computer
/// can do.
pub(crate) fn kernel_jobs(kernel: &Kernel, threads: usize, memory_bytes: Option<u64>) -> usize {
    let threads = threads.max(1);
    let possible = memory_bytes.map_or(threads, |memory| threads.min(jobs_in_memory(memory)));
    kernel.jobs.map_or(possible, |jobs| jobs.get().into())
}

/// Returns how many jobs fit in memory. A compiler can take 1 GiB.
pub(crate) fn jobs_in_memory(memory_bytes: u64) -> usize {
    // Firmware and graphics take a part of what's built in.
    let gibibytes = memory_bytes.div_ceil(GIB).max(1);
    usize::try_from(gibibytes).unwrap_or(usize::MAX)
}

/// A service without an app for the distro, which a menu entry opens in the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WebApp {
    /// Its ID in the catalog.
    pub(crate) id: &'static str,
    /// Its name.
    pub(crate) name: &'static str,
    /// What it is.
    pub(crate) summary: &'static str,
    /// Its address.
    pub(crate) url: String,
}

/// A config with every choice made.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// The config with defaults filled in.
    pub config: Config,
    /// The computer it's installed on. `None` for disk images, and when the target disk isn't in
    /// this computer, because the config is then for another one.
    pub hardware: Option<Hardware>,
    /// The distro and release.
    pub target: Target,
    /// The init system.
    pub init: Init,
    /// The bootloader.
    pub loader: Bootloader,
    /// The root filesystem.
    pub filesystem: Filesystem,
    /// Everything to install from the catalog, including what other choices need.
    pub selections: Vec<Selection>,
    /// The driver for each GPU.
    pub graphics: Vec<GraphicsDriver>,
}

impl Resolved {
    /// Returns the chosen apps that open in the browser.
    pub(crate) fn web_apps(&self) -> Vec<WebApp> {
        let mut found = Vec::new();
        for selection in &self.selections {
            let Some((path, entry)) = Catalog::get().entry_with_path(&selection.key) else {
                continue;
            };
            let Availability::Available(sources) = self.availability(selection, entry) else {
                continue;
            };
            let id = path.rsplit('.').next().unwrap_or(path);
            found.extend(sources.into_iter().filter_map(|source| match source {
                Source::Web(url) => Some(WebApp {
                    id,
                    name: entry.name.as_deref().unwrap_or(id),
                    summary: entry.summary.as_deref().unwrap_or_default(),
                    url,
                }),
                _ => None,
            }));
        }
        found
    }

    /// Returns whether Ollama is chosen on a distro whose package, or release, has no service.
    pub(crate) fn needs_ollama_service(&self) -> bool {
        let has_none = matches!(
            self.target.distro,
            DistroName::Debian | DistroName::Ubuntu | DistroName::Fedora
        );
        has_none && self.init == Init::Systemd && self.has(OLLAMA)
    }

    /// Returns whether a desktop reads the font of terminals from dconf instead of fontconfig.
    pub(crate) fn has_font_in_dconf(&self) -> bool {
        const READ_DCONF: [DesktopEnvironment; 3] = [
            DesktopEnvironment::Gnome,
            DesktopEnvironment::Cinnamon,
            DesktopEnvironment::Budgie,
        ];
        let fonts = self.config.fonts.as_ref();
        let desktop = self.config.desktop.as_ref();
        let mut environments = desktop
            .and_then(|desktop| desktop.environments.as_ref())
            .into_iter()
            .flatten();
        fonts.is_some_and(|fonts| fonts.monospace.is_some())
            && environments.any(|environment| READ_DCONF.contains(environment))
    }

    /// Returns whether the target is a disk image instead of a disk.
    #[must_use]
    pub fn is_image(&self) -> bool {
        is_image(&self.config)
    }

    /// Returns whether the new system doesn't start on what runs the install: a disk image can start on
    /// any computer, and WSL is a virtual machine. So nothing may be guessed from the running system.
    #[must_use]
    pub fn starts_elsewhere(&self) -> bool {
        let host = self.hardware.as_ref().and_then(|hardware| hardware.host);
        self.is_image() || host.is_some()
    }

    /// Returns whether it's for a Mac with a T2 chip.
    #[must_use]
    pub fn is_t2(&self) -> bool {
        apple::is_t2(&self.config)
    }

    /// Returns whether it's for a Mac with Apple's own processor, where Asahi's installer sets up the
    /// disk and what starts the system.
    #[must_use]
    pub fn is_apple_silicon(&self) -> bool {
        self.target.is_apple_silicon
    }

    /// Returns whether macOS stays on the disk that Linux goes on.
    #[must_use]
    pub fn shares_disk_with_macos(&self) -> bool {
        let dual_boot = self.config.dual_boot.as_ref();
        dual_boot.is_some_and(|dual_boot| dual_boot.system == Some(OtherSystem::Macos))
    }

    /// Returns how much smaller the other system's partition gets. Only macOS can shrink its own.
    #[must_use]
    pub fn space_from_other_system(&self) -> Option<&Size> {
        let dual_boot = self.config.dual_boot.as_ref()?;
        let size = dual_boot.linux_size.as_ref()?;
        (!self.shares_disk_with_macos()).then_some(size)
    }

    /// Returns how the system starts with Secure Boot on. `None` when it doesn't, or when the config
    /// doesn't say.
    #[must_use]
    pub fn secure_boot(&self) -> Option<SecureBoot> {
        self.config.boot.as_ref()?.secure_boot
    }

    /// Returns the first part of the system that the distro didn't sign, so Secure Boot blocks it.
    pub(crate) fn unsigned(&self) -> Option<Unsigned> {
        secure_boot::unsigned(&self.config, self.target.distro, &self.graphics)
    }

    /// Returns how much of the disk swap takes. `None` when it isn't on the disk.
    #[must_use]
    pub fn swap_size(&self) -> Option<Size> {
        let swap = self.config.disk.as_ref()?.swap.as_ref()?;
        let default = match swap.kind? {
            SwapKind::Partition => self.swap_partition_gib(),
            SwapKind::File => DEFAULT_SWAP_FILE_GIB,
            SwapKind::None | SwapKind::Zram => return None,
        };
        Some(swap.size.clone().unwrap_or_else(|| Size::from_gib(default)))
    }

    /// Returns the size of a swap partition when the config doesn't say.
    fn swap_partition_gib(&self) -> u64 {
        let memory = self
            .hardware
            .as_ref()
            .and_then(|hardware| hardware.memory_bytes)
            .map(|bytes| bytes.div_ceil(GIB));
        let hibernates = self
            .config
            .encryption
            .as_ref()
            .is_some_and(|encryption| encryption.hibernation == Some(true));
        match memory {
            Some(memory) if hibernates => memory,
            Some(memory) => memory.min(MAX_SWAP_GIB),
            None => UNKNOWN_MEMORY_SWAP_GIB,
        }
    }

    /// Returns the kernel's settings when it's compiled during the install.
    pub(crate) fn compiled_kernel(&self) -> Option<&Kernel> {
        let kernel = self.config.kernel.as_ref();
        kernel.filter(|kernel| kernel.is_from_source())
    }

    /// Returns whether a catalog entry was chosen.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.selections.iter().any(|selection| selection.key == key)
    }

    /// Returns how much traffic goes through Tor.
    #[must_use]
    pub fn tor_level(&self) -> TorLevel {
        let privacy = self.config.privacy.as_ref();
        privacy
            .and_then(|privacy| privacy.tor)
            .unwrap_or(TorLevel::None)
    }

    /// Returns whether systemd-resolved looks up names. Ubuntu and Fedora always use it.
    #[must_use]
    pub fn uses_systemd_resolved(&self) -> bool {
        let network = self.config.network.as_ref();
        let manager = network.and_then(|network| network.manager);
        manager == Some(NetworkManager::SystemdNetworkd)
            || matches!(self.target.distro, DistroName::Ubuntu | DistroName::Fedora)
    }

    /// Returns where a selection is installed from, or why it isn't available.
    #[must_use]
    pub fn availability(&self, selection: &Selection, entry: &Entry) -> Availability {
        let route = selection::route(&self.config, selection);
        match entry.availability_by(&self.target, route) {
            Availability::Available(mut sources) if self.has_plasma_on_gentoo() => {
                sources.retain(
                    |source| !matches!(source, Source::Package(name) if name == REFUSED_BY_PLASMA),
                );
                Availability::Available(sources)
            }
            availability => availability,
        }
    }

    /// Plasma sets the colors of Qt apps itself.
    fn has_plasma_on_gentoo(&self) -> bool {
        let desktop = self.config.desktop.as_ref();
        let environments = desktop.and_then(|desktop| desktop.environments.as_ref());
        self.target.distro == DistroName::Gentoo
            && environments.is_some_and(|all| all.contains(&DesktopEnvironment::Kde))
    }

    /// Returns the version of its language that a language server needs, when the config asks for an
    /// older one.
    #[must_use]
    pub fn needed_version(&self, key: &str) -> Option<u32> {
        selection::needed_version(&self.config, key)
    }

    /// Returns the environment that a catalog entry belongs to, when the config has it.
    #[must_use]
    pub fn dev_env(&self, key: &str) -> Option<&DevEnv> {
        selection::dev_env(&self.config, key)
    }

    /// Returns whether the config allows a community repo.
    #[must_use]
    pub fn allows_repo(&self, id: &str) -> bool {
        self.config.allows_repo(id)
    }

    /// Returns whether `kernel-install` copies each kernel to the FAT partition that systemd-boot and
    /// Limine read. The kernels of Arch and Alpine are already there, because it's their `/boot`.
    #[must_use]
    pub fn uses_kernel_install(&self) -> bool {
        matches!(
            self.loader,
            Bootloader::SystemdBoot | Bootloader::Limine | Bootloader::Refind
        ) && !matches!(self.target.distro, DistroName::Arch | DistroName::Alpine)
    }

    /// Returns whether Gentoo builds every package with extra protection.
    pub(crate) fn is_hardened(&self) -> bool {
        let gentoo = self.config.gentoo.as_ref();
        gentoo.is_some_and(|gentoo| gentoo.hardened == Some(true))
    }

    /// Returns the name of the Gentoo profile that fits the config, which decides what packages
    /// can do.
    pub(crate) fn gentoo_profile(&self) -> String {
        let desktop = self.config.desktop.as_ref();
        let environments = desktop.and_then(|desktop| desktop.environments.as_deref());
        let environments = environments.unwrap_or_default();
        let has = |environment| environments.contains(&environment);
        let kind = if environments.is_empty() {
            ""
        } else if has(DesktopEnvironment::Kde) {
            "/desktop/plasma"
        } else if has(DesktopEnvironment::Gnome) {
            "/desktop/gnome"
        } else {
            "/desktop"
        };
        let parts = [
            (self.target.is_musl, "/musl"),
            (true, kind),
            (self.is_hardened(), "/hardened"),
            (self.init == Init::Systemd, "/systemd"),
        ];
        let parts = parts.into_iter().filter(|(is_chosen, _)| *is_chosen);
        let parts: String = parts.map(|(_, part)| part).collect();
        format!("default/linux/amd64/23.0{parts}")
    }
}

/// Makes every choice a config leaves open. Returns `None` when it doesn't name a distro, because
/// everything depends on that.
#[must_use]
pub fn resolve(config: &Config, hardware: Option<&Hardware>) -> Option<Resolved> {
    let distro = config.distro.as_ref()?.name?;
    let hardware = hardware
        .filter(|hardware| is_for(config, hardware))
        .cloned();
    let mut defaults = defaults::fill_in(config, distro, hardware.as_ref());
    let graphics = graphics::drivers(&defaults.config, distro, hardware.as_ref());
    // Last, because it depends on the other choices.
    let secure_boot = secure_boot::default(
        &defaults.config,
        (distro, defaults.loader, defaults.firmware),
        &graphics,
        hardware.as_ref(),
    );
    let boot = defaults.config.boot.get_or_insert_default();
    boot.secure_boot = boot.secure_boot.or(secure_boot);
    let target = Target {
        distro,
        release: defaults.release,
        nvidia_branch: graphics
            .iter()
            .find(|driver| driver.is_nvidia())
            .map_or(CURRENT_NVIDIA_BRANCH, |driver| driver.branch.as_str())
            .to_owned(),
        firmware: defaults.firmware,
        x86_level: hardware
            .as_ref()
            .and_then(|hardware| hardware.cpu.x86_level),
        is_apple_silicon: hardware.as_ref().is_some_and(Hardware::is_apple_silicon),
        init: defaults.init,
        is_musl: is_musl(&defaults.config, distro),
    };
    Some(Resolved {
        selections: selection::select(&defaults.config, &target, &graphics, hardware.as_ref()),
        config: defaults.config,
        hardware,
        target,
        init: defaults.init,
        loader: defaults.loader,
        filesystem: defaults.filesystem,
        graphics,
    })
}

/// Returns whether the system's C library is musl. Only Gentoo has a choice.
fn is_musl(config: &Config, distro: DistroName) -> bool {
    let libc = config.system_libs.as_ref().and_then(|libs| libs.libc);
    distro == DistroName::Alpine || (distro == DistroName::Gentoo && libc == Some(Libc::Musl))
}

fn is_image(config: &Config) -> bool {
    target_disk(config) == Some("image")
}

fn target_disk(config: &Config) -> Option<&str> {
    Some(config.disk.as_ref()?.target.as_ref()?.as_str())
}

/// Returns whether the config's target disk is in this computer.
fn is_for(config: &Config, hardware: &Hardware) -> bool {
    target_disk(config).is_some_and(|path| hardware.disk(path).is_some())
}
