//! Disks, encryption and dual-boot.

use super::*;

#[test]
fn warns_about_disk_names_that_can_change() {
    let mut hardware = computer(&[]);
    hardware.disks[0].path = "/dev/sda".to_owned();
    let found = check_on(
        "arch",
        &json!({ "disk": { "target": "/dev/sda" } }),
        Some(&hardware),
    );
    assert_has(
        &found,
        Severity::Warning,
        "unstable_disk_name",
        "disk.target",
    );
    let fix = found[0].fix.as_deref().unwrap();
    assert!(fix.contains(DISK), "{fix}");
}

#[test]
fn warns_when_the_disk_is_not_in_this_computer() {
    assert_warning(
        "arch",
        &json!({ "disk": { "target": "/dev/disk/by-id/other" } }),
        "disk_not_found",
        "disk.target",
    );
}

#[test]
fn the_disk_must_be_large_enough() {
    let mut hardware = computer(&[]);
    hardware.disks[0].size_bytes = 10 * GIB;
    let server = check_on("arch", &json!({}), Some(&hardware));
    assert!(server.is_empty(), "{server:#?}");
    let desktop = json!({ "desktop": { "environments": ["kde"] } });
    let found = check_on("arch", &desktop, Some(&hardware));
    assert_has(&found, Severity::Error, "disk_too_small", "disk.target");
}

#[test]
fn swap_needs_its_own_space() {
    let mut hardware = computer(&[]);
    hardware.memory_bytes = Some(8 * GIB);
    hardware.disks[0].size_bytes = 10_000_000_000;
    let with = |swap: Value| {
        check_on(
            "arch",
            &json!({ "disk": { "swap": swap } }),
            Some(&hardware),
        )
    };
    for swap in [
        json!({ "type": "partition" }),
        json!({ "type": "file" }),
        json!({ "type": "file", "size": "20G" }),
    ] {
        let found = with(swap);
        assert_has(&found, Severity::Error, "disk_too_small", "disk.target");
    }
    for swap in [
        json!({ "type": "zram" }),
        json!({ "type": "none" }),
        json!({ "type": "partition", "size": "1G" }),
    ] {
        let found = with(swap);
        assert!(found.is_empty(), "{found:#?}");
    }
}

#[test]
fn subvolumes_have_their_own_name_and_mount() {
    let with = |subvolumes: Value| {
        errors_on(
            &json!({ "disk": { "filesystem": "btrfs", "subvolumes": subvolumes } }),
            &computer(&[]),
        )
    };
    let root = json!({ "name": "@", "mount": "/" });
    let home = json!({ "name": "@home", "mount": "/home" });
    assert_eq!(with(json!([root, home])), []);
    assert_eq!(
        with(json!([root, home, { "name": "@home", "mount": "/srv" }])),
        one("duplicate_subvolume", "disk.subvolumes[2].name")
    );
    assert_eq!(
        with(json!([root, home, { "name": "@other", "mount": "/home/" }])),
        one("duplicate_mount", "disk.subvolumes[2].mount")
    );
}

#[test]
fn warns_about_little_memory() {
    let mut hardware = computer(&[]);
    hardware.memory_bytes = Some(GIB);
    let found = check_on("arch", &json!({}), Some(&hardware));
    assert!(found.iter().any(|problem| problem.code == "low_memory"));
}

#[test]
fn gentoo_needs_more_memory_because_it_compiles() {
    let mut hardware = computer(&[]);
    let mut warning = |distro: &str, gibibytes: u64| {
        hardware.memory_bytes = Some(gibibytes * GIB);
        let found = check_on(distro, &json!({}), Some(&hardware));
        let warning = found
            .into_iter()
            .find(|problem| problem.code == "low_memory");
        warning.map(|problem| problem.message)
    };
    let message = "Compiling packages for Gentoo needs 4 GB of memory, and this computer has less.";
    assert_eq!(warning("gentoo", 2).as_deref(), Some(message));
    assert_eq!(warning("gentoo", 4), None);
    assert_eq!(warning("arch", 2), None);
}

