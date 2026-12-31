//! One test for each validation rule.

mod common;

use common::{
    DISK, GIB, MACOS_BYTES, add_disk, computer, config, mac, manual, t2_mac, windows_computer,
};
use jiff::civil::{Date, date};
use serde_json::{Value, json};
use tuxsculpt::{
    config::{
        storage::{DiskScheme, OtherSystem},
        system::Firmware,
    },
    detect::{Hardware, Host},
    diagnostic::{Diagnostic, Severity},
    resolve::resolve,
    validate::validate,
};

const TODAY: Date = date(2026, 12, 17);

fn check_on(distro: &str, changes: &Value, hardware: Option<&Hardware>) -> Vec<Diagnostic> {
    validate(&config(distro, changes), hardware, TODAY)
}

fn check(distro: &str, changes: &Value) -> Vec<Diagnostic> {
    check_on(distro, changes, Some(&computer(&[])))
}

#[track_caller]
fn assert_has(found: &[Diagnostic], severity: Severity, code: &str, path: &str) {
    assert!(
        found.iter().any(|problem| problem.severity == severity
            && problem.code == code
            && problem.path.as_deref() == Some(path)),
        "no {severity:?} {code} at {path} in {found:#?}"
    );
}

#[track_caller]
fn assert_error(distro: &str, changes: &Value, code: &str, path: &str) {
    assert_has(&check(distro, changes), Severity::Error, code, path);
}

#[track_caller]
fn assert_warning(distro: &str, changes: &Value, code: &str, path: &str) {
    assert_has(&check(distro, changes), Severity::Warning, code, path);
}

#[track_caller]
fn assert_fine(distro: &str, changes: &Value) {
    let found = check(distro, changes);
    assert!(found.is_empty(), "{distro} {changes}: {found:#?}");
}

#[test]
fn a_small_config_is_fine_on_every_distro() {
    for distro in ["arch", "debian", "ubuntu", "fedora", "alpine"] {
        assert_fine(distro, &json!({}));
    }
    // The firmware of most computers isn't free software, so Gentoo asks about its license.
    let accepted = json!({ "gentoo": { "accept_licenses": ["linux-fw-redistributable"] } });
    assert_fine("gentoo", &accepted);
}

#[test]
fn every_error_says_how_to_fix_it() {
    let found = check(
        "alpine",
        &json!({
            "init": "systemd",
            "boot": { "firmware": "bios", "loader": "refind", "secure_boot": "shim" },
            "apps": { "catalog": ["docker-desktop", "nope"] },
            "distro": { "release": "3.21" },
            "graphics": { "compute": ["cuda"] },
        }),
    );
    assert!(found.len() >= 6, "{found:#?}");
    for problem in found {
        assert!(problem.fix.is_some(), "{problem:#?}");
        assert!(problem.message.ends_with('.'), "{problem:#?}");
    }
}

// --- What an install needs ---

#[test]
fn needs_a_distro_and_a_disk() {
    let found = validate(&serde_json::from_value(json!({})).unwrap(), None, TODAY);
    assert_has(&found, Severity::Error, "missing_field", "distro.name");
    assert_has(&found, Severity::Error, "missing_field", "disk.target");
}

#[test]
fn sections_need_their_main_fields() {
    for (changes, path) in [
        (json!({ "disk": { "target": "image" } }), "disk.image.path"),
        (
            json!({ "disk": { "target": "image", "image": { "path": "a" } } }),
            "disk.image.size",
        ),
        (
            json!({ "disk": { "raid": { "level": "raid1" } } }),
            "disk.raid.disks",
        ),
        (
            json!({ "disk": { "raid": { "disks": [DISK, "/dev/disk/by-id/b"] } } }),
            "disk.raid.level",
        ),
        (json!({ "dotfiles": { "method": "stow" } }), "dotfiles.repo"),
        (
            json!({ "dotfiles": { "repo": "https://example.com/d" } }),
            "dotfiles.user",
        ),
        (
            json!({ "apps": { "git": { "name": "Ada" } } }),
            "apps.git.user",
        ),
        (
            json!({ "apps": { "git": { "user": "me", "signing": "gpg" } } }),
            "apps.git.gpg_key_id",
        ),
        (
            json!({ "locale": { "input_method": { "engines": ["mozc"] } } }),
            "locale.input_method.framework",
        ),
        (
            json!({ "dual_boot": { "linux_size": "100G" } }),
            "dual_boot.system",
        ),
        (
            json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "transport": "obfs4" } } }),
            "privacy.tor_bridges.lines",
        ),
        (json!({ "kernel": { "build": "source" } }), "kernel.version"),
        (
            json!({ "encryption": { "luks": true, "unlock": ["keyfile"] } }),
            "encryption.keyfile",
        ),
    ] {
        assert_error("arch", &changes, "missing_field", path);
    }
}

#[test]
fn warns_when_nobody_can_sign_in() {
    assert_warning(
        "arch",
        &json!({ "users": { "accounts": null } }),
        "no_users",
        "users.accounts",
    );
}

#[test]
fn users_named_elsewhere_must_exist() {
    assert_error(
        "arch",
        &json!({ "dotfiles": { "repo": "https://example.com/d", "user": "ada" } }),
        "unknown_user",
        "dotfiles.user",
    );
    assert_error(
        "arch",
        &json!({ "apps": { "git": { "user": "ada" } } }),
        "unknown_user",
        "apps.git.user",
    );
    let owned_by = |owner: &str| {
        let file = json!({ "source": "a", "destination": "/srv/a", "owner": owner });
        json!({ "post_install": { "files": [file] } })
    };
    assert_error(
        "arch",
        &owned_by("ada"),
        "unknown_user",
        "post_install.files[0].owner",
    );
    for owner in ["me", "root", "http"] {
        assert_fine("arch", &owned_by(owner));
    }
}

// --- Distro ---

#[test]
fn the_release_must_exist() {
    assert_error(
        "debian",
        &json!({ "distro": { "release": "99" } }),
        "unknown_release",
        "distro.release",
    );
    assert_error(
        "arch",
        &json!({ "distro": { "release": "2026" } }),
        "unknown_release",
        "distro.release",
    );
}

#[test]
fn ended_releases_need_consent() {
    let ended = |allow: bool| json!({ "distro": { "release": "43", "allow_unsupported": allow } });
    assert_error("fedora", &ended(false), "release_ended", "distro.release");
    assert_warning("fedora", &ended(true), "release_ended", "distro.release");
}

#[test]
fn warns_6_months_before_a_release_ends() {
    // Fedora 44 ends on 2027-06-02.
    assert_warning(
        "fedora",
        &json!({ "distro": { "release": "44" } }),
        "release_ends_soon",
        "distro.release",
    );
}

#[test]
fn the_c_library_is_fixed_by_the_distro() {
    assert_error(
        "alpine",
        &json!({ "system_libs": { "libc": "glibc" } }),
        "wrong_libc",
        "system_libs.libc",
    );
    assert_fine("alpine", &json!({ "system_libs": { "libc": "musl" } }));
}

// --- Init ---

#[test]
fn the_init_system_must_be_on_the_distro() {
    for (distro, init) in [
        ("ubuntu", "openrc"),
        ("fedora", "runit"),
        ("debian", "s6"),
        ("alpine", "systemd"),
        ("alpine", "dinit"),
    ] {
        assert_error(distro, &json!({ "init": init }), "unavailable", "init");
    }
}

#[test]
fn warns_about_experimental_init_systems() {
    for (distro, init) in [("debian", "openrc"), ("alpine", "runit"), ("alpine", "s6")] {
        assert_warning(distro, &json!({ "init": init }), "experimental", "init");
    }
}

#[test]
fn alpine_s_window_managers_without_a_usable_config_are_unavailable() {
    for environment in ["hyprland", "niri", "river"] {
        assert_error(
            "alpine",
            &json!({ "desktop": { "environments": [environment] } }),
            "unavailable",
            "desktop.environments[0]",
        );
    }
}

#[test]
fn some_features_need_systemd() {
    for (changes, path) in [
        (
            json!({ "boot": { "loader": "systemd-boot" } }),
            "boot.loader",
        ),
        (
            json!({ "encryption": { "luks": true, "unlock": ["tpm2", "passphrase"] } }),
            "encryption.unlock",
        ),
        (
            json!({ "encryption": { "home": "systemd-homed" } }),
            "encryption.home",
        ),
        (
            json!({ "network": { "manager": "systemd-networkd" } }),
            "network.manager",
        ),
    ] {
        let mut changes = changes;
        changes["init"] = json!("openrc");
        assert_error("debian", &changes, "needs_systemd", path);
    }
}

// --- Kernel ---

