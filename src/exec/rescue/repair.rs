//! Repairs an installed system from outside, with its own programs.

use std::path::Path;

use super::check;
use crate::{
    config::{Config, system::DistroName},
    exec::{
        Failure,
        command::{Runner, run_with_retries},
        journal::Layout,
        rescue::fstab::Entry,
        succeeded,
        target::{Installer, boot, chroot::Chroot, graphics::boot_kernels},
    },
};

/// Where `tuxsculpt` is copied to on the system it repairs, which may have another version or none.
const OWN_COPY: &str = "/var/lib/tuxsculpt/rescue";
const CHANGED_CONFIG: &str = "/var/lib/tuxsculpt/rescue.json";

/// Gives the copy an empty work folder that only it sees. `arch-chroot` shares `/run`, where this
/// `tuxsculpt` has its lock, journal and log.
const OWN_FOLDER: &str = "mount -t tmpfs tmpfs /run/tuxsculpt && exec \"$@\"";

/// What `tuxsculpt` is asked to do on the system it repairs.
pub(crate) const UNDO: [&str; 2] = ["undo", "--yes"];
pub(crate) const APPLY: [&str; 7] = [
    "apply",
    "--mode",
    "manage",
    "--config",
    CHANGED_CONFIG,
    "--yes",
    "--allow-risky-changes",
];
/// Does the same on a system that an older `tuxsculpt` changed last, where [`APPLY`] is refused.
pub(crate) const MIGRATE: [&str; 5] = [
    "migrate",
    "--config",
    CHANGED_CONFIG,
    "--yes",
    "--allow-risky-changes",
];
/// What to change with [`APPLY`] or [`MIGRATE`] to replace NVIDIA's driver.
pub(crate) const OPEN_SOURCE_GRAPHICS: [&str; 4] = [
    // The driver may have been chosen for each card.
    "--set",
    "graphics.gpus=null",
    "--set",
    "graphics.policy=open-source",
];

/// Runs the copy of `tuxsculpt` on the system.
fn run_own_copy(chroot: Chroot, args: &[&str]) -> Result<(), Failure> {
    // Alpine's `unshare` only has the short option.
    let own = ["-m", "sh", "-c", OWN_FOLDER, "sh", OWN_COPY];
    let args = own.into_iter().chain(args.iter().copied());
    chroot.run("unshare", args).map(|_| ())
}

/// A mounted system that's being repaired.
pub(super) struct Repair<'a> {
    pub(super) runner: &'a dyn Runner,
    pub(super) root: &'a Path,
    pub(super) distro: DistroName,
    /// Every disk that the system starts from.
    pub(super) disks: Vec<&'a str>,
    pub(super) fstab: &'a [Entry],
    /// Whether this computer has a T2 chip, which can crash when Linux changes what the firmware
    /// remembers.
    pub(super) has_t2: bool,
}