#[test]
fn subvolumes_need_btrfs() {
    let subvolumes = |filesystem: &str| json!({ "disk": { "filesystem": filesystem, "subvolumes": [{ "name": "@", "mount": "/" }] } });
    assert_error(
        "arch",
        &subvolumes("ext4"),
        "needs_btrfs",
        "disk.subvolumes",
    );
    assert_fine("arch", &subvolumes("btrfs"));
}

#[test]
fn snapper_needs_btrfs() {
    assert_error(
        "arch",
        &json!({ "snapshots": { "tool": "snapper" } }),
        "needs_btrfs",
        "snapshots.tool",
    );
}

#[test]
fn the_system_cannot_be_installed_on_fat() {
    assert_error(
        "arch",
        &json!({ "disk": { "filesystem": "vfat" } }),
        "unusable_filesystem",
        "disk.filesystem",
    );
}

#[test]
fn raid_must_fit_the_disks_and_filesystem() {
    let raid = |filesystem: &str, backend: &str, disk: &str| {
        json!({ "disk": { "filesystem": filesystem, "raid": {
            "level": "raid1", "backend": backend, "disks": [disk, "/dev/disk/by-id/b"],
        } } })
    };
    assert_error(
        "arch",
        &raid("ext4", "native", DISK),
        "no_native_raid",
        "disk.raid.backend",
    );
    assert_error(
        "arch",
        &raid("btrfs", "native", "/dev/disk/by-id/a"),
        "target_not_in_raid",
        "disk.raid.disks",
    );
    let mut hardware = computer(&[]);
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    for target in [DISK, "/dev/nvme0n1"] {
        assert_eq!(
            errors_on(&raid("btrfs", "native", target), &hardware),
            [],
            "{target}"
        );
    }
}

/// Checks that a config has no errors. Warnings are fine.
#[track_caller]
fn assert_valid(distro: &str, changes: &Value) {
    let mut hardware = computer(&[]);
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    let found = check_on(distro, changes, Some(&hardware));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:#?}");
}

#[test]
fn only_grub_starts_an_array_on_old_computers() {
    let limine =
        |firmware: &str| raid1(&json!({ "boot": { "firmware": firmware, "loader": "limine" } }));
    assert_error("arch", &limine("bios"), "raid_needs_grub", "boot.loader");
    assert_valid("arch", &limine("uefi"));
    let grub = raid1(&json!({ "boot": { "firmware": "bios", "loader": "grub" } }));
    assert_valid("arch", &grub);
}

#[test]
fn btrfs_cannot_combine_everything_itself() {
    let native = |changes: &Value| {
        let disk = json!({ "disk": { "filesystem": "btrfs", "raid": { "backend": "native" } } });
        raid1(&merged(disk, changes))
    };
    let encrypted = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
    assert_error(
        "arch",
        &native(&encrypted),
        "native_raid_not_encrypted",
        "disk.raid.backend",
    );
    let swap = json!({ "disk": { "swap": { "type": "file", "size": "2G" } } });
    assert_error(
        "arch",
        &native(&swap),
        "swap_file_on_native_raid",
        "disk.swap.type",
    );
    assert_warning(
        "arch",
        &native(&json!({})),
        "native_raid_needs_every_disk",
        "disk.raid.backend",
    );
    assert_valid("arch", &raid1(&encrypted));
}

#[test]
fn raid0_says_that_1_disk_can_lose_everything() {
    let raid0 = raid1(&json!({ "disk": { "raid": { "level": "raid0" } } }));
    assert_warning("arch", &raid0, "raid0_has_no_copy", "disk.raid.level");
}

#[test]
fn a_small_disk_limits_the_whole_array() {
    let mut hardware = computer(&[]);
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    hardware.disks[1].size_bytes = 5_000_000_000;
    assert_eq!(
        errors_on(&raid1(&json!({})), &hardware),
        one("disk_too_small", "disk.raid.disks")
    );
    // Together, they have room.
    let raid0 = raid1(&json!({ "disk": { "raid": { "level": "raid0" } } }));
    assert_eq!(errors_on(&raid0, &hardware), []);
}