#[test]
fn the_kernel_must_be_on_the_distro() {
    for (distro, kernel) in [
        ("debian", json!({ "variant": "zen" })),
        ("fedora", json!({ "variant": "lts" })),
        ("arch", json!({ "source": "backports" })),
    ] {
        let found = check(distro, &json!({ "kernel": kernel }));
        assert!(
            found
                .iter()
                .any(|problem| problem.code == "unavailable" && problem.is_error()),
            "{distro} {kernel}: {found:#?}"
        );
    }
    assert_error(
        "arch",
        &json!({ "kernel": { "variant": "fastest" } }),
        "unknown_id",
        "kernel.variant",
    );
}

#[test]
fn a_version_can_only_be_pinned_where_old_ones_are_kept() {
    assert_error(
        "arch",
        &json!({ "kernel": { "version": "6.12.8" } }),
        "version_not_kept",
        "kernel.version",
    );
    let mainline = check(
        "ubuntu",
        &json!({ "kernel": { "source": "mainline", "version": "6.12.8" } }),
    );
    assert!(!mainline.iter().any(Diagnostic::is_error), "{mainline:#?}");
}

#[test]
fn warns_about_a_source_kernel_without_a_fallback() {
    assert_warning(
        "arch",
        &json!({ "kernel": { "build": "source", "version": "6.12.8", "fallback_kernel": false } }),
        "no_fallback_kernel",
        "kernel.fallback_kernel",
    );
}

#[test]
fn a_kernel_for_another_computer_needs_all_its_modules() {
    let localmod = json!({
        "disk": { "target": "/dev/disk/by-id/other" },
        "kernel": { "build": "source", "version": "6.12.8", "config": { "base": "localmodconfig" } },
    });
    assert_error(
        "arch",
        &localmod,
        "needs_this_computer",
        "kernel.config.base",
    );
}

#[test]
fn the_kernel_config_base_must_be_known_or_a_path() {
    let base = |base: &str| json!({ "kernel": { "build": "source", "version": "6.12.8", "config": { "base": base } } });
    assert_error(
        "arch",
        &base("defconfg"),
        "unknown_id",
        "kernel.config.base",
    );
    let found = check("arch", &base("./my.config"));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:#?}");
}

fn source_kernel(changes: &Value) -> Value {
    let mut kernel = json!({ "build": "source", "version": "6.12.8" });
    json_patch::merge(&mut kernel, changes);
    json!({ "kernel": kernel })
}

#[test]
fn a_compiled_kernel_needs_a_released_version_that_can_be_packaged() {
    for version in ["6.12", "6.12.8", "7.3.11", "10.0"] {
        let found = check("arch", &source_kernel(&json!({ "version": version })));
        assert!(!found.iter().any(Diagnostic::is_error), "{found:#?}");
    }
    for version in [
        "6.11.9", "5.15.227", "7.4-rc1", "v7.3", "7", "7.3.11.1", "latest", "7.3 ", "7.3.0", "7.03",
    ] {
        assert_error(
            "arch",
            &source_kernel(&json!({ "version": version })),
            "invalid_version",
            "kernel.version",
        );
    }
}

#[test]
fn a_compiled_kernel_can_come_from_a_git_repository() {
    let from =
        |from: &str, version: &str| source_kernel(&json!({ "from": from, "version": version }));
    let fork = "https://example.com/linux.git";
    let found = check("arch", &from(fork, "my/branch-7.4"));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:#?}");
    for version in ["-x", "a b", "a..b", ""] {
        assert_error(
            "arch",
            &from(fork, version),
            "invalid_version",
            "kernel.version",
        );
    }
    for source in [
        "http://example.com/linux.git",
        "linux-next",
        "git@example.com:linux",
    ] {
        assert_error(
            "arch",
            &from(source, "7.4"),
            "invalid_source",
            "kernel.from",
        );
    }
}

#[test]
fn says_what_compiling_a_kernel_costs() {
    let cost = |changes: &Value, hardware: Option<&Hardware>| {
        let found = check_on("arch", &source_kernel(changes), hardware);
        let cost = found
            .into_iter()
            .find(|problem| problem.code == "compiles_kernel");
        cost.unwrap().message
    };
    let mut hardware = computer(&[]);
    hardware.cpu.threads = 8;
    let all = cost(&json!({}), Some(&hardware));
    assert!(
        all.contains("25 GB") && all.contains("about 70 minutes"),
        "{all}"
    );
    let slow = cost(&json!({ "jobs": 1 }), Some(&hardware));
    assert!(slow.contains("about 9 hours"), "{slow}");
    let local = cost(
        &json!({ "config": { "base": "localmodconfig" } }),
        Some(&hardware),
    );
    assert!(
        local.contains("10 GB") && local.contains("about 10 minutes"),
        "{local}"
    );
    let unknown = cost(&json!({}), None);
    assert!(
        !unknown.contains("minutes") && !unknown.contains("hours"),
        "{unknown}"
    );
}

#[test]
fn warns_when_compiling_a_kernel_needs_more_memory() {
    let mut hardware = computer(&[]);
    hardware.memory_bytes = Some(8 * GIB);
    let check = |jobs: u16| {
        check_on(
            "arch",
            &source_kernel(&json!({ "jobs": jobs })),
            Some(&hardware),
        )
    };
    assert_has(
        &check(16),
        Severity::Warning,
        "little_memory",
        "kernel.jobs",
    );
    assert!(
        !check(8)
            .iter()
            .any(|problem| problem.code == "little_memory")
    );
}

#[test]
fn a_kernel_with_only_the_drivers_in_use_is_for_this_computer() {
    let local = json!({ "config": { "base": "localmodconfig" } });
    assert_warning(
        "arch",
        &source_kernel(&local),
        "only_drivers_in_use",
        "kernel.config.base",
    );
    let mut image = source_kernel(&local);
    image["disk"] = json!({ "target": "image", "image": { "size": "64G" } });
    assert_error("arch", &image, "needs_this_computer", "kernel.config.base");
}

// --- Boot ---

#[test]
fn some_bootloaders_need_uefi() {
    for loader in ["systemd-boot", "refind", "efi-stub"] {
        assert_error(
            "arch",
            &json!({ "boot": { "firmware": "bios", "loader": loader } }),
            "needs_uefi",
            "boot.loader",
        );
    }
    for loader in ["grub", "limine"] {
        assert_fine(
            "arch",
            &json!({ "boot": { "firmware": "bios", "loader": loader } }),
        );
    }
}

#[test]
fn secure_boot_needs_uefi() {
    assert_error(
        "debian",
        &json!({ "boot": { "firmware": "bios", "secure_boot": "shim" } }),
        "needs_uefi",
        "boot.secure_boot",
    );
}

#[test]
fn shim_only_works_with_grub() {
    assert_error(
        "debian",
        &json!({ "boot": { "loader": "limine", "secure_boot": "shim" } }),
        "shim_needs_grub",
        "boot.secure_boot",
    );
}

#[test]
fn secure_boot_blocks_what_the_distro_did_not_sign() {
    let shim = |changes: Value| {
        let mut config = json!({ "boot": { "secure_boot": "shim" } });
        json_patch::merge(&mut config, &changes);
        config
    };
    assert_fine("fedora", &shim(json!({})));
    let xanmod = shim(json!({ "kernel": { "source": "xanmod" } }));
    assert_error("debian", &xanmod, "not_signed", "kernel.source");
    let nvidia = shim(json!({
        "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-proprietary" }] },
    }));
    let hardware = computer(&["10de:2684"]);
    let found = check_on("debian", &nvidia, Some(&hardware));
    assert_has(
        &found,
        Severity::Error,
        "not_signed",
        "graphics.gpus[0].driver",
    );
    assert_error("arch", &shim(json!({})), "unavailable", "boot.secure_boot");
}

#[test]
fn only_grub_reads_an_encrypted_boot() {
    let encrypted = |loader: &str| {
        json!({
            "boot": { "loader": loader },
            "encryption": { "luks": true, "unlock": ["passphrase"], "encrypted_boot": true },
        })
    };
    assert_error(
        "arch",
        &encrypted("limine"),
        "boot_cannot_be_encrypted",
        "encryption.encrypted_boot",
    );
    assert_warning(
        "arch",
        &encrypted("grub"),
        "slow_unlock",
        "encryption.encrypted_boot",
    );
}

#[test]
fn snapshot_boot_entries_need_support() {
    let snapshots = |loader: &str| {
        json!({
            "disk": { "filesystem": "btrfs" },
            "boot": { "loader": loader },
            "snapshots": { "tool": "snapper", "boot_entries": true },
        })
    };
    assert_fine("arch", &snapshots("grub"));
    assert_error(
        "arch",
        &snapshots("systemd-boot"),
        "no_snapshot_entries",
        "snapshots.boot_entries",
    );
    assert_error(
        "debian",
        &snapshots("grub"),
        "no_snapshot_entries",
        "snapshots.boot_entries",
    );
}

