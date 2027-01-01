//! Disks that already have something on them: folders and partitions to keep, and what's in use.

use super::*;

/// A computer whose second partition is btrfs, with `/home` where `folder` says.
fn computer_with_home(folder: &Value) -> Hardware {
    let home = json!({ "path": "/home", "device": format!("{DISK}-part2"), "filesystem": "btrfs" });
    let mut hardware = windows_computer("btrfs");
    hardware.folders = Some(vec![serde_json::from_value(merged(home, folder)).unwrap()]);
    hardware
}

#[test]
fn only_folders_that_were_found_can_be_kept() {
    assert_eq!(
        errors_on(&keep(&json!({})), &computer(&[])),
        one("kept_folders_unknown", "disk.keep")
    );
    let hardware = computer_with_home(&json!({}));
    assert_eq!(errors_on(&keep(&json!({})), &hardware), []);
}

#[test]
fn folders_of_the_system_cannot_be_kept() {
    let hardware = computer_with_home(&json!({}));
    for path in [
        "/",
        "/etc",
        "/etc/ssh",
        "/usr/local",
        "/var",
        "/var/lib",
        "/var/lib/dpkg",
        "/boot",
    ] {
        assert_eq!(
            errors_on(&json!({ "disk": { "keep": [path] } }), &hardware),
            one("folder_not_kept", "disk.keep[0]"),
            "{path}"
        );
    }
    for path in ["/srv", "/var/lib/docker"] {
        let changes = json!({ "disk": { "keep": [path] } });
        assert_eq!(errors_on(&changes, &hardware), [], "{path}");
    }
}

#[test]
fn folders_are_only_kept_when_1_disk_is_reinstalled() {
    let hardware = computer_with_home(&json!({}));
    let manual = json!({ "disk": { "scheme": "manual", "partitions": [
        { "action": "keep", "device": format!("{DISK}-part1"), "mount": "/boot/efi" },
        { "action": "format", "device": format!("{DISK}-part2"), "mount": "/" },
    ] } });
    let raid =
        json!({ "disk": { "raid": { "level": "raid1", "disks": [DISK, "/dev/disk/by-id/b"] } } });
    for changes in [manual, raid] {
        let found = errors_on(&keep(&changes), &hardware);
        assert!(
            found.contains(&one("keep_needs_auto_layout", "disk.keep")[0]),
            "{found:?}"
        );
    }
}

#[test]
fn a_kept_folder_decides_encryption_and_filesystem() {
    let encrypted = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
    let locked = computer_with_home(&json!({ "encrypted": true }));
    assert_eq!(
        errors_on(&keep(&json!({})), &locked),
        one("needs_encryption", "disk.keep")
    );
    assert_eq!(errors_on(&keep(&encrypted), &locked), []);

    let shared = json!({ "subvolume": "home", "with_system": true });
    let shared = computer_with_home(&shared);
    assert_eq!(
        errors_on(&keep(&encrypted), &shared),
        one("kept_not_encrypted", "disk.keep")
    );
    let ext4 = keep(&json!({ "disk": { "filesystem": "ext4" } }));
    assert_eq!(
        errors_on(&ext4, &shared),
        one("other_filesystem", "disk.filesystem")
    );
    let taken = keep(&json!({ "disk": { "subvolumes": [{ "name": "home", "mount": "/" }] } }));
    assert_eq!(
        errors_on(&taken, &shared),
        one("duplicate_subvolume", "disk.subvolumes")
    );
}

#[test]
fn dotfiles_that_replace_kept_files_are_a_warning() {
    let dotfiles =
        json!({ "dotfiles": { "repo": "https://example.com/dotfiles", "method": "stow" } });
    let hardware = computer_with_home(&json!({}));
    let found = check_on("arch", &keep(&dotfiles), Some(&hardware));
    let found = found
        .iter()
        .find(|problem| problem.code == "dotfiles_replace_files");
    assert!(!found.unwrap().is_error());
}

#[test]
fn a_large_kept_partition_leaves_too_little_room() {
    let mut hardware = computer_with_home(&json!({}));
    let size = hardware.disks[0].size_bytes;
    hardware.disks[0].partitions[1].size_bytes = size - 2_000_000_000;
    assert_eq!(
        errors_on(&keep(&json!({})), &hardware),
        one("disk_too_small", "disk.target")
    );
}

