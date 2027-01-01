//! Bootloaders.

mod copies;
mod direct;
mod entries;
pub(in crate::exec) mod kernel;
pub(in crate::exec) mod limine;
mod refind;
mod signing;
pub(in crate::exec) mod snapshots;
mod splash;
mod unlock;
mod windows;

use std::{fmt::Write as _, iter};

use super::{
    chroot::Chroot,
    hardware::{apple, graphics},
    storage::{ArrayId, StartDisk, Windows},
};
use crate::{
    config::system::{Bootloader, DistroName, Firmware, Init},
    exec::{Failure, succeeded},
    resolve::Resolved,
};

/// Where a computer looks for a bootloader when none of its own entries starts one.
const FALLBACK: &str = "/boot/efi/EFI/BOOT/BOOTX64.EFI";

/// Where bootctl puts systemd-boot on the EFI partition.
const SYSTEMD_BOOT: &str = "\\EFI\\systemd\\systemd-bootx64.efi";

/// What the bootloader has to know about the disk.
pub(in crate::exec) struct Startup<'a> {
    pub(in crate::exec) disk: StartDisk<'a>,
    /// The other disks that are combined with it and are in the computer.
    pub(in crate::exec) copies: &'a [StartDisk<'a>],
    /// The IDs of the EFI partitions of every combined disk, also of a missing one.
    pub(in crate::exec) all_esp_ids: &'a [String],
    pub(in crate::exec) arrays: &'a [ArrayId],
    /// The ID of the root filesystem.
    pub(in crate::exec) root_id: &'a str,
    /// The ID of the encrypted partition the root filesystem is in.
    pub(in crate::exec) luks_id: Option<&'a str>,
    /// Where the root filesystem is, when it's one of LVM's volumes.
    pub(in crate::exec) root_volume: Option<&'a str>,
    /// Where the kernel finds what it saved when it hibernated.
    pub(in crate::exec) resume: Option<&'a str>,
    /// The btrfs subvolume with the root folder.
    pub(in crate::exec) subvolume: Option<&'a str>,
    /// Whether this computer's firmware can remember the new system. Not for a disk image, which
    /// starts elsewhere.
    pub(in crate::exec) has_firmware_access: bool,
    /// Where the EFI partition is mounted. Empty on BIOS computers.
    pub(in crate::exec) esp: &'a str,
    /// Where the partition is mounted that systemd-boot and Limine read kernels from. The EFI
    /// partition, unless the kernels have their own.
    pub(in crate::exec) kernels: &'a str,
    /// The ID of the kernels' own partition.
    pub(in crate::exec) kernels_id: Option<&'a str>,
    /// The Windows on the same disk.
    pub(in crate::exec) windows: Option<&'a Windows>,
}

impl Startup<'_> {
    /// Returns every disk that gets a bootloader.
    fn disks(&self) -> impl Iterator<Item = StartDisk<'_>> {
        iter::once(self.disk).chain(self.copies.iter().copied())
    }

    /// Returns the number of the partition that the firmware looks for.
    fn esp_number(&self) -> Result<u32, Failure> {
        self.disk.esp_number.ok_or_else(|| {
            Failure::problem(
                "no_efi_partition",
                "The disk has no EFI partition to start from.".to_owned(),
            )
        })
    }
}

/// Builds the initramfs, then installs the bootloader on each disk.
pub(in crate::exec) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    apple::prepare_start(chroot, resolved)?;
    splash::prepare(chroot, resolved)?;
    unlock::prepare(chroot, resolved, startup)?;
    signing::prepare(chroot, resolved)?;
    copies::describe_arrays(chroot, resolved, startup.arrays)?;
    copies::add_firmware_entries(chroot, startup)?;
    install_on_first_disk(chroot, resolved, startup)?;
    signing::finish(chroot, resolved, startup)?;
    copies::keep_updated(chroot, resolved, startup)
}