// --- Disks ---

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

fn raid1(changes: &Value) -> Value {
    let raid = json!({ "level": "raid1", "disks": [DISK, "/dev/disk/by-id/b"] });
    merged(json!({ "disk": { "raid": raid } }), changes)
}

fn merged(mut config: Value, changes: &Value) -> Value {
    json_patch::merge(&mut config, changes);
    config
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

/// Returns a layout with a new EFI partition, `more`, and a new root partition.
fn new_layout(esp: &str, more: &[Value], other: &Value) -> Value {
    let mut partitions =
        vec![json!({ "action": "create", "mount": esp, "filesystem": "vfat", "size": "1G" })];
    partitions.extend_from_slice(more);
    partitions.push(json!({ "action": "create", "mount": "/", "filesystem": "ext4" }));
    let mut changes = json!({ "disk": { "scheme": "manual", "partitions": partitions } });
    json_patch::merge(&mut changes, other);
    changes
}

#[test]
fn a_manual_layout_has_the_partitions_that_the_bootloader_needs() {
    let grub = json!({ "boot": { "loader": "grub" } });
    let systemd = json!({ "boot": { "loader": "systemd-boot" } });
    for (distro, esp, other, is_fine) in [
        ("arch", "/boot/efi", &grub, true),
        ("arch", "/boot", &grub, false),
        ("arch", "/efi", &grub, false),
        ("arch", "/boot", &systemd, true),
        ("arch", "/boot/efi", &systemd, false),
        ("fedora", "/boot/efi", &systemd, true),
        ("fedora", "/boot", &systemd, false),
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

// --- Encryption ---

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
    ] {
        assert_error(
            "arch",
            &hibernation(swap),
            "hibernation_needs_swap",
            "encryption.hibernation",
        );
    }
    assert_fine("arch", &hibernation(json!({ "type": "file" })));
}

// --- Dual-boot ---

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

// --- Graphics ---

const RTX_4090: &str = "10de:2684";
const RTX_5090: &str = "10de:2b85";
const GTX_1080: &str = "10de:1b80";
const RADEON: &str = "1002:744c";

#[track_caller]
fn assert_graphics(distro: &str, gpu: &str, graphics: &Value, code: &str, path: &str) {
    let found = check_on(
        distro,
        &json!({ "graphics": graphics }),
        Some(&computer(&[gpu])),
    );
    assert_has(&found, Severity::Error, code, path);
}

#[test]
fn nvidia_drivers_must_support_the_distro() {
    assert_graphics(
        "alpine",
        RTX_4090,
        &json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] }),
        "unavailable",
        "graphics.gpus[0].driver",
    );
    assert_graphics(
        "alpine",
        RTX_4090,
        &json!({ "policy": "proprietary" }),
        "unavailable",
        "graphics.policy",
    );
}

#[test]
fn drivers_must_support_the_gpu() {
    for (gpu, matches, driver) in [
        (GTX_1080, "nvidia", "nvidia-open"),
        (RTX_5090, "nvidia", "nvidia-proprietary"),
        (RTX_4090, "nvidia", "mesa"),
        (RADEON, "amd", "nouveau"),
    ] {
        assert_graphics(
            "arch",
            gpu,
            &json!({ "gpus": [{ "match": matches, "driver": driver }] }),
            "driver_does_not_support_gpu",
            "graphics.gpus[0].driver",
        );
    }
}

#[test]
fn debian_needs_nvidias_repo_for_rtx_50() {
    assert_graphics(
        "debian",
        RTX_5090,
        &json!({ "policy": "proprietary" }),
        "driver_does_not_support_gpu",
        "graphics.policy",
    );
}

#[test]
fn nouveau_beside_nvidias_driver_is_refused_on_every_distro() {
    let gpus = json!({ "gpus": [
        { "match": RTX_4090, "driver": "nvidia-proprietary" },
        { "match": "10de:1380", "driver": "nouveau" },
    ] });
    for distro in ["arch", "debian", "ubuntu", "fedora"] {
        let mut changes = json!({ "graphics": gpus });
        if distro == "fedora" {
            changes["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
        }
        let found = validate(&config(distro, &changes), None, TODAY);
        assert_has(
            &found,
            Severity::Error,
            "nouveau_beside_nvidia",
            "graphics.gpus[1].driver",
        );
    }
}

#[test]
fn open_source_graphics_exclude_proprietary_parts() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "compute": ["cuda"] }),
        "not_open_source",
        "graphics.compute",
    );
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] }),
        "not_open_source",
        "graphics.gpus[0].driver",
    );
}

#[test]
fn oneapi_is_refused_on_debian_with_a_reason() {
    let found = check_on(
        "debian",
        &json!({ "graphics": { "compute": ["oneapi"] } }),
        Some(&computer(&["8086:9a49"])),
    );
    let problem = found
        .iter()
        .find(|problem| problem.code == "unavailable")
        .unwrap_or_else(|| panic!("no unavailable in {found:#?}"));
    assert!(problem.message.contains("Intel"), "{problem:#?}");
}

#[test]
fn cuda_needs_an_nvidia_card() {
    assert_graphics(
        "arch",
        RADEON,
        &json!({ "compute": ["cuda"] }),
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn cuda_needs_nvidias_driver_also_for_another_computer() {
    let found = check_on(
        "fedora",
        &json!({ "graphics": {
            "gpus": [{ "match": "nvidia", "driver": "nouveau" }],
            "compute": ["cuda"],
        } }),
        None,
    );
    assert_has(
        &found,
        Severity::Error,
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn rocm_needs_an_amd_card_with_open_source_drivers_too() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "compute": ["rocm"] }),
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn a_gpu_can_only_have_one_driver() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "gpus": [
            { "match": "nvidia", "driver": "nouveau" },
            { "match": "nvidia", "driver": "nvidia-open" },
        ] }),
        "duplicate_gpu",
        "graphics.gpus[1].match",
    );
}

#[test]
fn a_gpu_that_is_not_there_is_an_error_only_on_this_computer() {
    let graphics = json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] });
    assert_graphics(
        "arch",
        RADEON,
        &graphics,
        "gpu_not_found",
        "graphics.gpus[0].match",
    );
    let elsewhere = validate(
        &config("arch", &json!({ "graphics": graphics })),
        None,
        TODAY,
    );
    assert!(
        !elsewhere.iter().any(Diagnostic::is_error),
        "{elsewhere:#?}"
    );
}

#[test]
fn only_ubuntu_packages_several_driver_series() {
    let branch =
        json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open", "branch": "570" }] });
    assert_graphics(
        "arch",
        RTX_4090,
        &branch,
        "branch_unavailable",
        "graphics.gpus[0].branch",
    );
    let ubuntu = check_on(
        "ubuntu",
        &json!({ "graphics": branch }),
        Some(&computer(&[RTX_4090])),
    );
    assert!(!ubuntu.iter().any(Diagnostic::is_error), "{ubuntu:#?}");
}

#[test]
fn warns_when_drivers_cannot_be_chosen_yet() {
    let found = validate(
        &config("arch", &json!({ "desktop": { "environments": ["kde"] } })),
        None,
        TODAY,
    );
    assert_has(
        &found,
        Severity::Warning,
        "graphics_not_detected",
        "graphics",
    );
}

// --- Apps and packages ---

#[test]
fn unknown_catalog_ids_suggest_a_close_one() {
    let found = check("arch", &json!({ "apps": { "catalog": ["firefx"] } }));
    assert_has(&found, Severity::Error, "unknown_id", "apps.catalog[0]");
    assert!(found[0].fix.as_deref().unwrap().contains("\"firefox\""));
    for (changes, path) in [
        (
            json!({ "fonts": { "families": ["x9"] } }),
            "fonts.families[0]",
        ),
        (
            json!({ "dev_envs": { "envs": { "rust": { "frameworks": ["laravel"] } } } }),
            "dev_envs.envs.rust.frameworks[0]",
        ),
        (
            json!({ "privacy": { "tor": "tor-apps", "tor_apps": ["x9"] } }),
            "privacy.tor_apps[0]",
        ),
        (
            json!({ "package_management": { "third_party_repos": ["x9"] } }),
            "package_management.third_party_repos[0]",
        ),
    ] {
        assert_error("arch", &changes, "unknown_id", path);
    }
}

#[test]
fn apps_must_be_available_on_the_distro() {
    let found = check("debian", &json!({ "apps": { "catalog": ["ghostty"] } }));
    assert_has(&found, Severity::Error, "unavailable", "apps.catalog[0]");
    assert!(found[0].fix.as_deref().unwrap().contains("Arch, Ubuntu"));
}