#[test]
fn raid_cannot_share_its_disks() {
    let raid = json!({ "level": "raid1", "disks": [DISK, "/dev/disk/by-id/second"] });
    let dual_boot = json!({
        "disk": { "scheme": "dual-boot", "raid": raid },
        "dual_boot": { "system": "windows", "linux_size": "100G" },
    });
    let with_partitions = json!({ "disk": { "scheme": "manual", "raid": raid, "partitions": [
        { "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" },
        { "action": "create", "mount": "/", "filesystem": "ext4" },
    ] } });
    let mut hardware = windows_computer("ntfs");
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/second");
    for changes in [dual_boot, with_partitions] {
        assert_eq!(
            errors_on(&changes, &hardware),
            one("raid_uses_whole_disks", "disk.raid")
        );
    }
}

#[test]
fn the_target_must_be_a_whole_disk() {
    let hardware = windows_computer("ntfs");
    for target in [format!("{DISK}-part2"), "/dev/nvme0n1p2".to_owned()] {
        assert_eq!(
            errors_on(&json!({ "disk": { "target": target } }), &hardware),
            one("target_is_a_partition", "disk.target")
        );
    }
    // The name alone gives it away when the computer isn't known.
    let target = json!({ "disk": { "target": "/dev/disk/by-id/other-part1" } });
    assert_eq!(
        errors_on(&target, &hardware),
        one("target_is_a_partition", "disk.target")
    );
}

#[test]
fn partitions_in_a_manual_layout_must_exist() {
    let changes = json!({ "disk": { "scheme": "manual", "partitions": [
        { "action": "format", "device": "/dev/sdz9", "mount": "/", "filesystem": "ext4" },
        { "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" },
    ] } });
    assert_eq!(
        errors_on(&changes, &windows_computer("ntfs")),
        one("partition_not_found", "disk.partitions[0].device")
    );
}

#[test]
fn a_partition_can_only_be_listed_once() {
    let changes = manual(&[
        json!({ "action": "format", "device": "/dev/nvme0n1p2", "mount": "/", "filesystem": "ext4" }),
        json!({ "action": "keep", "device": format!("{DISK}-part2") }),
    ]);
    assert_eq!(
        errors_on(&changes, &windows_computer("ntfs")),
        one("duplicate_partition", "disk.partitions[2].device")
    );
}

#[test]
fn a_deleted_partition_cannot_hold_the_system() {
    let changes =
        manual(&[json!({ "action": "delete", "device": "/dev/nvme0n1p2", "mount": "/" })]);
    assert_eq!(
        errors_on(&changes, &windows_computer("ntfs")),
        [
            one("deleted_partition_mounted", "disk.partitions[1].mount"),
            one("no_root_partition", "disk.partitions"),
        ]
        .concat()
    );
}

#[test]
fn mounted_partitions_need_a_filesystem() {
    let create = |mount: &str| json!({ "action": "create", "mount": mount, "size": "20G" });
    assert_eq!(
        errors_on(
            &manual(&[create("/"), create("/home")]),
            &windows_computer("ntfs")
        ),
        one("missing_field", "disk.partitions[2].filesystem")
    );
}

#[test]
fn a_manual_layout_on_uefi_needs_an_efi_partition() {
    let root = json!({ "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" });
    let with = |firmware: &str, efi: Value| {
        json!({
            "boot": { "firmware": firmware },
            "disk": { "scheme": "manual", "partitions": [root, efi] },
        })
    };
    let hardware = windows_computer("ext4");
    let create = |mount: &str, filesystem: &str| json!({ "action": "create", "mount": mount, "filesystem": filesystem, "size": "1G" });
    let keep = |device: &str| json!({ "action": "keep", "device": device, "mount": "/boot/efi" });
    for fine in [
        with("uefi", create("/boot/efi", "vfat")),
        with("uefi", keep("/dev/nvme0n1p1")),
        with("bios", create("/home", "ext4")),
    ] {
        assert_eq!(errors_on(&fine, &hardware), [], "{fine}");
    }
    for wrong in [
        with("uefi", create("/home", "vfat")),
        with("uefi", create("/boot", "ext4")),
        with("uefi", keep("/dev/nvme0n1p2")),
    ] {
        assert_eq!(
            errors_on(&wrong, &hardware),
            one("no_efi_partition", "disk.partitions"),
            "{wrong}"
        );
    }
}

