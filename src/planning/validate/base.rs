//! Distro, init system, kernel, bootloader and the computer itself.

use jiff::ToSpan;

use super::Checker;
use crate::{
    catalog::Catalog,
    config::{
        hardware::NetworkManager,
        software::PackageManager,
        storage::{HomeEncryption, UnlockMethod},
        system::{Bootloader, DistroName, Firmware, Init, Kernel, KernelBase, Libc, SecureBoot},
    },
    diagnostic::Diagnostic,
    resolve::{T2_KERNEL, jobs_in_memory, kernel_jobs},
};

/// The first kernel that can package itself for Arch, and compiles modules the way that all of its
/// packages expect.
const OLDEST_KERNEL: (u32, u32) = (6, 12);
const GIB: u64 = 1 << 30;

/// Returns the first 2 numbers of a version from kernel.org, such as `6.12.8`. `None` for anything
/// else, including release candidates, which aren't signed, and `7.3.0`, which is called `7.3` there.
fn released_version(version: &str) -> Option<(u32, u32)> {
    let is_number = |part: &str| {
        let has_digits = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        has_digits && (part == "0" || !part.starts_with('0'))
    };
    let parts: Vec<_> = version.split('.').collect();
    let has_zero_patch = parts.get(2) == Some(&"0");
    if !parts.iter().copied().all(is_number) || parts.len() > 3 || has_zero_patch {
        return None;
    }
    let mut numbers = parts.iter().map(|part| part.parse().ok());
    Some((numbers.next()??, numbers.next()??))
}

fn is_git_reference(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._/+-".contains(character))
}

/// Returns how many minutes 1 job takes to compile a kernel, on a recent processor.
fn compile_minutes(base: KernelBase) -> usize {
    match base {
        KernelBase::Localmodconfig | KernelBase::Defconfig => 80,
        KernelBase::Distro | KernelBase::File(_) => 560,
    }
}

/// Says roughly how long something takes.
fn duration(minutes: usize) -> String {
    if minutes < 100 {
        return format!("{} minutes", minutes.next_multiple_of(5));
    }
    format!("{} hours", minutes.saturating_add(30) / 60)
}