fn install_on_first_disk(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    if resolved.uses_kernel_install() {
        return match resolved.loader {
            Bootloader::Limine => limine::install(chroot, resolved, startup),
            Bootloader::Refind => refind::install(chroot, resolved, startup),
            _ => systemd_boot_with_kernel_install(chroot, resolved, startup),
        };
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
        DistroName::Gentoo => gentoo_initramfs(chroot)?,
        DistroName::Arch => {
            chroot.run("mkinitcpio", ["--allpresets"])?;
        }
    }
    match resolved.loader {
        Bootloader::SystemdBoot => systemd_boot(chroot, resolved, startup),
        Bootloader::Limine => limine::install(chroot, resolved, startup),
        Bootloader::Refind => refind::install(chroot, resolved, startup),
        Bootloader::EfiStub => direct::install(chroot, resolved, startup),
        Bootloader::Grub => grub(chroot, resolved, startup),
    }
}

/// Returns the kernel parameters that find and unlock the disk, and the ones from the config.
fn parameters(resolved: &Resolved, startup: &Startup) -> Vec<String> {
    let find = match (resolved.target.distro, startup.luks_id) {
        (DistroName::Alpine, id) => alpine_parameters(resolved, id),
        // Debian's and Ubuntu's initramfs reads /etc/crypttab instead.
        (DistroName::Debian | DistroName::Ubuntu, _) | (_, None) => Vec::new(),
        // Without systemd, dracut only takes the name from rd.luks.name, not which disk to unlock.
        (DistroName::Gentoo, Some(id)) if resolved.init != Init::Systemd => {
            vec![
                format!("rd.luks.uuid={id}"),
                format!("rd.luks.name={id}=root"),
            ]
        }
        (DistroName::Arch | DistroName::Fedora | DistroName::Gentoo, Some(id)) => {
            vec![format!("rd.luks.name={id}=root")]
        }
    };
    // dracut ignores arrays that it isn't told about.
    let arrays = startup
        .arrays
        .iter()
        .filter(|array| match resolved.target.distro {
            // Without systemd, only dracut starts an array that misses a disk.
            DistroName::Gentoo => true,
            DistroName::Fedora => array.device.ends_with("-root"),
            _ => false,
        });
    let unlock = startup
        .luks_id
        .map_or_default(|id| unlock::parameters(resolved, id));
    // dracut only turns on the volumes that it's told about.
    let volumes = [startup.root_volume, startup.resume].into_iter().flatten();
    let volumes = volumes.filter(|_| resolved.target.distro == DistroName::Fedora);
    let volumes = volumes.filter_map(|device| {
        let (group, volume) = device.strip_prefix("/dev/mapper/")?.split_once('-')?;
        Some(format!("rd.lvm.lv={group}/{volume}"))
    });
    let resume = startup.resume.map(|device| format!("resume={device}"));
    let boot = resolved.config.boot.as_ref();
    let chosen = boot.and_then(|boot| boot.kernel_parameters.clone());
    find.into_iter()
        .chain(unlock)
        .chain(volumes)
        .chain(resume)
        .chain(arrays.map(|array| format!("rd.md.uuid={}", array.id)))
        .chain(apple::parameters(resolved))
        .chain(splash::parameters(resolved))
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
    // After the parameters that unlock the disk.
    let unlocks = options
        .iter()
        .take_while(|option| option.starts_with("rd.luks"))
        .count();
    let root = startup.root_volume.map_or_else(
        || format!("root=UUID={}", startup.root_id),
        |device| format!("root={device}"),
    );
    options.insert(unlocks, root);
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
pub(in crate::exec) fn alpine_initramfs(chroot: Chroot) -> Result<(), Failure> {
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

/// Builds the initramfs of each of Gentoo's kernels again, with every setting in place.
fn gentoo_initramfs(chroot: Chroot) -> Result<(), Failure> {
    for version in fedora_kernels(chroot)? {
        let file = format!("/boot/initramfs-{version}.img");
        chroot.run("dracut", ["--force", &file, &version])?;
    }
    Ok(())
}

/// Returns the names of the kernels in `/boot`, such as `linux-lts` on Arch and `lts` on Alpine. The
/// one that `tuxsculpt` compiled comes first, because the first one starts by default.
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
    kernels.sort_unstable_by(|a, b| (!kernel::is_own(a), a).cmp(&(!kernel::is_own(b), b)));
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
pub(in crate::exec) fn fedora_kernels(chroot: Chroot) -> Result<Vec<String>, Failure> {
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

/// Tells kernel-install where to copy each kernel and what to put in the boot menu for it, including
/// the kernels of later updates. Their folder is named after the distro instead of the machine ID,
/// which each copy of a disk image changes.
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
    chroot.write(
        "/etc/kernel/install.conf",
        "0644",
        format!(
            "layout=bls\nBOOT_ROOT={}\n{}",
            startup.kernels,
            // This file replaces Gentoo's own, whose tools refuse to go on without both of these.
            if resolved.target.distro == DistroName::Gentoo {
                "initrd_generator=dracut\nuki_generator=none\n"
            } else {
                ""
            }
        ),
    )
}

/// Returns the name of the folder that kernel-install copies kernels to: the distro's ID in
/// `/etc/os-release`.
fn entry_token(resolved: &Resolved) -> String {
    resolved.target.distro.to_string().to_lowercase()
}

/// Installs systemd-boot on Debian, Ubuntu, Fedora and Gentoo. kernel-install copies each kernel to
/// the EFI partition and adds it to the menu, with what [`configure_kernel_install`] set, and does
/// it again after each kernel update.
fn systemd_boot_with_kernel_install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    bootctl_install(chroot, resolved, startup)?;
    add_kernels(chroot, resolved, startup)?;
    // Without a default, the newest kernel starts.
    let mut settings = String::new();
    if resolved.compiled_kernel().is_some() {
        let _ = writeln!(settings, "default *{}.conf", kernel::NAME);
    }
    if let Some(seconds) = timeout(resolved) {
        let _ = writeln!(settings, "timeout {seconds}");
    }
    chroot.write(
        &format!("{}/loader/loader.conf", startup.esp),
        "0600",
        settings,
    )
}

/// Adds every kernel with kernel-install, with what [`configure_kernel_install`] set.
fn add_kernels(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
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
        let entry = format!("{}/loader/entries/{token}-{version}.conf", startup.kernels);
        chroot.run("grep", ["--quiet", "--", "^initrd ", &entry])?;
    }
    Ok(())
}