#[test]
fn partitions_in_use_are_never_changed() {
    let mut hardware = windows_computer("ntfs");
    hardware.disks[0].partitions[1].mounted = true;
    let action = |action: &str| {
        manual(&[
            json!({ "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" }),
            json!({ "action": action, "device": "/dev/nvme0n1p2" }),
        ])
    };
    for (changes, path) in [
        (json!({}), "disk.target"),
        (
            json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } }),
            "dual_boot.linux_size",
        ),
        (action("format"), "disk.partitions[2].device"),
        (action("delete"), "disk.partitions[2].device"),
    ] {
        assert_eq!(
            errors_on(&changes, &hardware),
            one("disk_in_use", path),
            "{changes}"
        );
    }
    assert_eq!(errors_on(&action("keep"), &hardware), []);
}

#[test]
fn a_disk_with_open_volumes_is_in_use() {
    // Nothing on it is mounted, but the open volumes keep the disk busy.
    let hardware = lvm_computer();
    assert!(
        !hardware.disks[0]
            .volumes
            .iter()
            .any(|volume| volume.mounted)
    );
    assert_eq!(
        errors_on(
            &json!({ "disk": { "target": "/dev/nvme0n1" }, "boot": { "firmware": "uefi" } }),
            &hardware
        ),
        one("disk_in_use", "disk.target")
    );
}

#[test]
fn raid_never_erases_a_disk_in_use() {
    let mut hardware = computer(&[]);
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    hardware.disks[1].mounted = true;
    let raid =
        json!({ "disk": { "raid": { "level": "raid1", "disks": [DISK, "/dev/disk/by-id/b"] } } });
    assert_eq!(
        errors_on(&raid, &hardware),
        one("disk_in_use", "disk.raid.disks[1]")
    );
}

#[test]
fn dual_boot_can_only_free_space_that_is_there() {
    let shrink = |size: &str| json!({ "dual_boot": { "system": "windows", "linux_size": size } });
    let mut hardware = windows_computer("ntfs");
    let too_much = one("cannot_shrink", "dual_boot.linux_size");
    assert_eq!(errors_on(&shrink("500G"), &hardware), []);
    assert_eq!(errors_on(&shrink("900G"), &hardware), too_much);
    hardware.disks[0].partitions[1].used_bytes = Some(500 * GIB);
    assert_eq!(errors_on(&shrink("300G"), &hardware), []);
    assert_eq!(errors_on(&shrink("500G"), &hardware), too_much);
}

#[test]
fn only_windows_partitions_are_shrunk() {
    let shrink = json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } });
    assert_eq!(
        errors_on(&shrink, &windows_computer("ext4")),
        one("cannot_shrink", "dual_boot.linux_size")
    );
}

#[test]
fn a_disk_in_use_cannot_get_more_partitions() {
    let mut hardware = windows_computer("ntfs");
    hardware.disks[0].partitions[0].mounted = true;
    assert_eq!(
        errors_on(&json!({ "dual_boot": { "system": "windows" } }), &hardware),
        one("disk_in_use", "disk.target")
    );
}

#[test]
fn a_utc_clock_needs_a_change_in_windows() {
    let clock = |clock: Value| json!({ "dual_boot": { "system": "windows", "clock": clock } });
    let codes = |changes: &Value| -> Vec<&str> {
        let found = check_on("arch", changes, Some(&windows_computer("ntfs")));
        found.iter().map(|problem| problem.code).collect()
    };
    assert_eq!(codes(&clock(json!("utc"))), ["windows_clock"]);
    assert_eq!(codes(&clock(json!(null))), ["windows_clock"]);
    assert_eq!(codes(&clock(json!("local"))), [""; 0]);
}

