//! Bootloaders.

use std::fmt::Write as _;

use super::system::Chroot;
use crate::{
    config::system::{Bootloader, DistroName, Firmware},
    exec::{Failure, succeeded},
    resolve::Resolved,
};

/// Where a computer looks for a bootloader when none of its own entries starts one.
const FALLBACK: &str = "/boot/efi/EFI/BOOT/BOOTX64.EFI";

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
    if resolved.target.distro.uses_apt() {
        chroot.run("update-initramfs", ["-u", "-k", "all"])?;
    } else if resolved.target.distro == DistroName::Fedora {
        fedora_boot_entries(chroot)?;
        return fedora_grub(chroot, resolved, startup);
    } else {
        chroot.run("mkinitcpio", ["--allpresets"])?;
    }
    match resolved.loader {
        Bootloader::SystemdBoot => systemd_boot(chroot, resolved, startup),
        // Others are refused before anything is changed.
        _ => grub(chroot, resolved, startup),
    }
}

/// Returns the kernel parameters that unlock the disk, and the ones from the config.
fn parameters(resolved: &Resolved, startup: &Startup) -> Vec<String> {
    // Debian's and Ubuntu's initramfs reads /etc/crypttab instead.
    let unlock = startup
        .luks_id
        .filter(|_| !resolved.target.distro.uses_apt())
        .map(|id| format!("rd.luks.name={id}=root"));
    let boot = resolved.config.boot.as_ref();
    let chosen = boot.and_then(|boot| boot.kernel_parameters.clone());
    unlock
        .into_iter()
        .chain(chosen.into_iter().flatten())
        .collect()
}

/// Returns everything the kernel's command line needs to start the new system.
pub(super) fn kernel_options(resolved: &Resolved, startup: &Startup) -> String {
    let mut options = parameters(resolved, startup);
    // After the parameter that unlocks the disk.
    let unlocks = usize::from(
        options
            .first()
            .is_some_and(|first| first.starts_with("rd.luks")),
    );
    options.insert(unlocks, format!("root=UUID={}", startup.root_id));
    if let Some(subvolume) = startup.subvolume {
        options.push(format!("rootflags=subvol=/{subvolume}"));
    }
    options.push("rw".to_owned());
    options.join(" ")
}

/// Returns the problem of a system that has no kernel to start.
fn no_kernel() -> Failure {
    Failure::problem(
        "no_kernel",
        "No kernel was installed, so the new system couldn't start.".to_owned(),
    )
}

/// Builds each kernel's initramfs and boot menu entry with Fedora's own tool, which also runs
/// after each kernel update.
fn fedora_boot_entries(chroot: Chroot) -> Result<(), Failure> {
    // Only folders with a kernel: packages of extra modules can leave others behind.
    let args = [
        "/usr/lib/modules",
        "-mindepth",
        "2",
        "-maxdepth",
        "2",
        "-name",
        "vmlinuz",
        "-printf",
        "%h\\n",
    ];
    let listed = chroot.run("find", args)?;
    let versions: Vec<_> = listed
        .lines()
        .filter_map(|folder| folder.strip_prefix("/usr/lib/modules/"))
        .collect();
    if versions.is_empty() {
        return Err(no_kernel());
    }
    for version in versions {
        let kernel = format!("/usr/lib/modules/{version}/vmlinuz");
        chroot.run("kernel-install", ["add", version, &kernel])?;
        // It can succeed without building one.
        let initramfs = format!("/boot/initramfs-{version}.img");
        chroot.run("test", ["-s", &initramfs])?;
    }
    Ok(())
}

