//! Bootloaders.

use std::fmt::Write as _;

use super::system::Chroot;
use crate::{
    config::system::{Bootloader, Firmware},
    exec::Failure,
    resolve::Resolved,
};

/// What the bootloader has to know about the disk.
pub(in crate::exec) struct Startup<'a> {
    pub(in crate::exec) disk: &'a str,
    /// The ID of the root filesystem.
    pub(in crate::exec) root_id: &'a str,
    /// The ID of the encrypted partition the root filesystem is in.
    pub(in crate::exec) luks_id: Option<&'a str>,
    /// The btrfs subvolume with the root folder.
    pub(in crate::exec) subvolume: Option<&'a str>,
    /// Whether this computer's firmware can remember the new system. Not for a disk image, which
    /// starts elsewhere.
    pub(in crate::exec) has_firmware_access: bool,
}

/// Builds the initramfs, then installs the bootloader.
pub(in crate::exec) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    // The kernel package did this too, but ignored failures.
    chroot.run("mkinitcpio", ["--allpresets"])?;
    match resolved.loader {
        Bootloader::SystemdBoot => systemd_boot(chroot, resolved, startup),
        // Others are refused before anything is changed.
        _ => grub(chroot, resolved, startup),
    }
}

/// Returns the kernel parameters that unlock the disk, and the ones from the config.
fn parameters(resolved: &Resolved, startup: &Startup) -> Vec<String> {
    let unlock = startup.luks_id.map(|id| format!("rd.luks.name={id}=root"));
    let boot = resolved.config.boot.as_ref();
    let chosen = boot.and_then(|boot| boot.kernel_parameters.clone());
    unlock
        .into_iter()
        .chain(chosen.into_iter().flatten())
        .collect()
}

fn timeout(resolved: &Resolved) -> Option<u16> {
    resolved.config.boot.as_ref()?.timeout_seconds
}

fn grub(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let name = resolved.target.distro.to_string();
    if resolved.target.firmware == Firmware::Bios {
        chroot.run("grub-install", ["--target=i386-pc", "--", startup.disk])?;
    } else {
        let id = format!("--bootloader-id={name}");
        let mut args = vec!["--target=x86_64-efi", "--efi-directory=/boot/efi", &id];
        if !startup.has_firmware_access {
            args.extend(["--removable", "--no-nvram"]);
        }
        chroot.run("grub-install", args)?;
    }
    let parameters = parameters(resolved, startup).join(" ");
    let settings = format!(
        "# Written by tuxsculpt.\n\
         GRUB_DEFAULT=0\n\
         GRUB_TIMEOUT={}\n\
         GRUB_DISTRIBUTOR=\"{name}\"\n\
         GRUB_CMDLINE_LINUX=\"{parameters}\"\n\
         GRUB_DISABLE_RECOVERY=true\n",
        timeout(resolved).unwrap_or(5)
    );
    chroot.write("/etc/default/grub", "0644", settings)?;
    chroot
        .run("grub-mkconfig", ["--output=/boot/grub/grub.cfg"])
        .map(|_| ())
}

fn systemd_boot(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let mut args = vec!["--esp-path=/boot"];
    if !startup.has_firmware_access {
        args.push("--no-variables");
    }
    args.push("install");
    chroot.run("bootctl", args)?;

    let listed = chroot.run(
        "find",
        [
            "/boot",
            "-maxdepth",
            "1",
            "-name",
            "vmlinuz-*",
            "-printf",
            "%f\\n",
        ],
    )?;
    let mut kernels: Vec<_> = listed
        .lines()
        .filter_map(|file| file.strip_prefix("vmlinuz-"))
        .collect();
    kernels.sort_unstable();
    let Some(default) = kernels.first() else {
        return Err(Failure::problem(
            "no_kernel",
            "No kernel was installed, so the new system couldn't start.".to_owned(),
        ));
    };
    let mut options = parameters(resolved, startup);
    options.insert(
        usize::from(startup.luks_id.is_some()),
        format!("root=UUID={}", startup.root_id),
    );
    if let Some(subvolume) = startup.subvolume {
        options.push(format!("rootflags=subvol=/{subvolume}"));
    }
    options.push("rw".to_owned());
    let options = options.join(" ");
    for kernel in &kernels {
        let entry = format!(
            "title {} ({kernel})\nlinux /vmlinuz-{kernel}\ninitrd /initramfs-{kernel}.img\noptions {options}\n",
            resolved.target.distro
        );
        chroot.write(
            &format!("/boot/loader/entries/{kernel}.conf"),
            "0600",
            entry,
        )?;
    }
    let mut settings = format!("default {default}.conf\n");
    if let Some(seconds) = timeout(resolved) {
        let _ = writeln!(settings, "timeout {seconds}");
    }
    chroot.write("/boot/loader/loader.conf", "0600", settings)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn start<'a>() -> Startup<'a> {
        Startup {
            disk: "/dev/sda",
            root_id: "1111-2222",
            luks_id: Some("3333-4444"),
            subvolume: None,
            has_firmware_access: true,
        }
    }

    #[test]
    fn grub_is_installed_for_uefi() {
        let runner = Recorder::default();
        let resolved = resolved(
            &json!({ "boot": { "kernel_parameters": ["console=ttyS0", "quiet"], "timeout_seconds": 3 } }),
        );
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        runner.find(
            "grub-install --target=x86_64-efi --efi-directory=/boot/efi --bootloader-id=Arch",
        );
        let settings = runner.find("/etc/default/grub");
        assert!(
            settings.has_input(
                "GRUB_CMDLINE_LINUX=\"rd.luks.name=3333-4444=root console=ttyS0 quiet\"\n"
            )
        );
        assert!(settings.has_input("GRUB_TIMEOUT=3\n"));
        runner.find("grub-mkconfig --output=/boot/grub/grub.cfg");
        runner.find("mkinitcpio --allpresets");
    }

    #[test]
    fn without_firmware_access_the_bootloader_is_where_every_computer_looks() {
        let runner = Recorder::default();
        let startup = Startup {
            has_firmware_access: false,
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved(&json!({})), &startup).unwrap();
        runner.find("--removable --no-nvram");
    }

    #[test]
    fn grub_is_installed_for_bios() {
        let runner = Recorder::default();
        install(
            Chroot { runner: &runner },
            &resolved(&json!({ "boot": { "firmware": "bios" } })),
            &start(),
        )
        .unwrap();
        runner.find("grub-install --target=i386-pc -- /dev/sda");
    }

    #[test]
    fn systemd_boot_gets_an_entry_for_each_kernel() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-linux\nvmlinuz-linux-lts\n");
        let resolved = resolved(&json!({ "boot": { "loader": "systemd-boot" } }));
        let startup = Startup {
            subvolume: Some("@"),
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        runner.find("bootctl --esp-path=/boot install");
        let entry = runner.find("/boot/loader/entries/linux-lts.conf");
        assert!(entry.has_input("linux /vmlinuz-linux-lts\ninitrd /initramfs-linux-lts.img\n"));
        assert!(entry.has_input(
            "options rd.luks.name=3333-4444=root root=UUID=1111-2222 rootflags=subvol=/@ rw\n"
        ));
        assert!(
            runner
                .find("/boot/loader/loader.conf")
                .has_input("default linux.conf\n")
        );
    }

    #[test]
    fn no_kernel_is_a_problem() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "boot": { "loader": "systemd-boot" } }));
        assert!(install(Chroot { runner: &runner }, &resolved, &start()).is_err());
    }
}