#[test]
fn languages_from_a_version_manager_work_on_every_distro() {
    // Fedora packages neither of them.
    let envs = |manager: Value| json!({ "dev_envs": { "version_manager": manager, "envs": { "bun": {}, "kotlin": {} } } });
    assert_fine("fedora", &envs(json!("mise")));
    // Each language's own tool works there too.
    assert_fine("fedora", &envs(Value::Null));
    let found = check("fedora", &envs(json!("none")));
    assert_has(&found, Severity::Error, "unavailable", "dev_envs.envs.bun");
    assert!(found[0].fix.as_deref().unwrap().contains("\"mise\""));
}

#[test]
fn a_tool_that_nothing_packages_needs_a_version_manager() {
    let kotlin = |manager: &str| json!({ "dev_envs": { "version_manager": manager, "envs": { "java": {}, "kotlin": { "tools": ["kotlin-lsp"] } } } });
    let path = "dev_envs.envs.kotlin.tools[0]";
    assert_error("arch", &kotlin("none"), "unavailable", path);
    assert_fine("arch", &kotlin("mise"));

    let zig = |manager: &str| {
        json!({
            "distro": { "name": "ubuntu", "release": "24.04" },
            "dev_envs": { "version_manager": manager, "envs": { "zig": {} } },
        })
    };
    assert_error("ubuntu", &zig("none"), "unavailable", "dev_envs.envs.zig");
    assert_fine("ubuntu", &zig("native"));
}

#[test]
fn versions_of_languages_are_checked() {
    let env = |manager: &str, name: &str, env: Value| json!({ "dev_envs": { "version_manager": manager, "envs": { name: env } } });
    for version in ["21; reboot", "--help", "1 2", ""] {
        let changes = env("mise", "go", json!({ "version": version }));
        let path = "dev_envs.envs.go.version";
        assert_error("arch", &changes, "invalid_version", path);
    }
    assert_fine("arch", &env("mise", "node", json!({ "version": "lts" })));
    let java = env("mise", "java", json!({ "version": "lts" }));
    assert_error(
        "arch",
        &java,
        "invalid_version",
        "dev_envs.envs.java.version",
    );
    let both = env(
        "native",
        "rust",
        json!({ "version": "1.90", "toolchain": "stable" }),
    );
    assert_error("arch", &both, "conflict", "dev_envs.envs.rust.toolchain");
    // The distro decides.
    let ruby = env("none", "ruby", json!({ "version": "3.4" }));
    assert_warning(
        "arch",
        &ruby,
        "version_not_used",
        "dev_envs.envs.ruby.version",
    );
    let node = env("mise", "node", json!({ "version": "22" }));
    assert_warning(
        "alpine",
        &node,
        "version_not_used",
        "dev_envs.envs.node.version",
    );
}

#[test]
fn java_comes_from_1_manager() {
    let envs = |kotlin: &str| json!({ "dev_envs": { "envs": { "java": { "manager": "mise" }, "kotlin": { "manager": kotlin } } } });
    assert_error(
        "fedora",
        &envs("native"),
        "conflict",
        "dev_envs.envs.kotlin.manager",
    );
    assert_fine("fedora", &envs("mise"));
}

#[test]
fn tools_for_users_need_one() {
    let changes = json!({ "users": null, "apps": { "catalog": ["claude-code"] } });
    assert_warning("arch", &changes, "needs_user", "apps.catalog[0]");
}

#[test]
fn a_missing_language_server_is_pointed_out() {
    let changes = json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "kotlin": { "manager": "mise" } } } });
    assert_fine("arch", &changes);
    let on_alpine = json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "kotlin": {} } } });
    assert_warning(
        "alpine",
        &on_alpine,
        "no_language_server",
        "dev_envs.language_servers",
    );
}

#[test]
fn a_language_server_that_a_release_does_not_have_is_left_out() {
    let changes = json!({
        "distro": { "name": "alpine", "release": "3.22" },
        "dev_envs": { "version_manager": "none", "language_servers": true, "envs": { "dotnet": {} } },
    });
    let path = "dev_envs.language_servers";
    assert_warning("alpine", &changes, "no_language_server", path);
    let found = check("alpine", &changes);
    assert!(found.iter().all(|problem| problem.code != "unavailable"));
}

#[test]
fn a_language_server_has_to_fit_the_version() {
    let java = |env: Value| json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "java": env } } });
    let path = "dev_envs.envs.java.version";
    let chosen = java(json!({ "version": "17", "tools": ["jdtls"] }));
    assert_error("arch", &chosen, "conflict", path);
    // Without choosing it, it's left out.
    let added = java(json!({ "version": "17" }));
    let field = "dev_envs.language_servers";
    assert_warning("arch", &added, "no_language_server", field);
    assert_fine("arch", &java(json!({ "version": "21" })));
}

#[test]
fn signing_with_ssh_needs_a_key() {
    let git = |key: Value| json!({ "apps": { "git": { "user": "me", "signing": "ssh", "ssh_key": key } } });
    assert_error(
        "arch",
        &git(Value::Null),
        "missing_field",
        "apps.git.ssh_key",
    );
    assert_fine("arch", &git(json!("existing")));
}

#[test]
fn passes_on_warnings_from_the_catalog() {
    assert_warning(
        "arch",
        &json!({ "apps": { "catalog": ["lunarvim"] } }),
        "note",
        "apps.catalog[0]",
    );
}

#[test]
fn community_repos_must_be_allowed() {
    let kernel = |repos: Value| {
        json!({
            "kernel": { "source": "cachyos" },
            "package_management": { "third_party_repos": repos },
        })
    };
    assert_error(
        "arch",
        &kernel(json!([])),
        "repo_not_allowed",
        "kernel.source",
    );
    assert_fine("arch", &kernel(json!(["cachyos"])));
    // Repos from the app's own vendor don't need it.
    assert_fine("fedora", &json!({ "apps": { "catalog": ["vscode"] } }));
}

#[test]
fn only_one_neovim_distribution_fits() {
    assert_error(
        "arch",
        &json!({ "apps": { "catalog": ["lazyvim", "nvchad"] } }),
        "conflict",
        "apps.catalog[1]",
    );
    assert_error(
        "arch",
        &json!({
            "apps": { "catalog": ["lazyvim"] },
            "dotfiles": { "repo": "https://example.com/d", "user": "me", "packages": ["nvim"] },
        }),
        "conflict",
        "apps.catalog[0]",
    );
}

#[test]
fn finding_the_dotfiles_layout_needs_a_distro_that_packages_chezmoi() {
    let dotfiles = |method: Value| json!({ "dotfiles": { "repo": "https://example.com/d", "user": "me", "method": method } });
    for distro in ["debian", "ubuntu"] {
        // "auto" is the default.
        assert_error(
            distro,
            &dotfiles(Value::Null),
            "unavailable",
            "dotfiles.method",
        );
        assert_error(
            distro,
            &dotfiles(json!("auto")),
            "unavailable",
            "dotfiles.method",
        );
        for method in ["chezmoi", "stow", "yadm", "bare", "copy", "script"] {
            assert_fine(distro, &dotfiles(json!(method)));
        }
    }
    for distro in ["arch", "fedora"] {
        assert_fine(distro, &dotfiles(json!("auto")));
    }
}

#[test]
fn custom_packages_need_a_manager_the_distro_has() {
    let custom = |manager: &str| json!({ "apps": { "custom": { manager: ["htop"] } } });
    assert_error(
        "debian",
        &custom("pacman"),
        "wrong_package_manager",
        "apps.custom.pacman",
    );
    assert_fine("debian", &custom("apt"));
    assert_fine("debian", &custom("flatpak"));
}

#[test]
fn snap_needs_a_distro_that_packages_it() {
    assert_error(
        "alpine",
        &json!({ "package_management": { "snap": true } }),
        "unavailable",
        "package_management.snap",
    );
}

#[test]
fn the_aur_helper_only_works_on_arch() {
    assert_error(
        "fedora",
        &json!({ "package_management": { "aur_helper": "paru" } }),
        "unavailable",
        "package_management.aur_helper",
    );
}

// --- Privacy ---

#[test]
fn tor_for_all_traffic_excludes_what_cannot_use_it() {
    for (changes, path) in [
        (
            json!({ "gaming": { "launchers": ["steam"] } }),
            "gaming.launchers[0]",
        ),
        (
            json!({ "apps": { "catalog": ["steam"] } }),
            "apps.catalog[0]",
        ),
        (
            json!({ "apps": { "catalog": ["docker"] } }),
            "apps.catalog[0]",
        ),
        (
            json!({ "package_management": { "snap": true } }),
            "package_management.snap",
        ),
        (
            json!({ "security": { "firewall": "ufw" } }),
            "security.firewall",
        ),
    ] {
        let mut changes = changes;
        changes["privacy"] = json!({ "tor": "tor-system" });
        assert_error("ubuntu", &changes, "conflicts_with_tor", path);
    }
}

