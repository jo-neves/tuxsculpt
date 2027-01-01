//! Macs.

use super::*;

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