#[test]
fn a_uefi_install_next_to_windows_needs_a_live_system_that_uses_uefi() {
    let on = |live: Firmware, installed: &str| {
        let mut hardware = windows_computer("ntfs");
        hardware.firmware = live;
        let changes = json!({
            "boot": { "firmware": installed, "loader": "grub" },
            "dual_boot": { "system": "windows" },
        });
        let found = check_on("arch", &changes, Some(&hardware));
        found.iter().any(|problem| problem.code == "other_firmware")
    };
    assert!(on(Firmware::Bios, "uefi"));
    assert!(!on(Firmware::Uefi, "uefi"));
    // Computers with UEFI can start old systems too.
    assert!(!on(Firmware::Uefi, "bios"));
}

#[test]
fn dual_boot_on_uefi_needs_the_existing_efi_partition() {
    let changes = json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } });
    let mut hardware = windows_computer("ntfs");
    hardware.disks[0].partitions.remove(0);
    assert_eq!(
        errors_on(&changes, &hardware),
        one("no_efi_partition", "disk.target")
    );
}

#[test]
fn a_disk_image_is_a_file() {
    let image = |path: &str| json!({ "disk": { "target": "image", "image": { "path": path, "size": "20G" } } });
    let dir = tempfile::TempDir::new().unwrap();
    for path in [
        "/dev/sda",
        "//dev/./sda",
        "/dev/../dev/sda",
        dir.path().to_str().unwrap(),
    ] {
        assert_eq!(
            errors_on(&image(path), &computer(&[])),
            one("image_is_not_a_file", "disk.image.path"),
            "{path}"
        );
    }
    assert_eq!(errors_on(&image("system.img"), &computer(&[])), []);
}

/// A computer with a `home` volume on LVM, inside LUKS, on `/dev/nvme0n1p2`.
fn lvm_computer() -> Hardware {
    let lsblk = json!({ "blockdevices": [{
        "path": "/dev/nvme0n1", "kname": "nvme0n1", "type": "disk", "size": 1_000_204_886_016_u64,
        "children": [
            { "path": "/dev/nvme0n1p1", "kname": "nvme0n1p1", "type": "part", "size": 536_870_912, "fstype": "vfat" },
            { "path": "/dev/nvme0n1p2", "kname": "nvme0n1p2", "type": "part", "size": 900_000_000_000_u64, "fstype": "crypto_LUKS",
              "children": [{ "path": "/dev/mapper/open", "kname": "dm-0", "type": "crypt", "size": 900_000_000_000_u64, "fstype": "LVM2_member",
                "children": [{ "path": "/dev/mapper/my--vg-home", "kname": "dm-1", "type": "lvm", "size": 800_000_000_000_u64, "fstype": "ext4" }] }] },
        ],
    }] });
    let dir = tempfile::TempDir::new().unwrap();
    tuxsculpt::detect::linux::read(dir.path(), &lsblk.to_string()).unwrap()
}

#[test]
fn manual_layouts_can_use_mapped_volumes() {
    let hardware = lvm_computer();
    for (device, errors) in [
        ("/dev/mapper/my--vg-home", Vec::new()),
        ("/dev/my-vg/home", Vec::new()),
        (
            "/dev/my-vg/other",
            one("partition_not_found", "disk.partitions[2].device"),
        ),
    ] {
        let changes = json!({ "boot": { "firmware": "uefi" }, "disk": { "target": "/dev/nvme0n1", "scheme": "manual", "partitions": [
            { "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" },
            { "action": "create", "mount": "/", "filesystem": "ext4", "size": "50G" },
            { "action": "keep", "device": device, "mount": "/home" },
        ] } });
        assert_eq!(errors_on(&changes, &hardware), errors, "{device}");
    }
}

#[test]
fn a_volume_is_lost_with_the_partition_it_is_in() {
    let hardware = lvm_computer();
    for action in ["format", "delete"] {
        let changes = json!({ "boot": { "firmware": "uefi" }, "disk": { "target": "/dev/nvme0n1", "scheme": "manual", "partitions": [
            { "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" },
            { "action": "create", "mount": "/", "filesystem": "ext4", "size": "50G" },
            { "action": "keep", "device": "/dev/my-vg/home", "mount": "/home" },
            { "action": action, "device": "/dev/nvme0n1p2" },
        ] } });
        assert_eq!(
            errors_on(&changes, &hardware),
            one("volume_is_erased", "disk.partitions[2].device"),
            "{action}"
        );
    }
}