#[test]
fn raid_needs_different_whole_disks_that_exist() {
    let mut hardware = windows_computer("ntfs");
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    let part = format!("{DISK}-part2");
    for (member, code) in [
        ("/dev/nvme0n1", "duplicate_disk"),
        (part.as_str(), "raid_disk_is_a_partition"),
        ("/dev/disk/by-id/missing", "raid_disk_not_found"),
    ] {
        let raid = json!({ "disk": { "raid": {
            "level": "raid1", "disks": [DISK, "/dev/disk/by-id/b", member],
        } } });
        assert_eq!(
            errors_on(&raid, &hardware),
            one(code, "disk.raid.disks[2]"),
            "{member}"
        );
    }
}

#[test]
fn a_manual_layout_needs_one_root_partition() {
    let layout =
        |partitions: Value| json!({ "disk": { "scheme": "manual", "partitions": partitions } });
    assert_error(
        "arch",
        &layout(json!([{ "action": "create", "mount": "/home" }])),
        "no_root_partition",
        "disk.partitions",
    );
    assert_error(
        "arch",
        &layout(json!([
            { "action": "create", "mount": "/", "size": "20G" },
            { "action": "create", "mount": "/" },
        ])),
        "duplicate_mount",
        "disk.partitions[1].mount",
    );
}

#[test]
fn partitions_have_their_own_mount() {
    let partitions = json!([
        { "action": "create", "mount": "/", "size": "20G" },
        { "action": "create", "mount": "/home", "size": "20G" },
        { "action": "create", "mount": "/home/" },
    ]);
    assert_error(
        "arch",
        &json!({ "disk": { "scheme": "manual", "partitions": partitions } }),
        "duplicate_mount",
        "disk.partitions[2].mount",
    );
}

#[test]
fn a_manual_layout_has_the_partitions_that_the_bootloader_needs() {
    let grub = json!({ "boot": { "loader": "grub" } });
    let systemd = json!({ "boot": { "loader": "systemd-boot" } });
    let refind = json!({ "boot": { "loader": "refind" } });
    let stub = json!({ "boot": { "loader": "efi-stub" } });
    for (distro, esp, other, is_fine) in [
        ("arch", "/boot/efi", &grub, true),
        ("arch", "/boot", &grub, false),
        ("arch", "/efi", &grub, false),
        ("arch", "/boot", &systemd, true),
        ("arch", "/boot/efi", &systemd, false),
        ("fedora", "/boot/efi", &systemd, true),
        ("fedora", "/boot", &systemd, false),
        ("arch", "/boot", &refind, true),
        ("arch", "/boot/efi", &refind, false),
        ("fedora", "/boot/efi", &refind, true),
        ("arch", "/boot", &stub, true),
        ("arch", "/boot/efi", &stub, false),
    ] {
        let found = check_on(distro, &new_layout(esp, &[], other), Some(&computer(&[])));
        let has_error = found
            .iter()
            .any(|problem| problem.code == "other_efi_mount");
        assert_eq!(!has_error, is_fine, "{distro} {esp} {found:#?}");
    }
}

#[test]
fn grub_cannot_read_kernels_from_an_encrypted_root_partition() {
    let encrypted = json!({
        "boot": { "loader": "grub" },
        "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
    });
    assert_eq!(
        errors_on(&new_layout("/boot/efi", &[], &encrypted), &computer(&[])),
        one("no_boot_partition", "disk.partitions")
    );
    let boot = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    let layout = new_layout("/boot/efi", &[boot], &encrypted);
    assert_eq!(errors_on(&layout, &computer(&[])), []);
}

#[test]
fn only_1_new_partition_on_a_disk_gets_the_remaining_space() {
    let home = json!({ "action": "create", "mount": "/home", "filesystem": "ext4" });
    assert_eq!(
        errors_on(
            &new_layout(
                "/boot/efi",
                std::slice::from_ref(&home),
                &json!({ "boot": { "loader": "grub" } })
            ),
            &computer(&[])
        ),
        one("several_without_size", "disk.partitions[2].size")
    );
    let mut hardware = computer(&[]);
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    let mut home = home;
    home["disk"] = json!("/dev/disk/by-id/b");
    let layout = new_layout(
        "/boot/efi",
        &[home],
        &json!({ "boot": { "loader": "grub" } }),
    );
    assert_eq!(errors_on(&layout, &hardware), []);
}