/// Copies systemd-boot to the EFI partition, and tells the computer about it if it can.
fn bootctl_install(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let esp = format!("--esp-path={}", startup.esp);
    let kernels = format!("--boot-path={}", startup.kernels);
    let mut args = vec![esp.as_str()];
    if startup.kernels != startup.esp {
        args.push(&kernels);
    }
    // Whether it adds the firmware's entry from a chroot depends on its version.
    args.extend(["--no-variables", "install"]);
    chroot.run("bootctl", args)?;
    if !startup.has_firmware_access {
        return Ok(());
    }
    firmware_entry(chroot, resolved, startup, SYSTEMD_BOOT)
}

/// Fedora's packages put its bootloader on the EFI partition and write the boot entries. What's
/// left is its menu, and telling the computer about it.
fn fedora_grub(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let parameters = parameters(resolved, startup).join(" ");
    let default = fedora_default(chroot, resolved)?;
    let settings = format!(
        "# Written by tuxsculpt.\n\
         GRUB_DEFAULT=\"{default}\"\n\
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
        for disk in startup.disks() {
            chroot.run("grub2-install", ["--target=i386-pc", "--", disk.path])?;
        }
        // Fedora's menu script looks at it even here, where nothing else creates it.
        chroot.run("mkdir", ["--parents", "--", "/boot/efi"])?;
    }
    add_windows_to_grub(chroot, startup)?;
    chroot.run("grub2-mkconfig", ["--output=/boot/grub2/grub.cfg"])?;
    if is_bios || !startup.has_firmware_access {
        return Ok(());
    }
    firmware_entry(chroot, resolved, startup, "\\EFI\\fedora\\shimx64.efi")
}