#[test]
fn new_partitions_never_replace_a_filesystem_in_use() {
    let mut hardware = windows_computer("ntfs");
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    hardware.disks[1].mounted = true;
    let root = json!({ "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" });
    assert_eq!(
        errors_on(&manual(std::slice::from_ref(&root)), &hardware),
        []
    );

    let mut on_other = root.clone();
    on_other["disk"] = json!("/dev/sda");
    assert_eq!(
        errors_on(&manual(&[on_other]), &hardware),
        one("disk_in_use", "disk.partitions[1].disk")
    );

    hardware.disks[0].mounted = true;
    assert_eq!(
        errors_on(&manual(&[root]), &hardware),
        one("disk_in_use", "disk.target")
    );
}

#[test]
fn new_partitions_go_on_a_whole_disk_that_exists() {
    for (disk, code) in [
        ("/dev/sdz", "partition_disk_not_found"),
        ("/dev/nvme0n1p2", "disk_is_a_partition"),
    ] {
        let changes = manual(&[
            json!({ "action": "create", "disk": disk, "mount": "/", "filesystem": "ext4", "size": "20G" }),
        ]);
        assert_eq!(
            errors_on(&changes, &windows_computer("ntfs")),
            one(code, "disk.partitions[1].disk")
        );
    }
}

#[test]
fn dual_boot_needs_free_space_when_nothing_shrinks() {
    let changes = json!({ "dual_boot": { "system": "windows" } });
    let mut hardware = windows_computer("ntfs");
    assert_eq!(errors_on(&changes, &hardware), []);
    let disk = &mut hardware.disks[0];
    disk.partitions[1].size_bytes = disk.size_bytes - (200 << 20);
    assert_eq!(
        errors_on(&changes, &hardware),
        one("disk_too_small", "dual_boot.linux_size")
    );
}

#[test]
fn windows_can_make_its_own_encrypted_partition_smaller() {
    let shrink = json!({ "disk": { "scheme": "dual-boot" }, "dual_boot": { "system": "windows", "linux_size": "100G" } });
    let mut computer = windows_computer("BitLocker");
    computer.host = Some(Host::Windows);
    let found = check_on("arch", &shrink, Some(&computer));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:?}");
    // The recovery key can still be needed.
    assert_has(&found, Severity::Warning, "bitlocker", "dual_boot.system");
}

#[test]
fn macos_can_make_its_own_partition_smaller_when_it_has_room() {
    let wanting = |size: &str| json!({ "disk": { "scheme": "dual-boot" }, "dual_boot": { "system": "macos", "linux_size": size } });
    let mut computer = mac();
    computer.host = Some(Host::Macos);
    let found = check_on("arch", &wanting("100G"), Some(&computer));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:?}");
    computer.disks[0].partitions[1].used_bytes = Some(MACOS_BYTES - 1024);
    let found = check_on("arch", &wanting("100G"), Some(&computer));
    assert_has(
        &found,
        Severity::Error,
        "cannot_shrink",
        "dual_boot.linux_size",
    );
    // Free space counts first, so macOS has nothing to give.
    computer.disks[0].size_bytes += 100 << 30;
    let found = check_on("arch", &wanting("100G"), Some(&computer));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:?}");
}

#[test]
fn a_label_has_to_fit_even_when_nothing_mounts_the_partition() {
    let data = json!({
        "action": "create", "filesystem": "vfat", "size": "1G", "label": "much too long",
    });
    let grub = json!({ "boot": { "loader": "grub" } });
    assert_eq!(
        errors_on(&new_layout("/boot/efi", &[data], &grub), &computer(&[])),
        one("label_too_long", "disk.partitions[1].label")
    );
}

#[test]
fn dotfiles_also_replace_files_in_the_kept_folder_of_1_user() {
    let changes = json!({
        "disk": { "keep": ["/home/me"] },
        "dotfiles": { "repo": "https://example.com/dotfiles", "method": "stow" },
    });
    let hardware = computer_with_home(&json!({ "path": "/home/me" }));
    let found = check_on("arch", &keep(&changes), Some(&hardware));
    assert!(
        found
            .iter()
            .any(|problem| problem.code == "dotfiles_replace_files")
    );
}