#[test]
fn apps_through_tor_need_that_level() {
    assert_error(
        "arch",
        &json!({ "apps": { "catalog": ["signal"] }, "privacy": { "tor": "tor-available", "tor_apps": ["signal"] } }),
        "needs_tor_apps",
        "privacy.tor_apps",
    );
}

#[test]
fn tor_for_chosen_apps_needs_nftables() {
    for firewall in ["ufw", "firewalld", "none"] {
        for level in ["tor-apps", "tor-system"] {
            let changes =
                json!({ "security": { "firewall": firewall }, "privacy": { "tor": level } });
            assert_error("arch", &changes, "conflicts_with_tor", "security.firewall");
        }
    }
    let changes =
        json!({ "security": { "firewall": "ufw" }, "privacy": { "tor": "tor-available" } });
    assert_fine("arch", &changes);
}

#[test]
fn printers_on_the_network_are_out_of_reach_when_all_traffic_uses_tor() {
    let changes = json!({ "printing": { "cups": true, "discovery": true }, "privacy": { "tor": "tor-system" } });
    assert_error(
        "debian",
        &changes,
        "conflicts_with_tor",
        "printing.discovery",
    );
}

#[test]
fn only_installed_apps_can_use_tor() {
    let changes = json!({ "privacy": { "tor": "tor-apps", "tor_apps": ["mpv"] } });
    assert_error("arch", &changes, "not_installed", "privacy.tor_apps[0]");
    let changes = json!({ "apps": { "catalog": ["mpv"] }, "privacy": { "tor": "tor-apps", "tor_apps": ["mpv"] } });
    assert_fine("arch", &changes);
    for app in ["docker", "steam"] {
        let changes = json!({ "apps": { "catalog": [app] }, "privacy": { "tor": "tor-apps", "tor_apps": [app] } });
        assert_error(
            "arch",
            &changes,
            "conflicts_with_tor",
            "privacy.tor_apps[0]",
        );
    }
}

#[test]
fn apps_with_an_account_know_who_uses_them() {
    let changes =
        json!({ "apps": { "catalog": ["mpv", "signal"] }, "privacy": { "tor": "tor-system" } });
    assert_warning("debian", &changes, "identifies_you", "apps.catalog[1]");
    for app in ["deepseek", "gemini", "netflix"] {
        let changes =
            json!({ "apps": { "catalog": ["firefox", app] }, "privacy": { "tor": "tor-system" } });
        assert_warning("debian", &changes, "identifies_you", "apps.catalog[1]");
    }
    let changes = json!({ "apps": { "catalog": ["chrome", "signal"] }, "privacy": { "tor": "tor-apps", "tor_apps": ["signal"] } });
    let found = check("debian", &changes);
    assert_has(
        &found,
        Severity::Warning,
        "identifies_you",
        "privacy.tor_apps[0]",
    );
    assert_eq!(found.len(), 1, "{found:#?}");
}

#[test]
fn the_clock_cannot_be_set_through_tor() {
    let changes = json!({ "locale": { "ntp": true }, "privacy": { "tor": "tor-system" } });
    assert_warning("debian", &changes, "clock_not_set", "locale.ntp");
}

#[test]
fn bridge_lines_are_for_the_chosen_transport() {
    let bridges = |transport: &str, line: &str| json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "transport": transport, "lines": [line] } } });
    let path = "privacy.tor_bridges.lines[0]";
    assert_fine(
        "debian",
        &bridges("obfs4", "obfs4 192.0.2.1:443 ABCD cert=x"),
    );
    for line in [
        "192.0.2.1:443 ABCD",
        "obfs4",
        "snowflake 192.0.2.3:80 ABCD",
        "obfs4 192.0.2.1:443\nSocksPort 0.0.0.0:9050",
    ] {
        assert_error(
            "debian",
            &bridges("obfs4", line),
            "invalid_bridge_line",
            path,
        );
    }
    let empty = json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "transport": "obfs4", "lines": [] } } });
    assert_error(
        "debian",
        &empty,
        "missing_field",
        "privacy.tor_bridges.lines",
    );
}

#[test]
fn bridges_need_tor_and_a_transport() {
    let changes = json!({ "privacy": { "tor_bridges": { "transport": "snowflake" } } });
    assert_error("debian", &changes, "needs_tor", "privacy.tor_bridges");
    let changes =
        json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "lines": ["obfs4 x y"] } } });
    assert_error(
        "debian",
        &changes,
        "missing_field",
        "privacy.tor_bridges.transport",
    );
}

/// systemd-resolved would ask Tor for the addresses that Snowflake needs before Tor can connect.
#[test]
fn snowflake_needs_its_own_way_to_look_up_names() {
    let snowflake = |manager: &str, level: &str| {
        json!({
            "network": { "manager": manager },
            "privacy": { "tor": level, "tor_bridges": { "transport": "snowflake" } },
        })
    };
    let path = "privacy.tor_bridges.transport";
    let (networkd, other) = ("systemd-networkd", "networkmanager");
    assert_error(
        "debian",
        &snowflake(networkd, "tor-system"),
        "conflicts_with_tor",
        path,
    );
    assert_error(
        "ubuntu",
        &snowflake(other, "tor-apps"),
        "conflicts_with_tor",
        path,
    );
    assert_fine("ubuntu", &snowflake(other, "tor-available"));
    assert_fine("debian", &snowflake(other, "tor-system"));
}

#[test]
fn a_random_name_replaces_the_chosen_one() {
    let changes =
        json!({ "network": { "hostname": "pc" }, "privacy": { "randomize_hostname": true } });
    assert_error("arch", &changes, "conflicting_hostname", "network.hostname");
}

#[test]
fn a_random_hardware_address_needs_a_network_manager() {
    let changes = json!({ "privacy": { "randomize_mac": true } });
    assert_error("arch", &changes, "missing_field", "network.manager");
    let changes = json!({ "network": { "manager": "systemd-networkd" }, "privacy": { "randomize_mac": true } });
    assert_fine("arch", &changes);
}

