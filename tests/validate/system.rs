//! The distro, init system, kernel and bootloader.

use super::*;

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
    // There's no newest one to choose.
    for version in [json!(null), json!("7.4-rc7")] {
        assert_error(
            "ubuntu",
            &json!({ "kernel": { "source": "mainline", "version": version } }),
            "invalid_version",
            "kernel.version",
        );
    }
}

#[test]
fn monitors_have_to_fit_together() {
    let with = |monitors: Value| json!({ "hardware": { "monitors": monitors } });
    for (monitors, code, path) in [
        (
            json!([{ "name": "DP 1" }]),
            "invalid_name",
            "hardware.monitors[0].name",
        ),
        (
            json!([{ "name": "DP-1" }, { "name": "DP-1" }]),
            "duplicate_name",
            "hardware.monitors[1].name",
        ),
        (
            json!([{ "name": "DP-1", "refresh_hz": 144 }]),
            "missing_field",
            "hardware.monitors[0].resolution",
        ),
        (
            json!([{ "name": "DP-1", "primary": true }, { "name": "DP-2", "primary": true }]),
            "conflict",
            "hardware.monitors",
        ),
    ] {
        assert_error("arch", &with(monitors), code, path);
    }
    let mut scaled = with(json!([{ "name": "DP-1", "scale": 1.5 }]));
    scaled["desktop"] = json!({ "environments": ["xfce"] });
    assert_warning(
        "arch",
        &scaled,
        "monitor_option_unused",
        "hardware.monitors",
    );
}

#[test]
fn some_devices_need_more_than_their_own_option() {
    assert_error(
        "arch",
        &json!({ "hardware": { "mobile_broadband": true }, "network": { "manager": "systemd-networkd" } }),
        "needs_network_manager",
        "hardware.mobile_broadband",
    );
    assert_warning(
        "arch",
        &json!({ "security": { "usbguard": true } }),
        "blocks_usb_devices",
        "security.usbguard",
    );
}

#[test]
fn snap_and_homebrew_need_what_they_run_on() {
    let snap = json!({ "init": "openrc", "apps": { "custom": { "snap": ["hello"] } } });
    assert_error("debian", &snap, "needs_systemd", "package_management.snap");
    let homebrew = json!({
        "package_management": { "homebrew": true },
        "users": { "accounts": [{ "name": "me", "admin": false }] },
    });
    assert_error(
        "arch",
        &homebrew,
        "missing_field",
        "package_management.homebrew",
    );
    assert_error(
        "alpine",
        &homebrew,
        "needs_glibc",
        "package_management.homebrew",
    );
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
fn a_system_that_nothing_connects_is_a_warning() {
    for distro in ["arch", "debian", "ubuntu", "fedora"] {
        let changes = json!({ "network": { "manager": null } });
        assert_warning(distro, &changes, "no_network_manager", "network.manager");
    }
    let has_warning = |distro: &str, changes: &Value| {
        let found = check(distro, changes);
        found
            .iter()
            .any(|problem| problem.code == "no_network_manager")
    };
    // Something else connects them.
    assert!(!has_warning("alpine", &json!({})));
    assert!(!has_warning("gentoo", &json!({})));
    let manager = json!({ "network": { "manager": "networkmanager" } });
    assert!(!has_warning("debian", &manager));
}

#[test]
fn the_network_settings_have_to_fit_together() {
    let codes = |network: Value| {
        let config = config("arch", &json!({ "network": network }));
        let found = validate(&config, None, TODAY);
        let found = found
            .into_iter()
            .filter_map(|problem| Some((problem.code, problem.path?)));
        found
            .filter(|(_, path)| path.starts_with("network"))
            .collect::<Vec<_>>()
    };
    let one = |network| {
        let found = codes(network);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].0
    };
    let wifi = json!([{ "ssid": "Home", "passphrase": { "secret": "wifi" } }]);
    let fixed = json!([{ "name": "eth0", "addresses": ["10.0.0.2/24"], "gateway": "10.0.0.1" }]);
    let manager = "networkmanager";
    assert_eq!(
        codes(json!({ "manager": manager, "wifi": wifi, "interfaces": fixed })),
        []
    );
    assert_eq!(
        codes(json!({ "manager": "iwd", "wifi": wifi, "interfaces": fixed })),
        []
    );
    assert_eq!(
        one(json!({ "manager": null, "wifi": wifi })),
        "needs_network_manager"
    );
    assert_eq!(
        one(json!({ "manager": "systemd-networkd", "wifi": wifi })),
        "conflict"
    );
    assert_eq!(
        one(json!({ "manager": "connman", "interfaces": fixed })),
        "conflict"
    );
    for (interface, code) in [
        (json!({ "name": "../x" }), "invalid_name"),
        (
            json!({ "name": "eth0", "addresses": ["10.0.0.2"] }),
            "invalid_address",
        ),
        (json!({ "name": "eth0", "dhcp": false }), "missing_field"),
        (
            json!({ "name": "eth0", "addresses": ["10.0.0.2/24"], "gateway": "fd00::1" }),
            "missing_field",
        ),
    ] {
        assert_eq!(
            one(json!({ "manager": manager, "interfaces": [interface] })),
            code
        );
    }
    let twice = json!([{ "name": "eth0", "dhcp": true }, { "name": "eth0", "dhcp": true }]);
    assert_eq!(
        one(json!({ "manager": manager, "interfaces": twice })),
        "duplicate_name"
    );
    let vpn = json!({ "name": "work", "type": "wireguard", "config": { "secret": "vpn" } });
    assert_eq!(codes(json!({ "manager": manager, "vpn": [vpn] })), []);
    assert_eq!(
        one(json!({ "manager": manager, "vpn": [vpn, vpn] })),
        "duplicate_name"
    );
    let proxy = json!({ "http": "http://proxy:8080", "credentials": { "secret": "proxy" } });
    assert_eq!(
        one(json!({ "manager": manager, "proxy": proxy })),
        "proxy_password_readable"
    );
}