impl Checker<'_> {
    pub(super) fn distro(&mut self) {
        self.release();
        if self.distro == DistroName::Gentoo {
            return;
        }
        let musl = self.distro == DistroName::Alpine;
        let libc = self.config.system_libs.as_ref().and_then(|libs| libs.libc);
        let is_wrong = match libc {
            Some(Libc::Glibc) => musl,
            Some(Libc::Musl) => !musl,
            None => false,
        };
        if is_wrong {
            let libc = if musl { "musl" } else { "glibc" };
            self.report(
                Diagnostic::error(
                    "wrong_libc",
                    "system_libs.libc",
                    format!("{} always uses {libc}.", self.distro),
                )
                .fix(format!("Remove \"libc\", or set it to \"{libc}\".")),
            );
        }
    }

    fn release(&mut self) {
        const PATH: &str = "distro.release";
        let release = &self.resolved.target.release;
        let distro = self.distro;
        let Some(releases) = Catalog::get().releases(distro) else {
            if !release.is_empty() {
                self.report(
                    Diagnostic::error(
                        "unknown_release",
                        PATH,
                        format!(
                            "{distro} has no releases. It always installs the latest packages."
                        ),
                    )
                    .fix("Remove \"release\"."),
                );
            }
            return;
        };
        let supported: Vec<_> = releases
            .ends
            .iter()
            .filter(|&(_, &end)| end >= self.today)
            .map(|(name, _)| format!("\"{name}\""))
            .collect();
        let use_supported = format!("Use {}.", super::or(&supported));
        let Some(&end) = releases.ends.get(release) else {
            self.report(
                Diagnostic::error(
                    "unknown_release",
                    PATH,
                    format!("{distro} {release} isn't a release tuxsculpt can install."),
                )
                .fix(use_supported),
            );
            return;
        };
        if end < self.today {
            let message = format!("{distro} {release} stopped getting updates on {end}.");
            let is_allowed = self
                .config
                .distro
                .as_ref()
                .is_some_and(|distro| distro.allow_unsupported == Some(true));
            self.report(if is_allowed {
                Diagnostic::warning("release_ended", PATH, message).fix(use_supported)
            } else {
                Diagnostic::error("release_ended", PATH, message).fix(format!(
                    "{use_supported} To install it anyway, set \"allow_unsupported\" to true."
                ))
            });
            return;
        }
        if end < self.today.saturating_add(6.months()) {
            self.report(
                Diagnostic::warning(
                    "release_ends_soon",
                    PATH,
                    format!("{distro} {release} stops getting updates on {end}."),
                )
                .fix("Use a newer release, or plan to upgrade before then."),
            );
        }
    }

    pub(super) fn init(&mut self) {
        let init = self.resolved.init;
        if init == Init::Systemd {
            return;
        }
        let is_default =
            init == Init::Openrc && matches!(self.distro, DistroName::Alpine | DistroName::Gentoo);
        if !is_default {
            self.report(
                Diagnostic::warning(
                    "experimental",
                    "init",
                    format!("This init system is experimental on {}.", self.distro),
                )
                .fix("Expect some services to need manual setup, or remove \"init\" to use the default."),
            );
        }
        self.needs_systemd();
    }

    fn needs_systemd(&mut self) {
        let encryption = self.config.encryption.as_ref();
        let unlocks_with = |method| {
            encryption
                .and_then(|encryption| encryption.unlock.as_ref())
                .is_some_and(|methods| methods.contains(&method))
        };
        let network_manager = self
            .config
            .network
            .as_ref()
            .and_then(|network| network.manager);
        for (is_used, path, feature, instead) in [
            (
                self.resolved.loader == Bootloader::SystemdBoot,
                "boot.loader",
                "systemd-boot",
                "Use \"grub\" or \"limine\"",
            ),
            (
                unlocks_with(UnlockMethod::Tpm2) || unlocks_with(UnlockMethod::Fido2),
                "encryption.unlock",
                "Unlocking with TPM2 or FIDO2",
                "Use \"passphrase\" or \"keyfile\"",
            ),
            (
                encryption.and_then(|encryption| encryption.home)
                    == Some(HomeEncryption::SystemdHomed),
                "encryption.home",
                "systemd-homed",
                "Use \"fscrypt\"",
            ),
            (
                network_manager == Some(NetworkManager::SystemdNetworkd),
                "network.manager",
                "systemd-networkd",
                "Use \"networkmanager\"",
            ),
            (
                self.uses(PackageManager::Snap),
                "package_management.snap",
                "Snap",
                "Use \"flatpak\"",
            ),
            (
                network_manager == Some(NetworkManager::Iwd),
                "network.manager",
                "Setting up iwd",
                "Use \"networkmanager\"",
            ),
        ] {
            if is_used {
                self.report(
                    Diagnostic::error(
                        "needs_systemd",
                        path,
                        format!("{feature} only works with systemd."),
                    )
                    .fix(format!("{instead}, or set \"init\" to \"systemd\".")),
                );
            }
        }
    }

    pub(super) fn kernel(&mut self) {
        let Some(kernel) = &self.config.kernel else {
            return;
        };
        if !kernel.is_from_source() {
            let keeps_old_versions = self
                .resolved
                .selections
                .iter()
                .filter(|selection| selection.key.starts_with("kernel."))
                .filter_map(|selection| Catalog::get().entry(&selection.key))
                .any(|entry| entry.keeps_old_versions);
            if kernel.version.is_some() && !keeps_old_versions {
                self.report(
                    Diagnostic::error(
                        "version_not_kept",
                        "kernel.version",
                        "This kernel's repo only has the latest version, so a version can't be pinned.".to_owned(),
                    )
                    .fix("Remove \"version\", or set \"build\" to \"source\" to compile that version."),
                );
            }
            if keeps_old_versions {
                self.mainline_version(kernel.version.as_deref());
            }
            return;
        }
        self.require(
            kernel.version.is_some(),
            "kernel.version",
            "Compiling a kernel needs its version.",
            "Set \"version\", like \"7.3.11\".",
        );
        if kernel.fallback_kernel == Some(false) {
            self.report(
                Diagnostic::warning(
                    "no_fallback_kernel",
                    "kernel.fallback_kernel",
                    "If the compiled kernel doesn't start, the system won't either.".to_owned(),
                )
                .fix("Remove \"fallback_kernel\" to also install the distro's kernel."),
            );
        }
        self.kernel_source(kernel);
        self.kernel_config_base(kernel.base());
        self.kernel_cost(kernel);
    }

    /// Checks the version of a kernel that Ubuntu built for testing. There's no newest one to choose:
    /// many of them never built.
    fn mainline_version(&mut self, version: Option<&str>) {
        if version.and_then(released_version).is_some() {
            return;
        }
        let message = version.map_or_else(
            || "Ubuntu's test kernels need a version.".to_owned(),
            |version| format!("\"{version}\" isn't a released version of Linux."),
        );
        self.report(
            Diagnostic::error("invalid_version", "kernel.version", message).fix(
                "Set \"version\", like \"7.3.11\". https://kernel.ubuntu.com/mainline/ lists them.",
            ),
        );
    }

    /// Checks that there can be a kernel with this version where it comes from.
    fn kernel_source(&mut self, kernel: &Kernel) {
        if let Some(repository) = kernel.repository()
            && !repository.starts_with("https://")
        {
            let message = format!("Kernels can't be compiled from \"{repository}\".");
            self.report(
                Diagnostic::error("invalid_source", "kernel.from", message).fix(
                    "Use \"kernel.org\", or the address of a Git repository that starts with \"https://\".",
                ),
            );
        }
        let Some(version) = kernel.version.as_deref() else {
            return;
        };
        let problem = if kernel.repository().is_some() {
            (!is_git_reference(version)).then(|| {
                let message = format!("\"{version}\" isn't the name of a Git tag or branch.");
                (
                    message,
                    "Use a tag or a branch of the repository.".to_owned(),
                )
            })
        } else {
            let (major, minor) = OLDEST_KERNEL;
            released_version(version).is_none_or(|version| version < OLDEST_KERNEL).then(|| {
                let message = format!("tuxsculpt can't compile Linux {version}.");
                let fix = format!(
                    "Use a release from {major}.{minor} on, like \"7.3.11\". https://www.kernel.org lists them."
                );
                (message, fix)
            })
        };
        if let Some((message, fix)) = problem {
            let problem = Diagnostic::error("invalid_version", "kernel.version", message);
            self.report(problem.fix(fix));
        }
    }

    fn kernel_config_base(&mut self, base: KernelBase) {
        const PATH: &str = "kernel.config.base";
        match base {
            KernelBase::Localmodconfig
                if self.resolved.hardware.is_none() || self.resolved.is_image() =>
            {
                self.report(
                    Diagnostic::error(
                        "needs_this_computer",
                        PATH,
                        "\"localmodconfig\" only includes drivers this computer uses, and the config is for another one.".to_owned(),
                    )
                    .fix("Use \"distro\", or run tuxsculpt on the computer you're installing."),
                );
            }
            KernelBase::Localmodconfig => self.report(
                Diagnostic::warning(
                    "only_drivers_in_use",
                    PATH,
                    "The compiled kernel only has drivers for what's connected while it's compiled. Other devices may not work with it.".to_owned(),
                )
                .fix("Connect everything you use first, or use \"distro\" to include every driver."),
            ),
            KernelBase::File(path) if !path.contains(['/', '\\']) => self.report(
                Diagnostic::error(
                    "unknown_id",
                    PATH,
                    format!("\"{path}\" isn't a kernel configuration."),
                )
                .fix("Use \"distro\", \"defconfig\", \"localmodconfig\", or a path like \"./my.config\"."),
            ),
            KernelBase::Distro | KernelBase::Defconfig | KernelBase::File(_) => {}
        }
    }

    /// Says how long compiling a kernel takes, and what it needs.
    fn kernel_cost(&mut self, kernel: &Kernel) {
        let base = kernel.base();
        let hardware = self.resolved.hardware.as_ref();
        let jobs = hardware
            .map(|hardware| kernel_jobs(kernel, hardware.cpu.threads, hardware.memory_bytes));
        let time = hardware.zip(jobs).map_or_default(|(hardware, jobs)| {
            // More jobs than threads don't make it faster.
            let at_once = jobs.min(hardware.cpu.threads).max(1);
            let minutes = compile_minutes(base).div_ceil(at_once);
            format!(", and takes about {} on this computer", duration(minutes))
        });
        let gigabytes = base.build_gigabytes();
        let message = format!("Compiling the kernel needs {gigabytes} GB of free space{time}.");
        self.report(Diagnostic::warning(
            "compiles_kernel",
            "kernel.build",
            message,
        ));

        let memory = hardware.and_then(|hardware| hardware.memory_bytes);
        let Some((jobs, memory)) = jobs.zip(memory) else {
            return;
        };
        let fitting = jobs_in_memory(memory);
        if jobs > fitting {
            let message = format!(
                "Compiling with {jobs} jobs can take more memory than this computer has, and then it fails."
            );
            let problem = Diagnostic::warning("little_memory", "kernel.jobs", message);
            self.report(problem.fix(format!("Set \"jobs\" to {fitting} or less.")));
        }
    }

    pub(super) fn boot(&mut self) {
        let loader = self.resolved.loader;
        let is_bios = self.resolved.target.firmware == Firmware::Bios;
        let secure_boot = self
            .resolved
            .secure_boot()
            .filter(|&secure_boot| secure_boot != SecureBoot::None);
        let needs_uefi = matches!(
            loader,
            Bootloader::SystemdBoot | Bootloader::Refind | Bootloader::EfiStub
        );
        if is_bios && needs_uefi {
            self.report(
                Diagnostic::error(
                    "needs_uefi",
                    "boot.loader",
                    "This bootloader needs UEFI, and the computer uses BIOS.".to_owned(),
                )
                .fix("Use \"grub\" or \"limine\"."),
            );
        }
        if is_bios && secure_boot.is_some() {
            self.report(
                Diagnostic::error(
                    "needs_uefi",
                    "boot.secure_boot",
                    "Secure Boot needs UEFI, and the computer uses BIOS.".to_owned(),
                )
                .fix("Remove \"secure_boot\"."),
            );
        }
        if secure_boot == Some(SecureBoot::Shim) && loader != Bootloader::Grub {
            self.report(
                Diagnostic::error(
                    "shim_needs_grub",
                    "boot.secure_boot",
                    "The distro's signed startup files only work with GRUB.".to_owned(),
                )
                .fix("Set \"loader\" to \"grub\", or \"secure_boot\" to \"sbctl\"."),
            );
        }
        if secure_boot == Some(SecureBoot::Shim)
            && let Some(unsigned) = self.resolved.unsigned()
        {
            self.report(
                Diagnostic::error(
                    "not_signed",
                    &unsigned.field,
                    format!(
                        "{} isn't signed by {}, so Secure Boot would block it.",
                        unsigned.name, self.distro
                    ),
                )
                .fix("Choose something else, or set \"boot.secure_boot\" to \"none\" and turn off Secure Boot in the computer's firmware settings."),
            );
        }
        self.encrypted_boot();
        self.snapshot_entries();
    }

    fn encrypted_boot(&mut self) {
        const PATH: &str = "encryption.encrypted_boot";
        let is_encrypted = self.config.encryption.as_ref().is_some_and(|encryption| {
            encryption.luks == Some(true) && encryption.encrypted_boot == Some(true)
        });
        if !is_encrypted {
            return;
        }
        self.report(if self.resolved.loader == Bootloader::Grub {
            Diagnostic::warning(
                "slow_unlock",
                PATH,
                "GRUB can take up to a minute to unlock an encrypted /boot.".to_owned(),
            )
            .fix("Remove \"encrypted_boot\" to start faster. The rest of the disk stays encrypted.")
        } else {
            Diagnostic::error(
                "boot_cannot_be_encrypted",
                PATH,
                "Only GRUB can read an encrypted /boot.".to_owned(),
            )
            .fix("Set \"boot.loader\" to \"grub\", or remove \"encrypted_boot\".")
        });
    }

    fn snapshot_entries(&mut self) {
        let wants_entries = self
            .config
            .snapshots
            .as_ref()
            .is_some_and(|snapshots| snapshots.boot_entries == Some(true));
        // grub-btrfs and limine-snapper-sync are only packaged on Arch.
        let is_supported = self.distro == DistroName::Arch
            && matches!(self.resolved.loader, Bootloader::Grub | Bootloader::Limine);
        if wants_entries && !is_supported {
            self.report(
                Diagnostic::error(
                    "no_snapshot_entries",
                    "snapshots.boot_entries",
                    "Snapshots can only be added to the boot menu on Arch, with GRUB or Limine.".to_owned(),
                )
                .fix("Remove \"boot_entries\". You can still restore snapshots from the running system."),
            );
        }
    }

    /// Checks the processor, memory and model.
    pub(super) fn computer(&mut self) {
        let Some(hardware) = &self.resolved.hardware else {
            return;
        };
        if hardware.is_apple_silicon() {
            if self.distro != DistroName::Fedora {
                self.report(
                    Diagnostic::error(
                        "needs_fedora",
                        "distro.name",
                        "Macs with Apple's own processor only work with Fedora Asahi Remix."
                            .to_owned(),
                    )
                    .fix("Set it to \"fedora\"."),
                );
            }
        } else if hardware.cpu.architecture != "x86_64" {
            self.report(
                Diagnostic::general(
                    "unsupported_computer",
                    format!(
                        "tuxsculpt can't install on {} computers yet.",
                        hardware.cpu.architecture
                    ),
                )
                .fix("Use a computer with an Intel or AMD processor."),
            );
        }
        if hardware.apple_t2 && matches!(self.distro, DistroName::Alpine | DistroName::Gentoo) {
            self.report(
                Diagnostic::error(
                    "no_t2_support",
                    "distro.name",
                    format!("{} has no kernel for Macs with a T2 chip, so the keyboard and trackpad wouldn't work.", self.distro),
                )
                .fix("Use \"arch\", \"debian\", \"ubuntu\", or \"fedora\"."),
            );
        } else if hardware.apple_t2 && !self.resolved.is_t2() {
            let kernel = self.config.kernel.as_ref();
            let compiles = kernel.is_some_and(Kernel::is_from_source);
            let field = if compiles {
                "kernel.build"
            } else {
                "kernel.source"
            };
            self.report(
                Diagnostic::error(
                    "needs_t2_kernel",
                    field,
                    "This Mac has a T2 chip, so the keyboard and trackpad only work with t2linux's kernel.".to_owned(),
                )
                .fix(format!("Remove \"{field}\", or set \"kernel.source\" to \"{T2_KERNEL}\".")),
            );
        }
        let (needed, what) = if self.distro == DistroName::Gentoo {
            // With 2, large programs in Rust don't compile.
            (4, "Compiling packages for Gentoo")
        } else if self.has_desktop() {
            (4, "A desktop")
        } else {
            (2, "A server")
        };
        // Firmware and graphics keep some memory for themselves, so 1/8 less still counts.
        let is_low = hardware
            .memory_bytes
            .is_some_and(|bytes| bytes < needed * GIB / 8 * 7);
        if is_low {
            self.report(Diagnostic {
                path: None,
                ..Diagnostic::warning(
                    "low_memory",
                    "",
                    format!("{what} needs {needed} GB of memory, and this computer has less."),
                )
                .fix("The install may fail. Use a smaller setup or another computer.")
            });
        }
    }

    pub(super) fn has_desktop(&self) -> bool {
        self.config
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.environments.as_ref())
            .is_some_and(|environments| !environments.is_empty())
    }
}