#[test]
fn gentoo_with_systemd_brings_what_sets_a_random_hardware_address() {
    let changes = |init: &str| {
        json!({
            "gentoo": { "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] },
            "init": init,
            "privacy": { "randomize_mac": true },
        })
    };
    assert_fine("gentoo", &changes("systemd"));
    assert_error(
        "gentoo",
        &changes("openrc"),
        "missing_field",
        "network.manager",
    );
}

#[test]
fn forgetting_swap_fits_the_swap_there_is() {
    let config = |forgets: &str, swap: &str, encryption: Value| json!({ "disk": { "swap": { "type": swap } }, "encryption": encryption, "privacy": { "amnesic": { "swap": forgets } } });
    let path = "privacy.amnesic.swap";
    for swap in ["partition", "file"] {
        assert_error(
            "arch",
            &config("disabled", swap, json!({})),
            "conflicting_swap",
            path,
        );
    }
    for swap in ["none", "file", "zram"] {
        assert_error(
            "arch",
            &config("random-key", swap, json!({})),
            "conflicting_swap",
            path,
        );
    }
    assert_fine("arch", &config("disabled", "zram", json!({})));
    assert_fine("arch", &config("random-key", "partition", json!({})));
    let open = json!({ "encrypted_swap": false });
    assert_error(
        "arch",
        &config("random-key", "partition", open),
        "conflicting_swap",
        path,
    );
    let hibernates = json!({ "hibernation": true });
    assert_error(
        "arch",
        &config("random-key", "partition", hibernates),
        "conflicting_swap",
        path,
    );
}

#[test]
fn swap_can_keep_what_home_folders_forget() {
    let changes = json!({ "disk": { "swap": { "type": "file" } }, "privacy": { "amnesic": { "home": "tmpfs" } } });
    assert_warning("arch", &changes, "swap_remembers", "privacy.amnesic.home");
    let encrypted = |swap: &str, encrypted_swap: bool| {
        let changes = json!({
            "disk": { "swap": { "type": swap } },
            "encryption": { "luks": true, "encrypted_swap": encrypted_swap },
            "privacy": { "amnesic": { "home": "tmpfs" } },
        });
        let found = check("arch", &changes);
        found.iter().any(|problem| problem.code == "swap_remembers")
    };
    assert!(encrypted("partition", false));
    assert!(!encrypted("partition", true));
    assert!(!encrypted("file", false));
}

#[test]
fn the_session_user_has_no_password() {
    let changes = json!({ "privacy": { "amnesic": { "home": "session-user" } } });
    assert_warning("arch", &changes, "no_password", "privacy.amnesic.home");
    let changes = json!({ "users": { "accounts": [{ "name": "amnesic" }] }, "privacy": { "amnesic": { "home": "session-user" } } });
    assert_error("arch", &changes, "duplicate_user", "users.accounts[0].name");
}

// --- Apple and other hardware ---

#[test]
fn apple_silicon_needs_fedora_and_other_arm_is_blocked() {
    let mut hardware = computer(&[]);
    hardware.cpu.architecture = "aarch64".to_owned();
    hardware.product = Some("Apple MacBook Pro (14-inch, M1 Pro, 2021)".to_owned());
    let found = check_on("arch", &json!({}), Some(&hardware));
    assert_has(&found, Severity::Error, "needs_fedora", "distro.name");
    hardware.product = Some("Raspberry Pi 5".to_owned());
    let found = check_on("fedora", &json!({}), Some(&hardware));
    assert!(
        found
            .iter()
            .any(|problem| problem.code == "unsupported_computer")
    );
}

#[track_caller]
fn check_apple_silicon(product: &str, changes: &Value) -> Vec<(Severity, &'static str, String)> {
    let found = check_on("fedora", changes, Some(&common::apple_silicon(product)));
    let found = found.into_iter();
    found
        .map(|problem| {
            let path = problem.path.unwrap_or_default();
            (problem.severity, problem.code, path)
        })
        .collect()
}

const M2: &str = "Apple MacBook Air (13-inch, M2, 2022)";
const M3: &str = "Apple MacBook Pro (14-inch, M3 Pro, 2023)";

#[test]
fn only_macs_that_asahi_supports_can_be_used() {
    for product in [
        "Apple MacBook Air (M1, 2020)",
        "Apple Mac Studio (M1 Ultra, 2022)",
        M2,
    ] {
        assert_eq!(check_apple_silicon(product, &json!({})), [], "{product}");
    }
    let experimental = json!({ "apple": { "experimental": true } });
    for product in [
        "Apple Mac Studio (M3 Ultra, 2025)",
        "Apple Mac mini (M4, 2024)",
        "Apple MacBook Pro (14-inch, M5, 2025)",
        "Apple Something",
    ] {
        let found = check_apple_silicon(product, &experimental);
        let expected = (Severity::Error, "unsupported_computer", String::new());
        assert_eq!(found, [expected], "{product}");
    }
}

#[test]
fn the_disk_of_apple_silicon_needs_no_stable_name_or_free_space() {
    let mut mac = common::apple_silicon(M2);
    mac.disks[0].path = "/dev/nvme0n1".to_owned();
    let size_bytes = mac.disks[0].size_bytes;
    mac.disks[0].partitions[0].size_bytes = size_bytes;
    mac.disks[0]
        .partitions
        .retain(|partition| partition.filesystem.as_deref() == Some("apfs"));
    let changes = json!({ "disk": { "target": "/dev/nvme0n1" } });
    assert_eq!(check_on("fedora", &changes, Some(&mac)), []);
}

#[test]
fn an_m3_has_to_be_agreed_to() {
    let path = "apple.experimental".to_owned();
    assert_eq!(
        check_apple_silicon(M3, &json!({})),
        [(Severity::Error, "experimental_mac", path.clone())]
    );
    let agreed = json!({ "apple": { "experimental": true } });
    assert_eq!(
        check_apple_silicon(M3, &agreed),
        [(Severity::Warning, "experimental_mac", path)]
    );
}

#[test]
fn what_asahi_sets_up_can_not_be_chosen() {
    for (changes, path) in [
        (
            json!({ "boot": { "loader": "systemd-boot" } }),
            "boot.loader",
        ),
        (json!({ "boot": { "splash": true } }), "boot.splash"),
        (json!({ "kernel": { "variant": "lts" } }), "kernel.variant"),
        (
            json!({ "disk": { "filesystem": "ext4" } }),
            "disk.filesystem",
        ),
        (json!({ "disk": { "scheme": "auto" } }), "disk.scheme"),
        (
            json!({ "disk": { "swap": { "type": "zram" } } }),
            "disk.swap.type",
        ),
        (json!({ "encryption": { "luks": true } }), "encryption.luks"),
        (
            json!({ "graphics": { "gpus": [{ "match": "amd", "driver": "mesa" }] } }),
            "graphics.gpus",
        ),
        (
            json!({ "apple": { "wifi_firmware": true } }),
            "apple.wifi_firmware",
        ),
        (
            json!({ "privacy": { "amnesic": { "swap": "random-key" } } }),
            "privacy.amnesic.swap",
        ),
        (
            json!({ "snapshots": { "tool": "snapper" } }),
            "snapshots.tool",
        ),
    ] {
        let found = check_apple_silicon(M2, &changes);
        assert!(
            found.contains(&(Severity::Error, "set_by_asahi", path.to_owned())),
            "{path}: {found:#?}"
        );
    }
    let same = json!({
        "init": "systemd",
        "disk": { "scheme": "dual-boot", "filesystem": "btrfs", "table": "gpt" },
        "dual_boot": { "system": "macos", "linux_size": "400G" },
        "boot": { "loader": "grub", "firmware": "uefi", "secure_boot": "none" },
        "kernel": { "build": "precompiled" },
        "apple": { "fn_keys": "media" },
    });
    assert_eq!(check_apple_silicon(M2, &same), []);

    // Asahi only lets PipeWire use the speakers, because too much power would break them.
    let audio = json!({ "audio": { "server": "pulseaudio" } });
    let expected = (Severity::Warning, "no_speakers", "audio.server".to_owned());
    assert_eq!(check_apple_silicon(M2, &audio), [expected]);
}

#[test]
fn apps_without_a_version_for_apple_silicon_are_refused() {
    let steam = json!({ "gaming": { "launchers": ["steam"] }, "package_management": { "third_party_repos": ["rpmfusion"] } });
    let found = check_on("fedora", &steam, Some(&common::apple_silicon(M2)));
    let problem = found.iter().find(|problem| problem.code == "unavailable");
    let message = &problem.unwrap().message;
    assert!(message.contains("Apple's own processor"), "{message}");
}

const T2_REPOS: [(&str, &str); 4] = [
    ("arch", "arch-mact2"),
    ("debian", "t2linux"),
    ("ubuntu", "t2linux"),
    ("fedora", "t2linux"),
];

fn codes(found: &[Diagnostic], severity: Severity) -> Vec<&'static str> {
    let found = found.iter().filter(|problem| problem.severity == severity);
    found.map(|problem| problem.code).collect()
}

#[test]
fn macs_with_a_t2_chip_need_a_repo_with_their_kernel() {
    let hardware = t2_mac();
    for distro in ["alpine", "gentoo"] {
        let found = check_on(distro, &json!({}), Some(&hardware));
        assert_has(&found, Severity::Error, "no_t2_support", "distro.name");
    }
    for (distro, repo) in T2_REPOS {
        let found = check_on(distro, &json!({}), Some(&hardware));
        assert_eq!(
            codes(&found, Severity::Error),
            ["repo_not_allowed"],
            "{distro}"
        );
        assert_has(&found, Severity::Error, "repo_not_allowed", "kernel.source");
        let allowed = json!({ "package_management": { "third_party_repos": [repo] } });
        let found = check_on(distro, &allowed, Some(&hardware));
        assert_eq!(codes(&found, Severity::Error), [""; 0], "{distro}");
    }
}

#[test]
fn a_mac_with_a_t2_chip_only_starts_with_its_own_kernel() {
    let hardware = t2_mac();
    for (path, kernel) in [
        ("kernel.source", json!({ "source": "official" })),
        (
            "kernel.build",
            json!({ "build": "source", "version": "7.3" }),
        ),
    ] {
        let found = check_on("arch", &json!({ "kernel": kernel }), Some(&hardware));
        assert_has(&found, Severity::Error, "needs_t2_kernel", path);
    }
}

#[test]
fn packages_that_are_not_signed_are_pointed_out() {
    let changes = json!({ "kernel": { "source": "t2linux" }, "package_management": { "third_party_repos": ["arch-mact2"] } });
    assert_warning(
        "arch",
        &changes,
        "unsigned_repo",
        "package_management.third_party_repos",
    );
}