#[test]
fn a_kept_partition_needs_a_filesystem_that_can_be_mounted() {
    let keep = |changes: Value| {
        let mut home = json!({ "action": "keep", "mount": "/data", "device": "/dev/nvme0n1p2" });
        json_patch::merge(&mut home, &changes);
        manual(&[
            home,
            json!({ "action": "create", "mount": "/", "filesystem": "ext4", "size": "50G" }),
        ])
    };
    for (filesystem, changes, code) in [
        ("ext4", json!({}), None),
        ("ntfs", json!({}), Some("unusable_filesystem")),
        (
            "ext4",
            json!({ "filesystem": "xfs" }),
            Some("other_filesystem"),
        ),
        (
            "crypto_LUKS",
            json!({ "filesystem": "ext4" }),
            Some("needs_encryption"),
        ),
    ] {
        let found = errors_on(&keep(changes), &windows_computer(filesystem));
        let codes: Vec<_> = found.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, Vec::from_iter(code), "{filesystem}");
    }
    // Only opening it would tell what's inside.
    let boot = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    let mut layout = keep(json!({}));
    layout["disk"]["partitions"]
        .as_array_mut()
        .unwrap()
        .push(boot);
    layout["encryption"] = json!({ "luks": true, "passphrase": { "secret": "disk" } });
    assert_eq!(
        errors_on(&layout, &windows_computer("crypto_LUKS")),
        one("missing_field", "disk.partitions[1].filesystem")
    );
}

#[test]
fn existing_partitions_need_their_device() {
    assert_error(
        "arch",
        &json!({ "disk": { "partitions": [
            { "action": "create", "mount": "/" },
            { "action": "format", "mount": "/home" },
        ] } }),
        "missing_field",
        "disk.partitions[1].device",
    );
}

#[test]
fn partitions_are_only_used_in_a_manual_layout() {
    assert_error(
        "arch",
        &json!({ "disk": { "scheme": "auto", "partitions": [{ "action": "create", "mount": "/" }] } }),
        "needs_manual_layout",
        "disk.partitions",
    );
}

#[test]
fn unlock_methods_need_encryption() {
    assert_error(
        "arch",
        &json!({ "encryption": { "unlock": ["passphrase"] } }),
        "needs_encryption",
        "encryption.unlock",
    );
}

#[test]
fn encryption_settings_are_not_ignored_without_encryption() {
    for (field, value) in [
        ("passphrase", json!({ "secret": "disk" })),
        ("keyfile", json!({ "secret": "disk_key" })),
        ("tpm2_pcrs", json!([7])),
        ("recovery_key", json!(true)),
        ("encrypted_boot", json!(true)),
    ] {
        assert_eq!(
            errors_on(&json!({ "encryption": { field: value } }), &computer(&[])),
            one("needs_encryption", &format!("encryption.{field}"))
        );
    }
    assert_fine(
        "arch",
        &json!({ "encryption": { "recovery_key": false, "encrypted_boot": false } }),
    );
}

#[test]
fn an_encrypted_disk_needs_a_way_to_unlock_it() {
    assert_error(
        "arch",
        &json!({ "encryption": { "luks": true, "unlock": [] } }),
        "no_unlock_method",
        "encryption.unlock",
    );
}

#[test]
fn an_encrypted_boot_partition_must_be_new_and_readable() {
    let layout = |boot: Value| {
        json!({
            "encryption": { "luks": true, "encrypted_boot": true },
            "disk": { "scheme": "manual", "partitions": [
                { "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" },
                { "action": "create", "mount": "/", "filesystem": "ext4", "size": "50G" },
                boot,
            ] },
        })
    };
    let hardware = windows_computer("ext4");
    for boot in [
        json!({ "action": "create", "mount": "/boot", "filesystem": "vfat", "size": "1G" }),
        json!({ "action": "keep", "mount": "/boot", "device": "/dev/nvme0n1p2" }),
    ] {
        assert_eq!(
            errors_on(&layout(boot), &hardware),
            one("boot_cannot_be_encrypted", "disk.partitions[2]")
        );
    }
    let ext4 = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    assert_eq!(errors_on(&layout(ext4), &hardware), []);
}

