//! Bootloaders.

use std::fmt::Write as _;

use super::{graphics, system::Chroot};
use crate::{
    config::system::{Bootloader, DistroName, Firmware},
    exec::{Failure, succeeded},
    resolve::Resolved,
};

/// Where the EFI partition is, unless it's `/boot` too.
const ESP: &str = "/boot/efi";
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
    if resolved.copies_kernels_to_esp() {
        return systemd_boot_with_kernel_install(chroot, resolved, startup);
    }
    // The kernel package did this too, but may have ignored failures.
    match resolved.target.distro {
        DistroName::Debian | DistroName::Ubuntu => {
            chroot.run("update-initramfs", ["-u", "-k", "all"])?;
        }
        DistroName::Fedora => {
            fedora_boot_entries(chroot)?;
            return fedora_grub(chroot, resolved, startup);
        }
        DistroName::Alpine => alpine_initramfs(chroot)?,
        DistroName::Arch => {
            chroot.run("mkinitcpio", ["--allpresets"])?;
        }
    }
    match resolved.loader {
        Bootloader::SystemdBoot => systemd_boot(chroot, resolved, startup),
        // Others are refused before anything is changed.
        _ => grub(chroot, resolved, startup),
    }
}

/// Returns the kernel parameters that find and unlock the disk, and the ones from the config.
fn parameters(resolved: &Resolved, startup: &Startup) -> Vec<String> {
    let find = match (resolved.target.distro, startup.luks_id) {
        (DistroName::Alpine, id) => alpine_parameters(resolved, id),
        // Debian's and Ubuntu's initramfs reads /etc/crypttab instead.
        (DistroName::Debian | DistroName::Ubuntu, _) | (_, None) => Vec::new(),
        (DistroName::Arch | DistroName::Fedora, Some(id)) => {
            vec![format!("rd.luks.name={id}=root")]
        }
    };
    let boot = resolved.config.boot.as_ref();
    let chosen = boot.and_then(|boot| boot.kernel_parameters.clone());
    find.into_iter()
        .chain(chosen.into_iter().flatten())
        .collect()
}

/// Returns what Alpine's initramfs needs to know, because it only loads the drivers it's told to.
fn alpine_parameters(resolved: &Resolved, luks_id: Option<&str>) -> Vec<String> {
    let filesystem = resolved.filesystem.driver();
    let mut parameters = vec![
        format!("modules=sd-mod,usb-storage,nvme,{filesystem}"),
        format!("rootfstype={filesystem}"),
    ];
    if let Some(id) = luks_id {
        parameters.push(format!("cryptroot=UUID={id}"));
        parameters.push("cryptdm=root".to_owned());
    }
    parameters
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

/// Builds the initramfs of each of Alpine's kernels.
fn alpine_initramfs(chroot: Chroot) -> Result<(), Failure> {
    let kernels = kernels_in_boot(chroot)?;
    if kernels.is_empty() {
        return Err(no_kernel());
    }
    for kernel in &kernels {
        let release = format!("/usr/share/kernel/{kernel}/kernel.release");
        let release = chroot.run("cat", ["--", &release])?;
        let initramfs = format!("/boot/initramfs-{kernel}");
        chroot.run("mkinitfs", ["-o", &initramfs, release.trim()])?;
    }
    Ok(())
}

/// Returns the names of the kernels in `/boot`, in order, such as `linux-lts` on Arch and `lts` on
/// Alpine.
fn kernels_in_boot(chroot: Chroot) -> Result<Vec<String>, Failure> {
    let args = [
        "/boot",
        "-maxdepth",
        "1",
        "-name",
        "vmlinuz-*",
        "-printf",
        "%f\\n",
    ];
    let listed = chroot.run("find", args)?;
    let mut kernels: Vec<_> = listed
        .lines()
        .filter_map(|file| file.strip_prefix("vmlinuz-"))
        .map(str::to_owned)
        .collect();
    kernels.sort_unstable();
    Ok(kernels)
}

/// Builds each kernel's initramfs and boot menu entry with Fedora's own tool, which also runs
/// after each kernel update.
fn fedora_boot_entries(chroot: Chroot) -> Result<(), Failure> {
    for version in fedora_kernels(chroot)? {
        let kernel = format!("/usr/lib/modules/{version}/vmlinuz");
        chroot.run("kernel-install", ["add", &version, &kernel])?;
        // It can succeed without building one.
        let initramfs = format!("/boot/initramfs-{version}.img");
        chroot.run("test", ["-s", &initramfs])?;
    }
    Ok(())
}

/// Returns the version of each of Fedora's kernels. At least 1, or it's a failure.
fn fedora_kernels(chroot: Chroot) -> Result<Vec<String>, Failure> {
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
        .map(str::to_owned)
        .collect();
    if versions.is_empty() {
        return Err(no_kernel());
    }
    Ok(versions)
}

/// Tells kernel-install what to put in systemd-boot's menu for each kernel, including the
/// kernels of later updates. Their folder on the EFI partition is named after the distro instead
/// of the machine ID, which each copy of a disk image changes.
pub(in crate::exec) fn configure_kernel_install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let options = kernel_options(resolved, startup);
    chroot.write("/etc/kernel/cmdline", "0644", format!("{options}\n"))?;
    chroot.write(
        "/etc/kernel/entry-token",
        "0644",
        format!("{}\n", entry_token(resolved)),
    )?;
    chroot.write("/etc/kernel/install.conf", "0644", "layout=bls\n")
}