/// Fedora's packages put its bootloader on the EFI partition and write the boot entries. What's
/// left is its menu, and telling the computer about it.
fn fedora_grub(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let parameters = parameters(resolved, startup).join(" ");
    let settings = format!(
        "# Written by tuxsculpt.\n\
         GRUB_DEFAULT=saved\n\
         GRUB_TIMEOUT={}\n\
         GRUB_DISTRIBUTOR=\"Fedora\"\n\
         GRUB_CMDLINE_LINUX=\"{parameters}\"\n\
         GRUB_DISABLE_RECOVERY=true\n\
         GRUB_ENABLE_BLSCFG=true\n",
        timeout(resolved).unwrap_or(5)
    );
    chroot.write("/etc/default/grub", "0644", settings)?;
    let is_bios = resolved.target.firmware == Firmware::Bios;
    if is_bios {
        chroot.run("grub2-install", ["--target=i386-pc", "--", startup.disk])?;
        // Fedora's menu script looks at it even here, where nothing else creates it.
        chroot.run("mkdir", ["--parents", "--", "/boot/efi"])?;
    }
    chroot.run("grub2-mkconfig", ["--output=/boot/grub2/grub.cfg"])?;
    if is_bios || !startup.has_firmware_access {
        return Ok(());
    }
    let args = [
        "--create",
        "--disk",
        startup.disk,
        // tuxsculpt creates the EFI partition first.
        "--part",
        "1",
        "--label",
        "Fedora",
        "--loader",
        "\\EFI\\fedora\\shimx64.efi",
    ];
    chroot.run("efibootmgr", args).map(|_| ())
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
        let args = ["--target=x86_64-efi", "--efi-directory=/boot/efi", &id];
        let fallback = [args.as_slice(), &["--removable", "--no-nvram"]].concat();
        let has_fallback = if startup.has_firmware_access {
            chroot.run("grub-install", args)?;
            // The firmware forgets its entry when the disk moves to another computer, when its
            // settings are reset, or when the same distro is installed on another disk. Another
            // system's copy here is kept, so that it still starts. Only the "auto" layout installs
            // so far, so the EFI partition is new and any copy here is this system's own.
            !succeeded(chroot.run("test", ["-e", FALLBACK]))?
        } else {
            true
        };
        if has_fallback {
            chroot.run("grub-install", fallback)?;
            keep_fallback_updated(chroot, resolved.target.distro)?;
        }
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

/// Debian's and Ubuntu's GRUB packages reinstall GRUB when they're updated, but leave the copy in
/// the fallback slot as it was, older than the modules it loads, unless they're told otherwise.
fn keep_fallback_updated(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    if !matches!(distro, DistroName::Debian | DistroName::Ubuntu) {
        return Ok(());
    }
    let answer = "echo 'grub-efi-amd64 grub2/force_efi_extra_removable boolean true' | debconf-set-selections";
    chroot.run("sh", ["-c", answer]).map(|_| ())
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
        return Err(no_kernel());
    };
    let options = kernel_options(resolved, startup);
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
    fn an_empty_fallback_slot_gets_grub_too() {
        let runner = Recorder::default().fail("test -e /boot/efi/EFI/BOOT/BOOTX64.EFI");
        install(Chroot { runner: &runner }, &resolved(&json!({})), &start()).unwrap();
        let lines = runner.lines().join("\n");
        // The firmware's entry, then the copy that starts the disk without it.
        assert!(lines.contains("--bootloader-id=Arch\n"), "{lines}");
        runner.find("--bootloader-id=Arch --removable --no-nvram");
        // Arch's package doesn't reinstall GRUB, so both copies stay the same.
        assert!(!lines.contains("debconf-set-selections"), "{lines}");
    }

    #[test]
    fn debian_and_ubuntu_keep_their_fallback_copy_updated() {
        for distro in ["debian", "ubuntu"] {
            let runner = Recorder::default().fail("test -e /boot/efi/EFI/BOOT/BOOTX64.EFI");
            let resolved = resolved(&json!({ "distro": { "name": distro } }));
            install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
            runner.find("--removable --no-nvram");
            runner.find("grub2/force_efi_extra_removable boolean true' | debconf-set-selections");
        }
    }

    #[test]
    fn another_systems_fallback_copy_is_kept() {
        for distro in ["arch", "debian", "ubuntu"] {
            let runner = Recorder::default();
            let resolved = resolved(&json!({ "distro": { "name": distro } }));
            install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
            runner.find("test -e /boot/efi/EFI/BOOT/BOOTX64.EFI");
            let lines = runner.lines().concat();
            assert!(!lines.contains("--removable"), "{distro}");
            // Updates would replace the other system's copy.
            assert!(!lines.contains("force_efi_extra_removable"), "{distro}");
        }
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

    #[test]
    fn debian_builds_its_own_initramfs_and_unlocks_from_crypttab() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "distro": { "name": "debian" } }));
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        runner.find("update-initramfs -u -k all");
        assert!(!runner.lines().concat().contains("mkinitcpio"));
        let settings = runner.find("/etc/default/grub");
        assert!(settings.has_input("GRUB_CMDLINE_LINUX=\"\"\n"));
        assert!(settings.has_input("GRUB_DISTRIBUTOR=\"Debian\"\n"));
    }

    #[test]
    fn fedora_gets_its_initramfs_grub_and_firmware_entry() {
        let runner =
            Recorder::default().answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        let startup = Startup {
            disk: "/dev/vda",
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        // Folders without a kernel are left out.
        runner.find("find /usr/lib/modules -mindepth 2 -maxdepth 2 -name vmlinuz");
        runner.find("kernel-install add 7.3.9.fc45 /usr/lib/modules/7.3.9.fc45/vmlinuz");
        runner.find("test -s /boot/initramfs-7.3.9.fc45.img");
        runner.find("grub2-mkconfig --output=/boot/grub2/grub.cfg");
        runner.find("efibootmgr --create --disk /dev/vda --part 1 --label Fedora --loader");
        assert!(!runner.lines().concat().contains("grub2-install"));
        assert!(
            runner
                .find("/etc/default/grub")
                .has_input("GRUB_ENABLE_BLSCFG=true\n")
        );
    }

    #[test]
    fn fedora_installs_grub_itself_only_for_bios() {
        let runner = Recorder::default();
        let runner = runner.answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
        let changes = json!({ "distro": { "name": "fedora" }, "boot": { "firmware": "bios" } });
        install(Chroot { runner: &runner }, &resolved(&changes), &start()).unwrap();
        runner.find("grub2-install --target=i386-pc -- /dev/sda");
        runner.find("mkdir --parents -- /boot/efi");
        assert!(!runner.lines().concat().contains("efibootmgr"));
    }

    #[test]
    fn the_kernel_options_name_the_root_and_unlock_it() {
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        let startup = Startup {
            subvolume: Some("@"),
            ..start()
        };
        assert_eq!(
            kernel_options(&resolved, &startup),
            "rd.luks.name=3333-4444=root root=UUID=1111-2222 rootflags=subvol=/@ rw"
        );
    }

    #[test]
    fn fedora_without_a_kernel_is_a_problem() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        assert!(install(Chroot { runner: &runner }, &resolved, &start()).is_err());
    }
}