/// Returns what Fedora's GRUB starts: the entry of the kernel that `tuxsculpt` compiled, or else the
/// newest kernel, which each update saves as the default.
fn fedora_default(chroot: Chroot, resolved: &Resolved) -> Result<String, Failure> {
    if resolved.compiled_kernel().is_none() {
        return Ok("saved".to_owned());
    }
    let name = format!("*{}.conf", kernel::NAME);
    let args = [
        "/boot/loader/entries",
        "-maxdepth",
        "1",
        "-name",
        &name,
        "-printf",
        "%f\\n",
    ];
    let entries = chroot.run("find", args)?;
    let entry = entries.lines().next();
    let id = entry.and_then(|entry| entry.strip_suffix(".conf"));
    id.map(str::to_owned).ok_or_else(no_kernel)
}

/// Whether the firmware already starts the bootloader at `loader` on this EFI partition first. Debian's
/// systemd-boot package can add an entry when it's installed, and setting up a bootloader again finds
/// its own. One of an earlier install can come after Windows' own.
fn starts_first(chroot: Chroot, startup: &Startup, loader: &str) -> Result<bool, Failure> {
    let Some(esp_id) = startup.disk.esp_id.map(str::to_lowercase) else {
        return Ok(false);
    };
    let entries = chroot.run("efibootmgr", ["--verbose"])?.to_lowercase();
    let loader = loader.to_lowercase();
    let order = entries
        .lines()
        .find_map(|line| line.strip_prefix("bootorder: "));
    let Some(first) = order.and_then(|order| order.split(',').next()) else {
        return Ok(false);
    };
    let first = format!("boot{}", first.trim());
    let mut entries = entries.lines();
    Ok(entries.any(|entry| {
        entry.starts_with(&first) && entry.contains(&esp_id) && entry.contains(&loader)
    }))
}

/// Tells the computer about the bootloader at `loader` on the EFI partition, and to start it first.
fn firmware_entry(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
    loader: &str,
) -> Result<(), Failure> {
    if starts_first(chroot, startup, loader)? {
        return Ok(());
    }
    let number = startup.esp_number()?;
    let args = [
        "--create",
        "--disk",
        startup.disk.path,
        "--part",
        &number.to_string(),
        "--label",
        &resolved.target.distro.to_string(),
        "--loader",
        loader,
    ];
    chroot.run("efibootmgr", args).map(|_| ())
}

/// Adds Windows to GRUB's menu, also when the menu is written again later. `os-prober` would find
/// it too, but it looks through every disk each time and may miss it.
fn add_windows_to_grub(chroot: Chroot, startup: &Startup) -> Result<(), Failure> {
    startup.windows.map_or(Ok(()), |windows| {
        let script = windows::grub_script(windows);
        chroot.write("/etc/grub.d/31_windows", "0755", script)
    })
}

fn timeout(resolved: &Resolved) -> Option<u16> {
    resolved.config.boot.as_ref()?.timeout_seconds
}