/// Returns the name of the distro's folder on the EFI partition: its ID in `/etc/os-release`.
fn entry_token(resolved: &Resolved) -> String {
    resolved.target.distro.to_string().to_lowercase()
}

/// Installs systemd-boot on Debian, Ubuntu and Fedora. kernel-install copies each kernel to the EFI
/// partition and adds it to the menu, with what [`configure_kernel_install`] set, and does it
/// again after each kernel update.
fn systemd_boot_with_kernel_install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    bootctl_install(chroot, ESP, startup)?;
    let uses_apt = resolved.target.distro.uses_apt();
    let versions = if uses_apt {
        // The kernel package built them before, and ignored failures.
        chroot.run("update-initramfs", ["-u", "-k", "all"])?;
        graphics::boot_kernels(chroot)?
    } else {
        fedora_kernels(chroot)?
    };
    if versions.is_empty() {
        return Err(no_kernel());
    }
    let token = entry_token(resolved);
    for version in &versions {
        if uses_apt {
            let kernel = format!("/boot/vmlinuz-{version}");
            let initramfs = format!("/boot/initrd.img-{version}");
            chroot.run("kernel-install", ["add", version, &kernel, &initramfs])?;
        } else {
            let kernel = format!("/usr/lib/modules/{version}/vmlinuz");
            chroot.run("kernel-install", ["add", version, &kernel])?;
        }
        // It can succeed without an initramfs, and the system wouldn't start.
        let entry = format!("{ESP}/loader/entries/{token}-{version}.conf");
        chroot.run("grep", ["--quiet", "--", "^initrd ", &entry])?;
    }
    // Without a default, the newest kernel starts.
    let settings =
        timeout(resolved).map_or_else(String::new, |seconds| format!("timeout {seconds}\n"));
    chroot.write(&format!("{ESP}/loader/loader.conf"), "0600", settings)
}