#[test]
fn warns_without_a_way_back_in() {
    let tpm = |recovery: bool| json!({ "encryption": { "luks": true, "unlock": ["tpm2"], "recovery_key": recovery } });
    assert_warning("arch", &tpm(false), "no_backup_unlock", "encryption.unlock");
    assert_fine("arch", &tpm(true));
}

#[test]
fn tpm2_unlock_needs_the_chip() {
    let mut hardware = computer(&[]);
    hardware.tpm2 = false;
    let found = check_on(
        "arch",
        &json!({ "encryption": { "luks": true, "unlock": ["tpm2", "passphrase"] } }),
        Some(&hardware),
    );
    assert_has(&found, Severity::Error, "no_tpm2", "encryption.unlock");
}

#[test]
fn hibernation_needs_swap_on_the_disk() {
    let hibernation =
        |swap: Value| json!({ "disk": { "swap": swap }, "encryption": { "hibernation": true } });
    for swap in [
        Value::Null,
        json!({ "type": "zram" }),
        json!({ "type": "none" }),
        json!({ "type": "file" }),
    ] {
        assert_error(
            "arch",
            &hibernation(swap),
            "hibernation_needs_swap",
            "encryption.hibernation",
        );
    }
    assert_fine("arch", &hibernation(json!({ "type": "partition" })));
}

#[test]
fn encrypted_homes_need_a_filesystem_and_passwords() {
    let config = |filesystem: &str, account: Value| {
        json!({
            "disk": { "filesystem": filesystem },
            "encryption": { "home": "fscrypt" },
            "users": { "accounts": [account] },
        })
    };
    let ana = json!({ "name": "ana", "password": { "secret": "ana" } });
    assert_fine("debian", &config("ext4", ana.clone()));
    assert_error(
        "debian",
        &config("btrfs", ana),
        "conflict",
        "encryption.home",
    );
    assert_error(
        "debian",
        &config("ext4", json!({ "name": "ana" })),
        "missing_field",
        "users.accounts[0].password",
    );
    let kept = json!({
        "disk": { "scheme": "manual", "filesystem": "ext4", "partitions": [
            { "action": "create", "size": "1G", "filesystem": "vfat", "mount": "/boot/efi" },
            { "action": "create", "size": "40G", "filesystem": "ext4", "mount": "/" },
            { "action": "keep", "device": "/dev/sdb1", "mount": "/home" },
        ] },
        "encryption": { "home": "fscrypt" },
        "users": { "accounts": [{ "name": "ana", "password": { "secret": "ana" } }] },
    });
    assert_error("debian", &kept, "conflict", "encryption.home");
}

#[test]
fn hibernation_on_an_encrypted_disk_needs_lvm() {
    let config = |lvm: bool| {
        json!({
            "disk": { "swap": { "type": "partition" }, "lvm": lvm },
            "encryption": { "luks": true, "hibernation": true },
        })
    };
    assert_error(
        "arch",
        &config(false),
        "hibernation_needs_lvm",
        "encryption.hibernation",
    );
    assert_fine("arch", &config(true));
}

#[test]
fn dual_boot_needs_its_disk_layout() {
    assert_error(
        "arch",
        &json!({ "disk": { "scheme": "auto" }, "dual_boot": { "system": "windows" } }),
        "would_erase_other_system",
        "disk.scheme",
    );
}

#[test]
fn bitlocker_cannot_be_shrunk_from_linux() {
    let shrink = json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } });
    let locked = check_on("arch", &shrink, Some(&windows_computer("BitLocker")));
    assert_has(
        &locked,
        Severity::Error,
        "bitlocker",
        "dual_boot.linux_size",
    );
    // Its partition stays as it is, but Windows notices the new bootloader.
    let kept = json!({ "dual_boot": { "system": "windows" } });
    let kept = check_on("arch", &kept, Some(&windows_computer("BitLocker")));
    assert_has(&kept, Severity::Warning, "bitlocker", "dual_boot.system");
    assert!(!kept.iter().any(Diagnostic::is_error), "{kept:#?}");
    let open = check_on("arch", &shrink, Some(&windows_computer("ntfs")));
    assert!(!open.iter().any(Diagnostic::is_error), "{open:#?}");
}
