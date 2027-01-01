//! Windows' entry in the boot menus of GRUB and Limine. systemd-boot finds Windows by itself.

use crate::exec::target::storage::Windows;

/// Where Windows keeps its bootloader on the EFI partition.
const BOOT_MANAGER: &str = "/EFI/Microsoft/Boot/bootmgfw.efi";

/// Returns the script in `/etc/grub.d` that adds Windows to GRUB's menu.
pub(super) fn grub_script(windows: &Windows) -> String {
    let start = match windows {
        Windows::Uefi { esp_id } => format!(
            "    insmod part_gpt\n    insmod fat\n    search --no-floppy --fs-uuid --set=root {esp_id}\n    chainloader {BOOT_MANAGER}\n"
        ),
        // Windows expects to start from the first disk.
        Windows::Bios { id, .. } => format!(
            "    insmod part_msdos\n    insmod ntfs\n    search --no-floppy --fs-uuid --set=root {id}\n    drivemap -s (hd0) ${{root}}\n    chainloader +1\n"
        ),
    };
    format!(
        "#!/bin/sh\n# Written by tuxsculpt.\nexec tail -n +4 \"$0\"\nmenuentry \"Windows\" --class windows --id windows {{\n{start}}}\n"
    )
}

/// Returns the entry that adds Windows to Limine's menu, which is on the EFI partition.
pub(super) fn limine_entry(windows: &Windows) -> String {
    match windows {
        Windows::Uefi { .. } => {
            format!("\n/Windows\n    protocol: efi\n    path: boot():{BOOT_MANAGER}\n")
        }
        Windows::Bios { partition, .. } => {
            format!("\n/Windows\n    protocol: bios\n    partition: {partition}\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt as _, process::Command};

    use super::*;

    /// Runs the script, like `grub-mkconfig` does.
    fn printed(windows: &Windows) -> String {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("31_windows");
        std::fs::write(&script, grub_script(windows)).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = Command::new("sh").arg(&script).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn grub_starts_windows_from_the_efi_partition() {
        let esp_id = "ABCD-1234".to_owned();
        assert_eq!(
            printed(&Windows::Uefi { esp_id }),
            "menuentry \"Windows\" --class windows --id windows {\n    insmod part_gpt\n    insmod fat\n    search --no-floppy --fs-uuid --set=root ABCD-1234\n    chainloader /EFI/Microsoft/Boot/bootmgfw.efi\n}\n"
        );
    }

    #[test]
    fn grub_starts_windows_from_its_active_partition_on_old_computers() {
        let id = "0123456789ABCDEF".to_owned();
        let menu = printed(&Windows::Bios { partition: 1, id });
        assert!(menu.starts_with("menuentry \"Windows\""), "{menu}");
        assert!(menu.contains("--set=root 0123456789ABCDEF\n"), "{menu}");
        assert!(
            menu.contains("    drivemap -s (hd0) ${root}\n    chainloader +1\n"),
            "{menu}"
        );
    }

    #[test]
    fn limine_starts_windows_on_both_kinds_of_firmware() {
        let esp_id = "ABCD-1234".to_owned();
        assert_eq!(
            limine_entry(&Windows::Uefi { esp_id }),
            "\n/Windows\n    protocol: efi\n    path: boot():/EFI/Microsoft/Boot/bootmgfw.efi\n"
        );
        let id = "0123456789ABCDEF".to_owned();
        assert_eq!(
            limine_entry(&Windows::Bios { partition: 2, id }),
            "\n/Windows\n    protocol: bios\n    partition: 2\n"
        );
    }
}