fn grub(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    let name = resolved.target.distro.to_string();
    if unlock::encrypts_boot(resolved) {
        // grub-install refuses an encrypted /boot without it, and the rest comes after.
        chroot.write("/etc/default/grub", "0644", "GRUB_ENABLE_CRYPTODISK=y\n")?;
    }
    if resolved.target.firmware == Firmware::Bios {
        for disk in startup.disks() {
            chroot.run("grub-install", ["--target=i386-pc", "--", disk.path])?;
        }
    } else {
        let id = format!("--bootloader-id={name}");
        let args = ["--target=x86_64-efi", "--efi-directory=/boot/efi", &id];
        let fallback = [args.as_slice(), &["--removable", "--no-nvram"]].concat();
        let has_fallback = if startup.has_firmware_access {
            chroot.run("grub-install", args)?;
            // The firmware forgets its entry when the disk moves to another computer, when its
            // settings are reset, or when the same distro is installed on another disk. Another
            // system's copy here is kept, so that it still starts.
            // macOS doesn't use this one, but the start menu of a Mac looks for it.
            resolved.shares_disk_with_macos() || !succeeded(chroot.run("test", ["-e", FALLBACK]))?
        } else {
            true
        };
        if has_fallback {
            chroot.run("grub-install", fallback)?;
            keep_fallback_updated(chroot, resolved)?;
        }
    }
    let mut parameters = parameters(resolved, startup);
    if !startup.arrays.is_empty() {
        // Since version 2.16, GRUB names the device of an array instead, as it's called during the
        // install. The last name wins, and this one comes after GRUB's.
        parameters.insert(0, format!("root=UUID={}", startup.root_id));
    }
    let parameters = parameters.join(" ");
    let mut settings = format!(
        "# Written by tuxsculpt.\n\
         GRUB_DEFAULT=0\n\
         GRUB_TIMEOUT={}\n\
         GRUB_DISTRIBUTOR=\"{name}\"\n\
         GRUB_CMDLINE_LINUX=\"{parameters}\"\n\
         GRUB_DISABLE_RECOVERY=true\n",
        timeout(resolved).unwrap_or(5)
    );
    if unlock::encrypts_boot(resolved) {
        settings.push_str("GRUB_ENABLE_CRYPTODISK=y\n");
    }
    if resolved.compiled_kernel().is_some() {
        let kernels = kernels_in_boot(chroot)?;
        let own = kernels.iter().find(|name| kernel::is_own(name));
        let own = own.ok_or_else(no_kernel)?;
        // Otherwise the newest one starts, which can be the distro's.
        let _ = writeln!(settings, "GRUB_TOP_LEVEL=\"/boot/vmlinuz-{own}\"");
    }
    chroot.write("/etc/default/grub", "0644", settings)?;
    add_windows_to_grub(chroot, startup)?;
    chroot
        .run("grub-mkconfig", ["--output=/boot/grub/grub.cfg"])
        .map(|_| ())
}

/// Debian's and Ubuntu's GRUB packages reinstall GRUB when they're updated, but leave the copy in
/// the fallback slot as it was, older than the modules it loads, unless they're told otherwise.
fn keep_fallback_updated(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    if !resolved.target.distro.uses_apt() {
        return Ok(());
    }
    // A T2 chip can crash when an update changes what the firmware remembers.
    let keeps_firmware = if resolved.is_t2() {
        "'grub-efi-amd64 grub2/update_nvram boolean false' "
    } else {
        ""
    };
    let answers = format!(
        "printf '%s\\n' {keeps_firmware}'grub-efi-amd64 grub2/force_efi_extra_removable boolean true' | debconf-set-selections"
    );
    chroot.run("sh", ["-c", &answers]).map(|_| ())
}

/// Removes the menu entries of kernels that aren't there anymore. Only the ones that this run wrote,
/// because others belong to someone else.
fn remove_old_entries(chroot: Chroot, kernels: &[String]) -> Result<(), Failure> {
    for path in chroot.runner.files().keys() {
        let file = path.strip_prefix("/boot/loader/entries/");
        let kernel = file.and_then(|file| file.strip_suffix(".conf"));
        if kernel.is_some_and(|kernel| !kernels.iter().any(|other| other == kernel)) {
            chroot.run("rm", ["--force", "--", path])?;
        }
    }
    Ok(())
}

