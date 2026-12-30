//! Looks for what keeps an installed system from starting. Only reads.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{Fix, fstab::Entry};
use crate::{diagnostic::Diagnostic, exec::devices::Device};

/// What the checks need to know besides the system's files.
pub(super) struct Facts<'a> {
    pub(super) fstab: &'a [Entry],
    pub(super) devices: &'a [Device],
    /// Whether another disk is still locked, so what's inside it isn't in `devices`.
    pub(super) has_locked: bool,
    /// The start of the disk, which a BIOS computer runs.
    pub(super) boot_code: &'a [u8],
    /// What `efibootmgr` printed. `None` when this computer didn't start with UEFI.
    pub(super) firmware_entries: Option<&'a str>,
    /// Whether NVIDIA's driver is supposed to be there.
    pub(super) has_nvidia: bool,
}

/// How many folders deep a kernel's modules are.
const MODULE_DEPTH: u32 = 6;

/// Modules that every kernel comes with. They're for laptops and very old cards, and aren't NVIDIA's
/// driver.
const KERNELS_OWN_MODULES: [&str; 2] = ["nvidia-wmi-ec-backlight", "nvidiafb"];

/// Returns every reason why the system in `root` may not start.
pub(super) fn problems(root: &Path, facts: &Facts) -> Vec<Diagnostic> {
    let mut found = missing_disks(facts);
    found.extend(kernels(root, facts));
    found.extend(bootloader(root, facts));
    found.extend(graphics(root, facts));
    found
}

fn problem(code: &'static str, message: String, fix: Fix) -> Diagnostic {
    let fix = format!("Run \"tuxsculpt rescue --fix {} --yes\".", fix.name());
    Diagnostic::general(code, message).fix(fix)
}

/// Finds mounts that the system waits for, and that never come.
fn missing_disks(facts: &Facts) -> Vec<Diagnostic> {
    let is_missing = |entry: &&Entry| {
        let names_a_device = ["UUID=", "PARTUUID=", "LABEL=", "PARTLABEL=", "/dev/"]
            .iter()
            .any(|start| entry.source.starts_with(start));
        // The system creates these itself while it starts.
        let is_volume = entry.source.starts_with("/dev/mapper/");
        let names_what_is_inside = [
            "UUID=",
            "LABEL=",
            "/dev/disk/by-uuid/",
            "/dev/disk/by-label/",
        ]
        .iter()
        .any(|start| entry.source.starts_with(start));
        let may_be_locked = facts.has_locked && names_what_is_inside;
        names_a_device
            && !is_volume
            && !may_be_locked
            && !entry.is_optional()
            && !facts.devices.iter().any(|device| device.is(&entry.source))
    };
    let missing = facts.fstab.iter().filter(is_missing).map(|entry| {
        let use_for = match entry.filesystem.as_str() {
            "swap" => "for swap",
            _ => entry.path.as_str(),
        };
        let message = format!(
            "The system waits for {} ({use_for}), which isn't in this computer.",
            entry.source
        );
        Diagnostic::general("fstab_disk_missing", message).fix(
            "Connect the disk. If it's gone, run \"tuxsculpt rescue --shell\" and remove its line from /etc/fstab.",
        )
    });
    missing.collect()
}

/// Returns the folders where a bootloader finds kernels: `/boot`, and every FAT partition.
fn boot_folders(root: &Path, facts: &Facts) -> Vec<PathBuf> {
    let fat = facts
        .fstab
        .iter()
        .filter(|entry| entry.filesystem == "vfat");
    let fat = fat.map(|entry| root.join(entry.path.trim_start_matches('/')));
    let mut folders = vec![root.join("boot")];
    folders.extend(fat.filter(|folder| *folder != root.join("boot")));
    folders
}