impl Repair<'_> {
    fn chroot(&self) -> Chroot<'_> {
        Chroot {
            runner: self.runner,
        }
    }

    fn has(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    /// Builds the initramfs of every kernel again.
    pub(super) fn initramfs(&self) -> Result<(), Failure> {
        let chroot = self.chroot();
        match self.distro {
            DistroName::Arch => chroot.run("mkinitcpio", ["--allpresets"]).map(|_| ()),
            DistroName::Debian | DistroName::Ubuntu => {
                for kernel in boot_kernels(chroot)? {
                    let file = format!("/boot/initrd.img-{kernel}");
                    // "-u" skips a kernel whose initramfs is gone. Otherwise it's better, because
                    // it keeps the old one until the new one is ready.
                    let exists = self.has(file.trim_start_matches('/'));
                    let action = if exists { "-u" } else { "-c" };
                    chroot.run("update-initramfs", [action, "-k", &kernel])?;
                    self.copy_kernel(&kernel, &format!("/boot/vmlinuz-{kernel}"), Some(&file))?;
                }
                Ok(())
            }
            DistroName::Fedora | DistroName::Gentoo => {
                for kernel in boot::fedora_kernels(chroot)? {
                    let file = format!("/usr/lib/modules/{kernel}/vmlinuz");
                    if self.uses_kernel_install() {
                        self.copy_kernel(&kernel, &file, None)?;
                        continue;
                    }
                    let initramfs = format!("/boot/initramfs-{kernel}.img");
                    chroot.run("dracut", ["--force", &initramfs, &kernel])?;
                }
                Ok(())
            }
            DistroName::Alpine => boot::alpine_initramfs(chroot),
        }
    }

    /// Returns whether kernels are copied to the EFI partition, as systemd-boot needs.
    fn uses_kernel_install(&self) -> bool {
        self.has("etc/kernel/entry-token") || self.has("etc/kernel/install.conf")
    }

    fn copy_kernel(
        &self,
        version: &str,
        kernel: &str,
        initramfs: Option<&str>,
    ) -> Result<(), Failure> {
        if !self.uses_kernel_install() {
            return Ok(());
        }
        let args = ["add", version, kernel].into_iter().chain(initramfs);
        self.chroot().run("kernel-install", args).map(|_| ())
    }

    /// Installs the bootloader that the system already uses again, and writes its menu.
    pub(super) fn bootloader(&self) -> Result<(), Failure> {
        let chroot = self.chroot();
        let esp = check::esp(self.root, self.fstab);
        if !self.has("etc/default/grub") {
            let esp = esp.filter(|esp| {
                let folder = self.root.join(esp.trim_start_matches('/'));
                // Every system with systemd has "bootctl", also the ones with another bootloader.
                folder.join("loader").is_dir() || self.uses_kernel_install()
            });
            let Some(esp) = esp else {
                return Err(Failure::problem(
                    "unknown_bootloader",
                    "This system's bootloader isn't GRUB or systemd-boot.".to_owned(),
                ));
            };
            let esp = format!("--esp-path={esp}");
            let no_variables = self.has_t2.then_some("--no-variables");
            let args = no_variables.into_iter().chain([esp.as_str(), "install"]);
            return chroot.run("bootctl", args).map(|_| ());
        }
        if self.distro == DistroName::Fedora {
            return self.fedora_grub(esp.is_some());
        }
        match esp {
            None => {
                for disk in &self.disks {
                    chroot.run("grub-install", ["--target=i386-pc", "--", disk])?;
                }
            }
            Some(esp) => {
                let folder = format!("--efi-directory={esp}");
                let args = ["--target=x86_64-efi", &folder];
                let no_nvram = self.has_t2.then_some("--no-nvram");
                chroot.run("grub-install", args.into_iter().chain(no_nvram))?;
                let fallback = format!("{esp}/EFI/BOOT/BOOTX64.EFI");
                // Starts the system when the firmware forgets its entry. Another system's is kept.
                // macOS doesn't use it, and it's the only way to start Linux with a T2 chip.
                if self.has_t2 || !succeeded(chroot.run("test", ["-e", &fallback]))? {
                    let removable = ["--removable", "--no-nvram"];
                    chroot.run("grub-install", args.into_iter().chain(removable))?;
                }
            }
        }
        chroot
            .run("grub-mkconfig", ["--output=/boot/grub/grub.cfg"])
            .map(|_| ())
    }

    /// Fedora's packages have the signed files that start it, so installing them again brings them
    /// back. `grub2-install` would write one that Secure Boot blocks.
    fn fedora_grub(&self, is_uefi: bool) -> Result<(), Failure> {
        let chroot = self.chroot();
        if is_uefi {
            restore_fedora_files(chroot)?;
        } else {
            for disk in &self.disks {
                chroot.run("grub2-install", ["--target=i386-pc", "--", disk])?;
            }
        }
        chroot
            .run("grub2-mkconfig", ["--output=/boot/grub2/grub.cfg"])
            .map(|_| ())
    }

    /// Installs the bootloader the way the install did, with the settings that `tuxsculpt` knows.
    /// In a dual-boot, the other system's bootloader stays in the fallback slot.
    pub(super) fn known_bootloader(
        &self,
        installer: &mut Installer,
        layout: &Layout,
    ) -> Result<(), Failure> {
        installer.use_running(layout)?;
        installer.keep_fallback()?;
        let result = self.reinstall_known(installer);
        // Also after a failure, because the slot may have been taken already.
        result.and(installer.restore_fallback())
    }

    fn reinstall_known(&self, installer: &Installer) -> Result<(), Failure> {
        if self.distro == DistroName::Fedora
            && self.has("etc/default/grub")
            && check::esp(self.root, self.fstab).is_some()
        {
            restore_fedora_files(self.chroot())?;
        }
        installer.install_bootloader()
    }

    /// Goes back to before the last change.
    pub(super) fn undo(&self) -> Result<(), Failure> {
        self.with_own_copy(|chroot| run_own_copy(chroot, &UNDO))
    }

    /// Changes the system to what `config` describes, with `changes` to it.
    pub(super) fn apply(
        &self,
        config: &Config,
        changes: &[&str],
        is_outdated: bool,
    ) -> Result<(), Failure> {
        let command = if is_outdated { &MIGRATE[..] } else { &APPLY };
        let config = serde_json::to_vec(config).map_err(|error| {
            let message = format!("Couldn't write the changed config: {error}.");
            Failure::problem("rescue_failed", message)
        })?;
        self.with_own_copy(|chroot| {
            chroot.run_with_input(
                "install",
                ["-m", "0600", "/dev/stdin", CHANGED_CONFIG],
                config,
            )?;
            let applied = run_own_copy(chroot, &[command, changes].concat());
            let remove = Chroot::command("rm", ["--force", "--", CHANGED_CONFIG]);
            applied.and(self.runner.run(&remove.must_finish()).map(|_| ()))
        })
    }

    /// Runs `work` while a copy of this program is on the system.
    fn with_own_copy(
        &self,
        work: impl FnOnce(Chroot) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let chroot = self.chroot();
        let copied = std::env::current_exe().and_then(std::fs::read);
        let program = copied.map_err(|error| {
            let message = format!("Couldn't copy tuxsculpt to the system: {error}.");
            Failure::problem("rescue_failed", message)
        })?;
        chroot.run_with_input("install", ["-m", "0700", "/dev/stdin", OWN_COPY], program)?;
        let result = work(chroot);
        let remove = Chroot::command("rm", ["--force", "--", OWN_COPY]);
        self.runner.run(&remove.must_finish())?;
        result
    }
}

/// Installs the packages with Fedora's signed startup files again.
fn restore_fedora_files(chroot: Chroot) -> Result<(), Failure> {
    let packages = ["shim-x64", "grub2-efi-x64", "grub2-common"];
    let args = ["reinstall", "--assumeyes", "--"]
        .into_iter()
        .chain(packages);
    run_with_retries(chroot.runner, &Chroot::command("dnf", args).must_finish()).map(|_| ())
}