/// Installs systemd-boot on Arch, whose `/boot` is a partition that systemd-boot reads, and writes a
/// menu entry for each kernel there.
fn systemd_boot(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<(), Failure> {
    bootctl_install(chroot, resolved, startup)?;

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
    remove_old_entries(chroot, &kernels)?;
    let mut settings = format!("default {default}.conf\n");
    if let Some(seconds) = timeout(resolved) {
        let _ = writeln!(settings, "timeout {seconds}");
    }
    chroot.write(
        &format!("{}/loader/loader.conf", startup.esp),
        "0600",
        settings,
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::{
        command::{Files, Written, tracked::Tracked},
        testing::{Recorder, resolved},
    };

    pub(super) fn start<'a>() -> Startup<'a> {
        Startup {
            disk: StartDisk {
                path: "/dev/sda",
                esp_number: Some(1),
                esp_id: Some("aaaa-1"),
                bios_partition: None,
            },
            copies: &[],
            all_esp_ids: &[],
            arrays: &[],
            root_id: "1111-2222",
            luks_id: Some("3333-4444"),
            root_volume: None,
            resume: None,
            subvolume: None,
            has_firmware_access: true,
            esp: "/boot/efi",
            kernels: "/boot/efi",
            kernels_id: None,
            windows: None,
        }
    }

    fn windows() -> Windows {
        let esp_id = "ABCD-1234".to_owned();
        Windows::Uefi { esp_id }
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
    fn grub_starts_an_array_by_the_id_of_its_filesystem() {
        let runner = Recorder::default();
        let arrays = [ArrayId {
            device: "/dev/md/tuxsculpt-root".to_owned(),
            id: "a1:b2".to_owned(),
        }];
        let startup = Startup {
            arrays: &arrays,
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved(&json!({})), &startup).unwrap();
        let settings = runner.find("/etc/default/grub");
        assert!(
            settings.has_input(
                "GRUB_CMDLINE_LINUX=\"root=UUID=1111-2222 rd.luks.name=3333-4444=root\"\n"
            )
        );
    }

    #[test]
    fn gentoo_starts_every_array_early_because_nothing_later_starts_an_incomplete_one() {
        let arrays = [("boot", "a1:b2"), ("root", "c3:d4")].map(|(name, id)| ArrayId {
            device: format!("/dev/md/tuxsculpt-{name}"),
            id: id.to_owned(),
        });
        let startup = Startup {
            arrays: &arrays,
            luks_id: None,
            ..start()
        };
        let named = |distro: &str| {
            let resolved = resolved(&json!({ "distro": { "name": distro } }));
            parameters(&resolved, &startup)
        };
        assert_eq!(named("gentoo"), ["rd.md.uuid=a1:b2", "rd.md.uuid=c3:d4"]);
        assert_eq!(named("fedora"), ["rd.md.uuid=c3:d4"]);
        assert_eq!(named("arch"), [""; 0]);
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
    fn a_mac_always_gets_grub_where_its_menu_looks() {
        let macos =
            json!({ "dual_boot": { "system": "macos" }, "disk": { "scheme": "dual-boot" } });
        let runner = Recorder::default();
        install(Chroot { runner: &runner }, &resolved(&macos), &start()).unwrap();
        runner.find("--bootloader-id=Arch --removable --no-nvram");
    }

    #[test]
    fn a_t2_chip_gets_its_drivers_and_parameters() {
        let runner = Recorder::default();
        let t2 = resolved(&json!({ "kernel": { "source": "t2linux" } }));
        install(Chroot { runner: &runner }, &t2, &start()).unwrap();
        let settings = runner.find("/etc/default/grub");
        assert!(settings.has_input("intel_iommu=on iommu=pt pm_async=off"));
        let lines = runner.lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        assert!(at("mkinitcpio.conf.d/tuxsculpt-apple.conf") < at("mkinitcpio --allpresets"));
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
    fn grub_updates_never_write_to_a_t2_chip() {
        let startup = Startup {
            has_firmware_access: false,
            ..start()
        };
        for (source, is_t2) in [("t2linux", true), ("official", false)] {
            let runner = Recorder::default();
            let changes = json!({ "distro": { "name": "debian" }, "kernel": { "source": source } });
            install(Chroot { runner: &runner }, &resolved(&changes), &startup).unwrap();
            let lines = runner.lines().concat();
            let is_off = lines.contains("grub2/update_nvram boolean false");
            assert_eq!(is_off, is_t2, "{source}: {lines}");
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
            esp: "/boot",
            kernels: "/boot",
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        runner.find("bootctl --esp-path=/boot --no-variables install");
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
    fn the_entry_of_a_removed_kernel_goes_too() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-linux-lts\n");
        let written = ["linux", "linux-lts"]
            .map(|kernel| format!("/boot/loader/entries/{kernel}.conf"))
            .map(|path| (path, Written::default()));
        let tracked = Tracked::new_system(&runner, Files::from(written), &[]);
        let resolved = resolved(&json!({ "boot": { "loader": "systemd-boot" } }));
        let startup = Startup {
            esp: "/boot",
            kernels: "/boot",
            ..start()
        };
        install(Chroot { runner: &tracked }, &resolved, &startup).unwrap();
        runner.find("rm --force -- /boot/loader/entries/linux.conf");
        assert!(
            !runner
                .lines()
                .concat()
                .contains("rm --force -- /boot/loader/entries/linux-lts")
        );
    }

    #[test]
    fn the_firmware_starts_systemd_boot_on_every_distro() {
        let create = "efibootmgr --create --disk /dev/sda --part 1";
        let install_on = |distro: &str, entries: &str| {
            let runner = Recorder::default()
                .answer("find /boot", "vmlinuz-6.12.0-amd64\n")
                .answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n")
                .answer("efibootmgr --verbose", entries);
            let changes =
                json!({ "distro": { "name": distro }, "boot": { "loader": "systemd-boot" } });
            install(Chroot { runner: &runner }, &resolved(&changes), &start()).unwrap();
            runner
        };
        for distro in ["arch", "debian", "ubuntu", "fedora"] {
            // Windows' entry is for the same partition, and an older system's for another one.
            let runner = install_on(
                distro,
                "Boot0001* Windows Boot Manager HD(1,GPT,AAAA-1,0x800)/\\EFI\\Microsoft\\Boot\\bootmgfw.efi\n\
                 Boot0002* Linux Boot Manager HD(1,GPT,bbbb-1,0x800)/\\EFI\\systemd\\systemd-bootx64.efi\n",
            );
            let entry = runner.find(create).to_string();
            assert!(entry.contains("systemd-bootx64.efi"), "{distro}: {entry}");
            // Whether bootctl adds one too depends on its version.
            runner.find("--no-variables install");
        }
        // The package's script already added it.
        let with_order = |order: &str| {
            format!(
                "BootOrder: {order}\n\
                 Boot0001* Linux Boot Manager HD(1,GPT,AAAA-1,0x800)/\\EFI\\SYSTEMD\\SYSTEMD-BOOTX64.EFI\n\
                 Boot0002* Windows Boot Manager HD(1,GPT,AAAA-1,0x800)/\\EFI\\Microsoft\\Boot\\bootmgfw.efi\n"
            )
        };
        let runner = install_on("debian", &with_order("0001,0002"));
        assert!(!runner.lines().concat().contains(create));
        // An earlier install left it, but Windows starts first.
        install_on("debian", &with_order("0002,0001")).find(create);
    }

    #[test]
    fn systemd_boot_next_to_windows_keeps_kernels_on_their_own_partition() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-linux\n");
        let resolved = resolved(&json!({ "boot": { "loader": "systemd-boot" } }));
        let startup = Startup {
            kernels: "/boot",
            ..start()
        };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        runner.find("bootctl --esp-path=/boot/efi --boot-path=/boot --no-variables install");
        runner.find("/boot/loader/entries/linux.conf");
        runner.find("/boot/efi/loader/loader.conf");
    }

    #[test]
    fn grub_lists_windows_before_the_menu_is_written() {
        for distro in ["arch", "debian", "fedora"] {
            let runner = Recorder::default()
                .answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
            let resolved = resolved(&json!({ "distro": { "name": distro } }));
            let windows = windows();
            let startup = Startup {
                windows: Some(&windows),
                ..start()
            };
            install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
            let lines = runner.lines();
            let at = |text: &str| lines.iter().position(|line| line.contains(text));
            let script = at("/etc/grub.d/31_windows");
            assert!(
                script.is_some() && script < at("mkconfig"),
                "{distro}: {lines:#?}"
            );
        }
    }

    #[test]
    fn the_firmware_entry_names_the_shared_efi_partition() {
        let runner =
            Recorder::default().answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        let disk = StartDisk {
            esp_number: Some(2),
            ..start().disk
        };
        let startup = Startup { disk, ..start() };
        install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
        runner.find("efibootmgr --create --disk /dev/sda --part 2 --label Fedora");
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
                .has_input("layout=bls\nBOOT_ROOT=/boot/efi\n")
        );
    }

    #[test]
    fn kernel_install_still_builds_gentoo_s_initramfs() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({
            "distro": { "name": "gentoo" },
            "init": "systemd",
            "boot": { "loader": "systemd-boot" },
        }));
        configure_kernel_install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let settings = runner.find("/etc/kernel/install.conf");
        assert!(settings.has_input("initrd_generator=dracut\nuki_generator=none\n"));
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
        let bootctl = position("bootctl --esp-path=/boot/efi --no-variables install");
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

    /// Returns what installing the bootloader does on a system with a compiled kernel.
    fn with_compiled_kernel(distro: &str, loader: &str) -> Recorder {
        let runner = Recorder::default()
            .answer("find /boot/loader", "abc-7.3.11-tuxsculpt.conf\n")
            .answer(
                "find /boot",
                "vmlinuz-9.0-distro\nvmlinuz-7.3.11-tuxsculpt\n",
            )
            .answer("find /usr/lib/modules", "/usr/lib/modules/9.0-distro\n")
            .answer("kernel.release", "9.0\n");
        let resolved = resolved(&json!({
            "distro": { "name": distro },
            "boot": { "loader": loader },
            "kernel": { "build": "source", "version": "7.3.11" },
        }));
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        runner
    }

    #[test]
    fn a_compiled_kernel_starts_by_default() {
        for distro in ["arch", "debian", "ubuntu", "alpine", "gentoo"] {
            let settings = with_compiled_kernel(distro, "grub").find("/etc/default/grub");
            assert!(
                settings.has_input("GRUB_TOP_LEVEL=\"/boot/vmlinuz-7.3.11-tuxsculpt\"\n"),
                "{settings:?}"
            );
        }
        let fedora = with_compiled_kernel("fedora", "grub").find("/etc/default/grub");
        assert!(fedora.has_input("GRUB_DEFAULT=\"abc-7.3.11-tuxsculpt\"\n"));
        let arch = with_compiled_kernel("arch", "systemd-boot").find("loader.conf");
        assert!(arch.has_input("default 7.3.11-tuxsculpt.conf\n"));
        let debian = with_compiled_kernel("debian", "systemd-boot").find("loader.conf");
        assert!(debian.has_input("default *tuxsculpt.conf\n"));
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
        let disk = StartDisk {
            path: "/dev/vda",
            ..start().disk
        };
        let startup = Startup { disk, ..start() };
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
        // Without systemd, dracut only unlocks the disks that rd.luks.uuid lists.
        for (distro, init, unlocks) in [
            ("fedora", "systemd", "rd.luks.name=3333-4444=root"),
            ("gentoo", "systemd", "rd.luks.name=3333-4444=root"),
            (
                "gentoo",
                "openrc",
                "rd.luks.uuid=3333-4444 rd.luks.name=3333-4444=root",
            ),
        ] {
            let resolved = resolved(&json!({ "distro": { "name": distro }, "init": init }));
            let startup = Startup {
                subvolume: Some("@"),
                ..start()
            };
            assert_eq!(
                kernel_options(&resolved, &startup),
                format!("{unlocks} root=UUID=1111-2222 rootflags=subvol=/@ rw"),
                "{distro} with {init}"
            );
        }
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

    #[test]
    fn every_kernel_of_gentoo_gets_an_initramfs() {
        let runner = Recorder::default().answer("find", "/usr/lib/modules/6.18.71-gentoo\n");
        gentoo_initramfs(Chroot { runner: &runner }).unwrap();
        runner.find("dracut --force /boot/initramfs-6.18.71-gentoo.img 6.18.71-gentoo");
        let runner = Recorder::default();
        assert!(gentoo_initramfs(Chroot { runner: &runner }).is_err());
    }
}