/// Checks that there's a kernel, and that each one has an initramfs.
fn kernels(root: &Path, facts: &Facts) -> Vec<Diagnostic> {
    let mut kernels = Vec::new();
    for folder in boot_folders(root, facts) {
        for file in files(&folder) {
            let name = name_of(&file);
            let Some(kernel) = name.strip_prefix("vmlinuz-") else {
                continue;
            };
            // Fedora's own rescue kernel. Its initramfs is built once, at the first install.
            if kernel.contains("rescue") {
                continue;
            }
            let has_initramfs = [
                format!("initramfs-{kernel}.img"),
                format!("initramfs-{kernel}"),
                format!("initrd.img-{kernel}"),
            ]
            .iter()
            .any(|name| has_content(&folder.join(name)));
            kernels.push((kernel.to_owned(), has_initramfs));
        }
        // Unified kernel images, which have their initramfs inside.
        let images = efi_programs(&folder).into_iter();
        let images = images.filter(|(vendor, _)| vendor == "linux");
        kernels.extend(images.map(|(_, file)| (name_of(&file), true)));
        // Where kernel-install copies them: <name>/<version>/linux.
        for version in folders(&folder).iter().flat_map(|name| folders(name)) {
            if has_content(&version.join("linux")) {
                let has_initramfs = files(&version)
                    .iter()
                    .any(|file| name_of(file).starts_with("init") && has_content(file));
                kernels.push((name_of(&version), has_initramfs));
            }
        }
    }
    if kernels.is_empty() {
        let message = "There's no kernel to start.".to_owned();
        return vec![
            Diagnostic::general("no_kernel", message)
                .fix("Run \"tuxsculpt rescue --shell\" and install the kernel's package again."),
        ];
    }
    kernels.sort_unstable();
    kernels.dedup();
    let missing = kernels.iter().filter(|(_, has_initramfs)| !has_initramfs);
    let missing = missing.map(|(kernel, _)| {
        let message = format!("The kernel {kernel} has no initramfs, so it can't find the disk.");
        problem("no_initramfs", message, Fix::Initramfs)
    });
    missing.collect()
}

/// Returns where the EFI partition is mounted, in the system.
pub(super) fn esp<'a>(root: &Path, fstab: &'a [Entry]) -> Option<&'a str> {
    let fat = || fstab.iter().filter(|entry| entry.filesystem == "vfat");
    let known = fat().find(|entry| matches!(entry.path.as_str(), "/boot/efi" | "/efi"));
    let other = || {
        fat().find(|entry| {
            let folder = root.join(entry.path.trim_start_matches('/'));
            entry.path == "/boot" || folder.join("EFI").is_dir()
        })
    };
    known.or_else(other).map(|entry| entry.path.as_str())
}

/// Checks that something starts the kernel.
fn bootloader(root: &Path, facts: &Facts) -> Option<Diagnostic> {
    let missing = |message: &str| {
        Some(problem(
            "no_bootloader",
            message.to_owned(),
            Fix::Bootloader,
        ))
    };
    if let Some(esp) = esp(root, facts.fstab) {
        let programs = efi_programs(&root.join(esp.trim_start_matches('/')));
        let has = |folder: &str| programs.iter().any(|(name, _)| name == folder);
        let has_own = programs
            .iter()
            .any(|(name, _)| !matches!(name.as_str(), "microsoft" | "boot"));
        // Windows has a copy of its own there.
        let has_fallback = has("boot") && !has("microsoft");
        if !has_own && !has_fallback {
            return missing("There's no bootloader on the EFI partition.");
        }
        let id = facts
            .fstab
            .iter()
            .find(|entry| entry.path == esp)
            .and_then(|entry| facts.devices.iter().find(|device| device.is(&entry.source)))
            .and_then(|device| device.partuuid.as_deref());
        if let (Some(entries), Some(id), false) = (facts.firmware_entries, id, has_fallback)
            && !entries.to_lowercase().contains(&id.to_lowercase())
        {
            return missing("This computer's firmware doesn't know the bootloader.");
        }
    } else if facts.boot_code.iter().all(|&byte| byte == 0) {
        return missing("There's no bootloader at the start of the disk.");
    }
    let uses_grub = root.join("etc/default/grub").exists();
    let has_menu = ["boot/grub/grub.cfg", "boot/grub2/grub.cfg"]
        .iter()
        .any(|menu| has_content(&root.join(menu)));
    if uses_grub && !has_menu {
        return missing("GRUB has no menu, so it doesn't know what to start.");
    }
    None
}

/// Returns the bootloaders on an EFI partition, with the lowercase name of their folder.
fn efi_programs(esp: &Path) -> Vec<(String, PathBuf)> {
    // FAT doesn't care about uppercase and lowercase, but a program that reads it does.
    let efi = folders(esp)
        .into_iter()
        .filter(|folder| name_of(folder).eq_ignore_ascii_case("efi"));
    let vendors = efi.flat_map(|efi| folders(&efi));
    let programs = vendors.flat_map(|vendor| {
        let name = name_of(&vendor).to_lowercase();
        let all = [vec![vendor.clone()], folders(&vendor)].concat();
        let files = all.into_iter().flat_map(|folder| files(&folder));
        files.map(move |file| (name.clone(), file))
    });
    programs
        .filter(|(_, file)| {
            let is_program = file
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("efi"));
            is_program && has_content(file)
        })
        .collect()
}

