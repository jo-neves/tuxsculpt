//! One test for each validation rule.

mod common;

use common::{DISK, GIB, computer, config, windows_computer};
use jiff::civil::{Date, date};
use serde_json::{Value, json};
use tuxsculpt::{
    detect::Hardware,
    diagnostic::{Diagnostic, Severity},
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
    assert_fine("arch", &base("./my.config"));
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
fn warns_about_little_memory() {
    let mut hardware = computer(&[]);
    hardware.memory_bytes = Some(GIB);
    let found = check_on("arch", &json!({}), Some(&hardware));
    assert!(found.iter().any(|problem| problem.code == "low_memory"));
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
    assert_fine("arch", &raid("btrfs", "native", DISK));
}

#[test]
fn a_manual_layout_needs_one_root_partition() {
    let manual =
        |partitions: Value| json!({ "disk": { "scheme": "manual", "partitions": partitions } });
    assert_error(
        "arch",
        &manual(json!([{ "action": "create", "mount": "/home" }])),
        "no_root_partition",
        "disk.partitions",
    );
    assert_error(
        "arch",
        &manual(json!([
            { "action": "create", "mount": "/", "size": "20G" },
            { "action": "create", "mount": "/" },
        ])),
        "duplicate_mount",
        "disk.partitions[1].mount",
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
        &json!({ "policy": "auto" }),
        "driver_does_not_support_gpu",
        "graphics.policy",
    );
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

// --- Apple and other hardware ---

#[test]
fn apple_silicon_needs_fedora_and_other_arm_is_blocked() {
    let mut hardware = computer(&[]);
    hardware.cpu.architecture = "aarch64".to_owned();
    hardware.product = Some("Apple MacBook Pro (14-inch, M1 Pro, 2021)".to_owned());
    let found = check_on("arch", &json!({}), Some(&hardware));
    assert_has(&found, Severity::Error, "needs_fedora", "distro.name");
    assert_eq!(
        check_on("fedora", &json!({}), Some(&hardware)),
        [] as [tuxsculpt::diagnostic::Diagnostic; 0]
    );

    hardware.product = Some("Raspberry Pi 5".to_owned());
    let found = check_on("fedora", &json!({}), Some(&hardware));
    assert!(
        found
            .iter()
            .any(|problem| problem.code == "unsupported_computer")
    );
}

#[test]
fn macs_with_a_t2_chip_are_not_supported_on_alpine() {
    let mut hardware = computer(&[]);
    hardware.apple_t2 = true;
    let found = check_on("alpine", &json!({}), Some(&hardware));
    assert_has(&found, Severity::Error, "no_t2_support", "distro.name");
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
            // Shows every field, including this one, which doesn't work yet.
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

#[test]
fn keeping_folders_is_refused_until_it_works() {
    assert_eq!(
        errors_on(&json!({ "disk": { "keep": ["/home"] } }), &computer(&[])),
        one("not_supported_yet", "disk.keep")
    );
}

#[test]
fn raid_cannot_share_its_disks() {
    let raid = json!({ "level": "raid1", "disks": [DISK, "/dev/disk/by-id/second"] });
    let dual_boot = json!({
        "disk": { "scheme": "dual-boot", "raid": raid },
        "dual_boot": { "system": "windows", "linux_size": "100G" },
    });
    let manual = json!({ "disk": { "scheme": "manual", "raid": raid, "partitions": [
        { "action": "create", "mount": "/", "filesystem": "ext4" },
    ] } });
    for changes in [dual_boot, manual] {
        assert_eq!(
            errors_on(&changes, &windows_computer("ntfs")),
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
    ] } });
    assert_eq!(
        errors_on(&changes, &windows_computer("ntfs")),
        one("partition_not_found", "disk.partitions[0].device")
    );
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