#[test]
fn macs_keep_macos_unless_the_config_says_otherwise() {
    let hardware = mac();
    let of = |changes: &Value| {
        let resolved = resolve(&config("fedora", changes), Some(&hardware)).unwrap();
        let system = resolved
            .config
            .dual_boot
            .and_then(|dual_boot| dual_boot.system);
        (resolved.config.disk.unwrap().scheme.unwrap(), system)
    };
    assert_eq!(
        of(&json!({})),
        (DiskScheme::DualBoot, Some(OtherSystem::Macos))
    );
    let erase = json!({ "disk": { "scheme": "auto" } });
    assert_eq!(of(&erase), (DiskScheme::Auto, None));
    // Another computer's disk can have macOS on it too.
    let mut pc = mac();
    pc.product = Some("Example PC".to_owned());
    let resolved = resolve(&config("fedora", &json!({})), Some(&pc)).unwrap();
    assert_eq!(resolved.config.dual_boot, None);
}

#[test]
fn older_versions_of_macos_are_kept_too() {
    let mut hardware = mac();
    hardware.disks[0].partitions[1].filesystem = Some("hfsplus".to_owned());
    let resolved = resolve(&config("fedora", &json!({})), Some(&hardware)).unwrap();
    let dual_boot = resolved.config.dual_boot.unwrap();
    assert_eq!(dual_boot.system, Some(OtherSystem::Macos));

    let changes = json!({ "dual_boot": { "system": "macos", "linux_size": "130G" } });
    let fix = |hardware: &Hardware| {
        let found = check_on("fedora", &changes, Some(hardware));
        let mut found = found.into_iter();
        let problem = found.find(|problem| problem.code == "macos_needs_shrinking");
        problem.unwrap().fix.unwrap()
    };
    assert!(fix(&hardware).contains("diskutil resizeVolume disk0s2 "));
    // Not every partition says what's on it, such as an encrypted one.
    hardware.disks[0].partitions[1].filesystem = None;
    assert!(fix(&hardware).contains("Disk Utility"));
}

#[test]
fn macos_has_to_make_room_itself() {
    let changes = |size: &str| json!({ "dual_boot": { "system": "macos", "linux_size": size } });
    let hardware = mac();
    let found = check_on("fedora", &changes("20G"), Some(&hardware));
    assert_eq!(codes(&found, Severity::Error), [""; 0]);

    let found = check_on("fedora", &changes("130G"), Some(&hardware));
    let problem = found
        .iter()
        .find(|problem| problem.code == "macos_needs_shrinking");
    let problem = problem.unwrap_or_else(|| panic!("{found:#?}"));
    assert_eq!(problem.path.as_deref(), Some("dual_boot.linux_size"));
    // It gives up what's missing from the free space, and nothing more.
    let free = hardware.disks[0].size_bytes - (100 << 20) - MACOS_BYTES;
    let left = MACOS_BYTES - (130 * GIB - free);
    let command = format!("diskutil apfs resizeContainer disk0s2 {left}b");
    let fix = problem.fix.as_deref().unwrap_or_default();
    assert!(fix.contains(&command), "{fix}");
}

#[test]
fn wifi_on_older_macs_needs_a_driver() {
    let mut hardware = mac();
    hardware.broadcom_wifi = true;
    let wifi = |distro: &str, changes: &Value| {
        let resolved = resolve(&config(distro, changes), Some(&hardware)).unwrap();
        resolved.config.apple.and_then(|apple| apple.broadcom_wifi)
    };
    assert_eq!(wifi("arch", &json!({})), Some(true));
    let off = json!({ "apple": { "broadcom_wifi": false } });
    assert_eq!(wifi("arch", &off), Some(false));
    // RPM Fusion has to be allowed first.
    assert_eq!(wifi("fedora", &json!({})), None);
    let found = check_on("fedora", &json!({}), Some(&hardware));
    assert_has(
        &found,
        Severity::Warning,
        "no_wifi_driver",
        "apple.broadcom_wifi",
    );
    assert_eq!(codes(&found, Severity::Error), [""; 0]);
    let allowed = json!({ "package_management": { "third_party_repos": ["rpmfusion"] } });
    assert_eq!(wifi("fedora", &allowed), Some(true));
    let found = check_on("alpine", &json!({}), Some(&hardware));
    assert_has(
        &found,
        Severity::Warning,
        "no_wifi_driver",
        "apple.broadcom_wifi",
    );

    let found = check_on(
        "arch",
        &json!({ "apple": { "broadcom_wifi": true } }),
        Some(&t2_mac()),
    );
    assert_has(
        &found,
        Severity::Error,
        "wrong_wifi_driver",
        "apple.broadcom_wifi",
    );
}

#[test]
fn t2_macs_copy_their_wifi_firmware_from_macos() {
    let allowed = |scheme: &str| json!({ "disk": { "scheme": scheme }, "package_management": { "third_party_repos": ["t2linux"] } });
    let wifi = |changes: &Value, hardware: &Hardware| {
        let resolved = resolve(&config("fedora", changes), Some(hardware)).unwrap();
        resolved.config.apple.and_then(|apple| apple.wifi_firmware)
    };
    let mut both = allowed("dual-boot");
    both["dual_boot"] = json!({ "system": "macos" });
    assert_eq!(wifi(&both, &t2_mac()), Some(true));
    assert_eq!(wifi(&json!({}), &mac()), None);
    let erased = allowed("auto");
    assert_eq!(wifi(&erased, &t2_mac()), None);
    let found = check_on("fedora", &erased, Some(&t2_mac()));
    assert_has(
        &found,
        Severity::Warning,
        "no_wifi_firmware",
        "apple.wifi_firmware",
    );
    let mut without = erased.clone();
    without["apple"] = json!({ "wifi_firmware": false });
    let found = check_on("fedora", &without, Some(&t2_mac()));
    assert!(
        found
            .iter()
            .all(|problem| problem.code != "no_wifi_firmware")
    );
    let found = check_on(
        "fedora",
        &json!({ "apple": { "wifi_firmware": true } }),
        Some(&mac()),
    );
    assert_has(&found, Severity::Error, "needs_t2", "apple.wifi_firmware");
}

#[test]
fn the_kernel_for_t2_macs_brings_no_t2_fan_control_to_others() {
    let changes = json!({
        "kernel": { "source": "t2linux" },
        "package_management": { "third_party_repos": ["t2linux"] },
    });
    let fans = |hardware: &Hardware| {
        let resolved = resolve(&config("debian", &changes), Some(hardware)).unwrap();
        resolved.config.apple.and_then(|apple| apple.fan_control)
    };
    assert_eq!(fans(&t2_mac()), Some(true));
    assert_eq!(fans(&mac()), None);
}

#[test]
fn every_example_is_valid() {
    use tuxsculpt::config::layers::{Inputs, load};
    struct NoInputs;
    impl Inputs for NoInputs {
        fn read_stdin(&self) -> Result<String, String> {
            Err("not used".to_owned())
        }
        fn download(&self, _: &str) -> Result<Vec<u8>, String> {
            Err("not used".to_owned())
        }
    }
    for name in [
        "apple-silicon",
        "full",
        "minimal",
        "server-image",
        "source-kernel",
        "windows-dual-boot",
    ] {
        let file = format!("examples/{name}.json");
        let set = match name {
            // "localmodconfig" needs the computer.
            "source-kernel" => vec!["kernel.config.base=distro".to_owned()],
            // Shows every field, but folders can't be kept on disks that are combined.
            "full" => vec!["disk.keep=null".to_owned()],
            _ => Vec::new(),
        };
        let config = load(&[file], &set, &NoInputs).unwrap();
        let errors: Vec<_> = validate(&config, None, TODAY)
            .into_iter()
            .filter(Diagnostic::is_error)
            .collect();
        assert!(errors.is_empty(), "{name}: {errors:#?}");
    }
}

/// Returns the codes of the errors a config has on a computer.
fn errors_on(changes: &Value, hardware: &Hardware) -> Vec<(&'static str, Option<String>)> {
    validate(&config("arch", changes), Some(hardware), TODAY)
        .into_iter()
        .filter(Diagnostic::is_error)
        .map(|problem| (problem.code, problem.path))
        .collect()
}

fn one(code: &'static str, path: &str) -> Vec<(&'static str, Option<String>)> {
    vec![(code, Some(path.to_owned()))]
}

/// A computer whose second partition is btrfs, with `/home` where `folder` says.
fn computer_with_home(folder: &Value) -> Hardware {
    let home = json!({ "path": "/home", "device": format!("{DISK}-part2"), "filesystem": "btrfs" });
    let mut hardware = windows_computer("btrfs");
    hardware.folders = Some(vec![serde_json::from_value(merged(home, folder)).unwrap()]);
    hardware
}