/// Checks that each kernel has NVIDIA's driver, if the system uses it. Without it, the screen can
/// stay black.
fn graphics(root: &Path, facts: &Facts) -> Vec<Diagnostic> {
    if !facts.has_nvidia {
        return Vec::new();
    }
    let kernels = ["usr/lib/modules", "lib/modules"]
        .iter()
        .map(|folder| folders(&root.join(folder)))
        .find(|kernels| !kernels.is_empty())
        .unwrap_or_default();
    // Packages of extra modules can leave folders without a kernel behind.
    let kernels = kernels
        .iter()
        .filter(|kernel| kernel.join("kernel").is_dir());
    let missing = kernels.filter(|kernel| !has_nvidia_module(kernel, MODULE_DEPTH));
    let missing = missing.map(|kernel| {
        let message = format!(
            "NVIDIA's driver isn't there for the kernel {}, so the screen may stay black.",
            name_of(kernel)
        );
        problem("no_graphics_driver", message, Fix::OpenSourceGraphics)
    });
    missing.collect()
}

fn has_nvidia_module(folder: &Path, depth: u32) -> bool {
    let is_module = |file: &PathBuf| {
        let name = name_of(file);
        name.split_once(".ko").is_some_and(|(module, _)| {
            module.starts_with("nvidia") && !KERNELS_OWN_MODULES.contains(&module)
        })
    };
    files(folder).iter().any(is_module)
        || (depth > 0
            && folders(folder)
                .iter()
                .any(|folder| has_nvidia_module(folder, depth - 1)))
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned())
}

/// Returns what's in a folder. Nothing when it can't be read, which the checks then report.
fn entries(folder: &Path, wanted: fn(&fs::FileType) -> bool) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut paths: Vec<_> = entries
        // Doesn't follow links, which could lead to files of this computer.
        .filter(|entry| entry.file_type().is_ok_and(|kind| wanted(&kind)))
        .map(|entry| entry.path())
        .collect();
    paths.sort_unstable();
    paths
}

fn folders(folder: &Path) -> Vec<PathBuf> {
    entries(folder, fs::FileType::is_dir)
}

fn files(folder: &Path) -> Vec<PathBuf> {
    entries(folder, fs::FileType::is_file)
}