/// Copies systemd-boot to the EFI partition at `esp`, and tells the computer about it if it can.
fn bootctl_install(chroot: Chroot, esp: &str, startup: &Startup) -> Result<(), Failure> {
    let esp = format!("--esp-path={esp}");
    let mut args = vec![esp.as_str()];
    if !startup.has_firmware_access {
        args.push("--no-variables");
    }
    args.push("install");
    chroot.run("bootctl", args).map(|_| ())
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

/// Installs systemd-boot on Arch, whose `/boot` is the EFI partition, and writes a menu entry for
/// each kernel there.
fn systemd_boot(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    bootctl_install(chroot, "/boot", startup)?;

    let kernels = kernels_in_boot(chroot)?;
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
    fn kernel_install_gets_the_options_for_debian_ubuntu_and_fedora() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({
            "distro": { "name": "fedora" },
            "boot": { "loader": "systemd-boot", "kernel_parameters": ["quiet"] },
        }));
        configure_kernel_install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        assert!(
            runner
                .find("/etc/kernel/cmdline")
                .has_input("rd.luks.name=3333-4444=root root=UUID=1111-2222 quiet rw\n")
        );
        assert!(runner.find("/etc/kernel/entry-token").has_input("fedora\n"));
        assert!(
            runner
                .find("/etc/kernel/install.conf")
                .has_input("layout=bls\n")
        );
    }

    #[test]
    fn systemd_boot_on_debian_adds_each_kernel_with_its_initramfs() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-6.12.0-amd64\n");
        let resolved = resolved(&json!({
            "distro": { "name": "debian" },
            "boot": { "loader": "systemd-boot", "timeout_seconds": 3 },
        }));
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let lines = runner.lines();
        let position = |text: &str| {
            let found = lines.iter().position(|line| line.contains(text));
            found.unwrap_or_else(|| panic!("{text}: {lines:#?}"))
        };
        let bootctl = position("bootctl --esp-path=/boot/efi install");
        let initramfs = position("update-initramfs -u -k all");
        let add = position(
            "kernel-install add 6.12.0-amd64 /boot/vmlinuz-6.12.0-amd64 /boot/initrd.img-6.12.0-amd64",
        );
        let check = position(
            "grep --quiet -- \"^initrd \" /boot/efi/loader/entries/debian-6.12.0-amd64.conf",
        );
        assert!(bootctl < initramfs && initramfs < add && add < check);
        assert!(
            runner
                .find("/boot/efi/loader/loader.conf")
                .has_input("timeout 3\n")
        );
        assert!(!lines.concat().contains("grub"));
    }

    #[test]
    fn systemd_boot_on_fedora_lets_dracut_build_the_initramfs() {
        let runner =
            Recorder::default().answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
        let resolved = resolved(&json!({
            "distro": { "name": "fedora" },
            "boot": { "loader": "systemd-boot" },
        }));
        let startup = Startup {
            has_firmware_access: false,
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        runner.find("bootctl --esp-path=/boot/efi --no-variables install");
        runner.find("kernel-install add 7.3.9.fc45 /usr/lib/modules/7.3.9.fc45/vmlinuz");
        runner.find("/boot/efi/loader/entries/fedora-7.3.9.fc45.conf");
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("grub2") && !lines.contains("efibootmgr"),
            "{lines}"
        );
    }

    #[test]
    fn systemd_boot_without_a_kernel_is_a_problem_on_debian() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({
            "distro": { "name": "debian" },
            "boot": { "loader": "systemd-boot" },
        }));
        assert!(install(Chroot { runner: &runner }, &resolved, &start()).is_err());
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

    #[test]
    fn alpine_builds_each_kernels_initramfs_and_unlocks_from_the_command_line() {
        let runner = Recorder::default()
            .answer("find /boot", "vmlinuz-lts\nvmlinuz-virt\n")
            .answer("kernel/lts/kernel.release", "7.3.10-0-lts\n")
            .answer("kernel/virt/kernel.release", "7.3.10-0-virt\n");
        let resolved = resolved(&json!({
            "distro": { "name": "alpine" },
            "disk": { "filesystem": "btrfs" },
            "boot": { "kernel_parameters": ["quiet"] },
        }));
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        runner.find("mkinitfs -o /boot/initramfs-lts 7.3.10-0-lts");
        runner.find("mkinitfs -o /boot/initramfs-virt 7.3.10-0-virt");
        let settings = runner.find("/etc/default/grub");
        assert!(settings.has_input(
            "GRUB_CMDLINE_LINUX=\"modules=sd-mod,usb-storage,nvme,btrfs rootfstype=btrfs cryptroot=UUID=3333-4444 cryptdm=root quiet\"\n"
        ));
        assert!(settings.has_input("GRUB_DISTRIBUTOR=\"Alpine\"\n"));
        runner.find("--bootloader-id=Alpine");
        let lines = runner.lines().concat();
        assert!(!lines.contains("mkinitcpio"), "{lines}");
    }

    #[test]
    fn an_unencrypted_alpine_has_nothing_to_unlock() {
        let runner = Recorder::default()
            .answer("find /boot", "vmlinuz-lts\n")
            .answer("kernel.release", "7.3.10-0-lts\n");
        let resolved = resolved(&json!({ "distro": { "name": "alpine" } }));
        let startup = Startup {
            luks_id: None,
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        let settings = runner.find("/etc/default/grub");
        assert!(settings.has_input(
            "GRUB_CMDLINE_LINUX=\"modules=sd-mod,usb-storage,nvme,ext4 rootfstype=ext4\"\n"
        ));
    }

    #[test]
    fn alpine_without_a_kernel_is_a_problem() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "distro": { "name": "alpine" } }));
        assert!(install(Chroot { runner: &runner }, &resolved, &start()).is_err());
    }
}