fn keep(changes: &Value) -> Value {
    merged(
        json!({ "disk": { "keep": ["/home"], "filesystem": "btrfs" } }),
        changes,
    )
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
fn every_account_is_a_new_user() {
    let with = |names: &[&str]| {
        let accounts: Vec<_> = names
            .iter()
            .map(|name| json!({ "name": name, "admin": true }))
            .collect();
        errors_on(
            &json!({ "users": { "accounts": accounts } }),
            &computer(&[]),
        )
    };
    assert_eq!(with(&["me", "ada"]), []);
    assert_eq!(
        with(&["me", "ada", "me"]),
        one("duplicate_user", "users.accounts[2].name")
    );
    assert_eq!(
        with(&["me", "root"]),
        one("root_account", "users.accounts[1].name")
    );
    for name in ["ftp", "wheel", "systemd-network", "www-data", "ping"] {
        assert_eq!(
            with(&["me", name]),
            one("system_account", "users.accounts[1].name")
        );
    }
}

#[test]
fn a_theme_says_which_desktops_keep_their_own_look() {
    let with = |desktop: &str| json!({ "desktop": { "environments": [desktop] }, "themes": { "theme": "nord" } });
    assert_warning(
        "arch",
        &with("cosmic"),
        "theme_only_for_apps",
        "themes.theme",
    );
    assert_fine("arch", &with("kde"));
}

#[test]
fn xanmod_needs_a_processor_it_was_built_for() {
    let xanmod = json!({
        "kernel": { "source": "xanmod" },
        "package_management": { "third_party_repos": ["xanmod"] },
    });
    let mut old = computer(&[]);
    old.cpu.x86_level = Some(1);
    assert_has(
        &check_on("debian", &xanmod, Some(&old)),
        Severity::Error,
        "cpu_too_old",
        "kernel.source",
    );
    assert_fine("debian", &xanmod);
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

// --- Gentoo ---

/// Returns the problems of a Gentoo config whose licenses are accepted.
fn gentoo_problems(changes: &Value) -> Vec<(String, Option<String>)> {
    let mut changes = changes.clone();
    changes["gentoo"]["accept_licenses"] = json!(["@BINARY-REDISTRIBUTABLE"]);
    let found = check("gentoo", &changes);
    let problems = found.into_iter();
    problems
        .map(|problem| (problem.code.to_owned(), problem.path))
        .collect()
}

#[test]
fn gentoo_lets_you_choose_its_main_parts() {
    for changes in [
        json!({}),
        json!({ "init": "openrc" }),
        json!({ "init": "systemd" }),
        json!({ "system_libs": { "libc": "glibc" } }),
        json!({ "gentoo": { "packages": "prebuilt", "hardened": false } }),
    ] {
        assert_eq!(gentoo_problems(&changes), [], "{changes}");
    }
}

#[test]
fn gentoo_only_has_openrc_and_systemd() {
    for init in ["runit", "s6", "dinit"] {
        let found = check("gentoo", &json!({ "init": init }));
        assert_has(&found, Severity::Error, "unavailable", "init");
        let problem = found.iter().find(|problem| problem.code == "unavailable");
        let message = &problem.unwrap().message;
        assert!(message.contains("service files"), "{message}");
    }
}

#[test]
fn gentoo_s_options_are_only_for_gentoo() {
    let changes = json!({ "gentoo": { "hardened": true } });
    assert_error("arch", &changes, "only_on_gentoo", "gentoo");
}

#[test]
fn features_that_need_systemd_are_refused_with_openrc_on_gentoo() {
    for (changes, path) in [
        (
            json!({ "boot": { "loader": "systemd-boot" } }),
            "boot.loader",
        ),
        (
            json!({ "network": { "manager": "systemd-networkd" } }),
            "network.manager",
        ),
        (
            json!({ "encryption": { "luks": true, "unlock": ["tpm2"] } }),
            "encryption.unlock",
        ),
    ] {
        assert_error("gentoo", &changes, "needs_systemd", path);
    }
}

#[test]
fn programs_for_glibc_are_refused_with_musl() {
    let with_musl = |mut changes: Value| {
        changes["system_libs"] = json!({ "libc": "musl" });
        changes
    };
    let chrome = json!({ "apps": { "catalog": ["chrome"] } });
    assert_error(
        "gentoo",
        &with_musl(chrome),
        "needs_glibc",
        "apps.catalog[0]",
    );
    let nvidia = with_musl(json!({ "graphics": { "policy": "proprietary" } }));
    let found = check_on("gentoo", &nvidia, Some(&computer(&["10de:2684"])));
    assert!(
        found.iter().any(|problem| problem.code == "needs_glibc"),
        "{found:#?}"
    );
}

#[test]
fn compiling_on_gentoo_is_announced() {
    for (changes, path) in [
        (
            json!({ "gentoo": { "packages": "compile" } }),
            "gentoo.packages",
        ),
        (json!({ "gentoo": { "hardened": true } }), "gentoo.hardened"),
        (json!({ "gentoo": { "use": ["-X"] } }), "gentoo.use"),
        (
            json!({ "system_libs": { "libc": "musl" } }),
            "system_libs.libc",
        ),
    ] {
        assert_warning("gentoo", &changes, "compiles_packages", path);
    }
}

#[test]
fn compiler_options_do_not_change_ready_made_packages() {
    let mut changes = json!({ "gentoo": { "cflags": "-O2 -march=native" } });
    assert_warning("gentoo", &changes, "cflags_not_for_all", "gentoo.cflags");
    changes["gentoo"]["packages"] = json!("compile");
    let found = gentoo_problems(&changes);
    assert!(found.iter().all(|(code, _)| code != "cflags_not_for_all"));
}

#[test]
fn packages_that_gentoo_still_tests_have_to_be_allowed() {
    let limine = json!({ "boot": { "loader": "limine" } });
    assert_error("gentoo", &limine, "needs_testing_version", "boot.loader");
    for gentoo in [
        json!({ "testing_packages": ["sys-boot/limine"] }),
        json!({ "testing": true }),
    ] {
        let mut allowed = limine.clone();
        allowed["gentoo"] = gentoo;
        assert_eq!(gentoo_problems(&allowed), [], "{allowed}");
    }
}

#[test]
fn gentoo_licenses_have_to_be_accepted() {
    // Every computer gets firmware, unless it's a virtual machine.
    let license = "license_not_accepted";
    assert_error("gentoo", &json!({}), license, "gentoo.accept_licenses");
    for accepted in ["linux-fw-redistributable", "@BINARY-REDISTRIBUTABLE"] {
        assert_fine(
            "gentoo",
            &json!({ "gentoo": { "accept_licenses": [accepted] } }),
        );
    }
}

#[test]
fn web_apps_need_a_browser() {
    let apps = |apps: &[&str]| json!({ "apps": { "catalog": apps } });
    assert_warning(
        "arch",
        &apps(&["netflix"]),
        "needs_browser",
        "apps.catalog[0]",
    );
    assert_fine("arch", &apps(&["netflix", "firefox"]));
    // It's an app of its own there.
    assert_fine("debian", &apps(&["chatgpt"]));
}

#[test]
fn steam_as_an_app_asks_for_the_same_as_in_gaming() {
    let steam = json!({ "apps": { "catalog": ["steam"] } });
    assert_fine("arch", &steam);
    assert_error("fedora", &steam, "repo_not_allowed", "apps.catalog[0]");
}

#[test]
fn the_font_for_terminals_is_monospaced() {
    let font = |id: &str| json!({ "fonts": { "monospace": id } });
    assert_fine("debian", &font("fira-code"));
    assert_error("debian", &font("noto"), "not_monospaced", "fonts.monospace");
    assert_error("debian", &font("fira-cod"), "unknown_id", "fonts.monospace");
    let found = check("debian", &font("xyzzy"));
    let unknown = found.iter().find(|problem| problem.code == "unknown_id");
    let fix = unknown.unwrap().fix.as_deref().unwrap();
    assert!(fix.contains("fira-code") && !fix.contains("noto"), "{fix}");
    assert_error(
        "alpine",
        &font("fira-code"),
        "unavailable",
        "fonts.monospace",
    );
}

#[test]
fn neovim_setups_are_refused_where_neovim_is_too_old() {
    let setup = |release: &str, app: &str| json!({ "distro": { "release": release }, "apps": { "catalog": [app] } });
    for (release, app) in [
        ("3.22", "lazyvim"),
        ("3.22", "astronvim"),
        ("3.23", "astronvim"),
    ] {
        assert_error(
            "alpine",
            &setup(release, app),
            "unavailable",
            "apps.catalog[0]",
        );
    }
    for (release, app) in [
        ("3.22", "nvchad"),
        ("3.23", "lazyvim"),
        ("3.24", "astronvim"),
    ] {
        let found = check("alpine", &setup(release, app));
        let is_refused = found.iter().any(|problem| problem.code == "unavailable");
        assert!(!is_refused, "{app} on {release}: {found:#?}");
    }
}