fn has_content(file: &Path) -> bool {
    fs::symlink_metadata(file).is_ok_and(|data| data.is_file() && data.len() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::rescue::fstab;

    const FSTAB: &str = "UUID=root / ext4 rw 0 1\nUUID=AAAA-1 /boot/efi vfat rw 0 2\n";

    fn device(path: &str, uuid: &str, partuuid: &str) -> Device {
        serde_json::from_value(serde_json::json!({
            "path": path, "type": "part", "fstype": "ext4", "uuid": uuid, "partuuid": partuuid,
            "label": null, "partlabel": null, "mountpoints": [null],
        }))
        .unwrap()
    }

    /// A system with these files. Each one has something in it.
    fn system(paths: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for path in paths {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        root
    }

    fn codes(
        root: &tempfile::TempDir,
        fstab: &str,
        change: impl Fn(&mut Facts),
    ) -> Vec<&'static str> {
        let fstab = fstab::parse(fstab);
        let devices = [
            device("/dev/sda1", "AAAA-1", "part-1"),
            device("/dev/sda2", "root", "part-2"),
        ];
        let mut facts = Facts {
            fstab: &fstab,
            devices: &devices,
            has_locked: false,
            boot_code: &[],
            firmware_entries: None,
            has_nvidia: false,
        };
        change(&mut facts);
        let found = problems(root.path(), &facts);
        assert!(found.iter().all(|problem| problem.fix.is_some()));
        found.iter().map(|problem| problem.code).collect()
    }

    const DEBIAN: [&str; 5] = [
        "boot/vmlinuz-6.12",
        "boot/initrd.img-6.12",
        "boot/efi/EFI/debian/shimx64.efi",
        "boot/grub/grub.cfg",
        "etc/default/grub",
    ];

    fn debian_without(missing: &str) -> tempfile::TempDir {
        let paths: Vec<_> = DEBIAN.into_iter().filter(|path| *path != missing).collect();
        system(&paths)
    }

    #[test]
    fn a_working_system_has_no_problems() {
        assert_eq!(codes(&system(&DEBIAN), FSTAB, |_| ()), [""; 0]);
        let arch = system(&[
            "boot/vmlinuz-linux",
            "boot/initramfs-linux.img",
            "boot/EFI/systemd/systemd-bootx64.efi",
        ]);
        let fstab = "UUID=root / ext4 rw\nUUID=AAAA-1 /boot vfat rw\n";
        assert_eq!(codes(&arch, fstab, |_| ()), [""; 0]);
        let fedora = system(&[
            "boot/efi/fedora/7.3.9/linux",
            "boot/efi/fedora/7.3.9/initrd",
            "boot/efi/EFI/BOOT/BOOTX64.EFI",
        ]);
        assert_eq!(codes(&fedora, FSTAB, |_| ()), [""; 0]);
        let unified = system(&[
            "boot/efi/EFI/Linux/arch-linux.efi",
            "boot/efi/EFI/systemd/systemd-bootx64.efi",
        ]);
        assert_eq!(codes(&unified, FSTAB, |_| ()), [""; 0]);
    }

    #[test]
    fn each_missing_part_is_found() {
        for (missing, code) in [
            ("boot/vmlinuz-6.12", "no_kernel"),
            ("boot/initrd.img-6.12", "no_initramfs"),
            ("boot/efi/EFI/debian/shimx64.efi", "no_bootloader"),
            ("boot/grub/grub.cfg", "no_bootloader"),
        ] {
            assert_eq!(
                codes(&debian_without(missing), FSTAB, |_| ()),
                [code],
                "{missing}"
            );
        }
    }

    #[test]
    fn an_empty_initramfs_counts_as_missing() {
        let root = system(&DEBIAN);
        fs::write(root.path().join("boot/initrd.img-6.12"), "").unwrap();
        assert_eq!(codes(&root, FSTAB, |_| ()), ["no_initramfs"]);
    }

    #[test]
    fn windows_bootloader_is_not_ours() {
        let root = debian_without("boot/efi/EFI/debian/shimx64.efi");
        for file in ["Microsoft/Boot/bootmgfw.efi", "Boot/bootx64.efi"] {
            let file = root.path().join("boot/efi/EFI").join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        assert_eq!(codes(&root, FSTAB, |_| ()), ["no_bootloader"]);
    }

    #[test]
    fn a_bootloader_that_the_firmware_forgot_is_found() {
        let root = system(&DEBIAN);
        let with = |entries: &'static str| {
            codes(&root, FSTAB, |facts| facts.firmware_entries = Some(entries))
        };
        assert_eq!(with("Boot0001* Debian HD(1,GPT,PART-1,0x800)"), [""; 0]);
        assert_eq!(with("Boot0001* CD-ROM"), ["no_bootloader"]);
    }

    #[test]
    fn a_bios_computer_starts_from_the_beginning_of_the_disk() {
        let root = debian_without("boot/efi/EFI/debian/shimx64.efi");
        let fstab = "UUID=root / ext4 rw 0 1\n";
        assert_eq!(
            codes(&root, fstab, |facts| facts.boot_code = &[0; 4]),
            ["no_bootloader"]
        );
        assert_eq!(
            codes(&root, fstab, |facts| facts.boot_code = &[0xeb, 0]),
            [""; 0]
        );
    }

    #[test]
    fn only_disks_that_the_system_waits_for_are_missed() {
        let root = system(&DEBIAN);
        let fstab = |line: &str| format!("{FSTAB}{line}\n");
        for line in [
            "UUID=gone /data ext4 defaults,nofail 0 2",
            "/dev/mapper/swap none swap defaults",
            "tmpfs /tmp tmpfs defaults",
            "UUID=\"ROOT\" /again ext4 defaults",
            "/dev/disk/by-uuid/root /again ext4 defaults",
        ] {
            assert_eq!(codes(&root, &fstab(line), |_| ()), [""; 0], "{line}");
        }
        let gone = fstab("UUID=gone /data ext4 defaults 0 2");
        assert_eq!(codes(&root, &gone, |_| ()), ["fstab_disk_missing"]);
        // It could be inside an encrypted disk.
        assert_eq!(
            codes(&root, &gone, |facts| facts.has_locked = true),
            [""; 0]
        );
    }

    #[test]
    fn nvidias_driver_is_needed_for_each_kernel() {
        let root = system(&DEBIAN);
        for file in [
            "6.12/kernel/a.ko",
            "6.12/updates/dkms/nvidia-current.ko.xz",
            "6.13/kernel/a.ko",
            "6.13/kernel/drivers/platform/x86/nvidia-wmi-ec-backlight.ko.xz",
            "6.13/kernel/drivers/video/fbdev/nvidia/nvidiafb.ko",
            "5.0/updates/b.ko",
        ] {
            let file = root.path().join("usr/lib/modules").join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        assert_eq!(codes(&root, FSTAB, |_| ()), [""; 0]);
        assert_eq!(
            codes(&root, FSTAB, |facts| facts.has_nvidia = true),
            ["no_graphics_driver"]
        );
    }
}
