//! Filling in defaults, and choosing catalog entries and graphics drivers.

mod common;

use common::{computer, config};
use serde_json::{Value, json};
use tuxsculpt::{
    config::{
        desktop::DisplayManager,
        hardware::GpuDriver,
        storage::Filesystem,
        system::{Bootloader, Init},
    },
    resolve::{Resolved, resolve},
};

fn resolved(distro: &str, changes: &Value, gpus: &[&str]) -> Resolved {
    resolve(&config(distro, changes), Some(&computer(gpus))).unwrap()
}

fn keys(resolved: &Resolved) -> Vec<&str> {
    resolved
        .selections
        .iter()
        .map(|selection| selection.key.as_str())
        .collect()
}

#[test]
fn needs_a_distro() {
    assert!(resolve(&serde_json::from_value(json!({})).unwrap(), None).is_none());
}

#[test]
fn defaults_depend_on_the_distro() {
    let debian = resolved("debian", &json!({}), &[]);
    assert_eq!(debian.target.release, "13");
    assert_eq!(debian.init, Init::Systemd);
    assert_eq!(debian.loader, Bootloader::Grub);
    assert_eq!(debian.filesystem, Filesystem::Ext4);
    assert_eq!(resolved("alpine", &json!({}), &[]).init, Init::Openrc);
    assert_eq!(resolved("arch", &json!({}), &[]).target.release, "");
}

#[test]
fn chooses_the_entries_the_config_names() {
    let config = json!({
        "audio": { "server": "pipewire", "pro_audio": false },
        "hardware": { "bluetooth": true },
        "fonts": { "families": ["inter"] },
        "dev_envs": { "envs": { "python": { "tools": ["uv"] } } },
    });
    let resolved = resolved("arch", &config, &[]);
    let keys = keys(&resolved);
    for expected in [
        "audio.server.pipewire",
        "hardware.bluetooth",
        "fonts.families.inter",
        "dev_envs.envs.python",
        "dev_envs.envs.python.tools.uv",
        "disk.filesystem.ext4",
        "boot.loader.grub",
        "init.systemd",
        "kernel.official.default",
        "users.privilege_tool.sudo",
    ] {
        assert!(keys.contains(&expected), "{expected} not in {keys:#?}");
    }
    assert!(!keys.contains(&"audio.pro_audio"));
}

#[test]
fn says_where_each_choice_is_in_the_config() {
    let resolved = resolved(
        "arch",
        &json!({ "apps": { "catalog": ["vlc", "mpv"] } }),
        &[],
    );
    let mpv = resolved
        .selections
        .iter()
        .find(|selection| selection.key == "apps.catalog.mpv")
        .unwrap();
    assert_eq!(mpv.field, "apps.catalog[1]");
    assert_eq!(mpv.added_by, None);
}

#[test]
fn adds_what_a_choice_needs_once() {
    let resolved = resolved(
        "arch",
        &json!({ "apps": { "catalog": ["lazyvim", "git", "codex"] } }),
        &[],
    );
    let git: Vec<_> = resolved
        .selections
        .iter()
        .filter(|selection| selection.key == "apps.catalog.git")
        .collect();
    assert_eq!(git.len(), 1);
    assert_eq!(git[0].added_by, None);
    let neovim = resolved
        .selections
        .iter()
        .find(|selection| selection.key == "apps.catalog.neovim")
        .unwrap();
    assert_eq!(neovim.added_by.as_deref(), Some("apps.catalog.lazyvim"));
    assert!(keys(&resolved).contains(&"dev_envs.envs.node"));
}

#[test]
fn git_settings_add_the_tools_they_use() {
    let resolved = resolved(
        "arch",
        &json!({ "apps": { "git": { "user": "me", "lfs": true, "credential_helper": "gh", "pager": "delta" } } }),
        &[],
    );
    let keys = keys(&resolved);
    for expected in ["git", "git-lfs", "gh", "delta"] {
        let key = format!("apps.catalog.{expected}");
        assert!(keys.contains(&key.as_str()), "{key}");
    }
}

#[test]
fn input_engines_belong_to_the_chosen_framework() {
    let resolved = resolved(
        "fedora",
        &json!({ "locale": { "input_method": { "framework": "ibus", "engines": ["mozc"] } } }),
        &[],
    );
    assert!(keys(&resolved).contains(&"locale.input_method.engines.ibus.mozc"));
}

#[test]
fn own_dotfiles_can_replace_the_built_in_shell_setup() {
    let config = |replace: bool| {
        json!({
            "shell": { "profile": "modern-zsh" },
            "dotfiles": { "repo": "https://example.com/dots", "replace_builtin": replace },
        })
    };
    assert!(keys(&resolved("arch", &config(false), &[])).contains(&"shell.profile.modern-zsh"));
    assert!(!keys(&resolved("arch", &config(true), &[])).contains(&"shell.profile.modern-zsh"));
}

#[test]
fn a_source_kernel_keeps_a_precompiled_one_as_a_fallback() {
    let source = |fallback: Value| json!({ "kernel": { "build": "source", "version": "6.12.8", "fallback_kernel": fallback } });
    assert!(keys(&resolved("arch", &source(Value::Null), &[])).contains(&"kernel.official.lts"));
    assert!(
        keys(&resolved("fedora", &source(Value::Null), &[])).contains(&"kernel.official.default")
    );
    let alone = resolved("arch", &source(json!(false)), &[]);
    let mut kernels = keys(&alone);
    kernels.retain(|key| key.starts_with("kernel."));
    // Only what compiles it.
    assert_eq!(kernels, ["kernel.build.source"]);
}

#[test]
fn steam_turns_on_32_bit_graphics_libraries() {
    for steam in [
        json!({ "gaming": { "launchers": ["steam"] } }),
        json!({ "apps": { "catalog": ["steam"] } }),
    ] {
        let resolved = resolved("arch", &steam, &[]);
        assert!(
            keys(&resolved).contains(&"gaming.launchers.steam"),
            "{steam}"
        );
        let graphics = resolved.config.graphics.unwrap();
        assert_eq!(graphics.lib32, Some(true), "{steam}");
    }
}

#[test]
fn chooses_a_driver_for_each_gpu() {
    use GpuDriver::{Mesa, Nouveau, NvidiaOpen, NvidiaProprietary};
    const AMD: &str = "1002:744c";
    const INTEL: &str = "8086:9a49";
    const VIRTIO: &str = "1af4:1050";
    const RTX_4090: &str = "10de:2684";
    const RTX_5090: &str = "10de:2b85";
    const GTX_1660: &str = "10de:2184";
    const GTX_1080: &str = "10de:1b80";
    const GTX_780: &str = "10de:1004";
    for (distro, policy, gpu, expected) in [
        ("arch", "auto", AMD, Mesa),
        ("arch", "auto", INTEL, Mesa),
        ("arch", "auto", VIRTIO, Mesa),
        ("arch", "auto", RTX_4090, NvidiaOpen),
        ("ubuntu", "auto", GTX_1660, NvidiaOpen),
        ("debian", "auto", GTX_1080, NvidiaProprietary),
        ("arch", "auto", GTX_780, Nouveau),
        ("ubuntu", "auto", RTX_5090, NvidiaOpen),
        // Debian's NVIDIA driver is older than the card.
        ("debian", "auto", RTX_5090, Nouveau),
        ("alpine", "auto", RTX_4090, Nouveau),
        ("arch", "open-source", RTX_4090, Nouveau),
        ("arch", "proprietary", AMD, Mesa),
        ("arch", "proprietary", RTX_4090, NvidiaOpen),
        // RPM Fusion is a community repo, so it's only used when allowed.
        ("fedora", "auto", RTX_4090, Nouveau),
    ] {
        let config = json!({ "graphics": { "policy": policy } });
        let drivers = resolved(distro, &config, &[gpu]).graphics;
        assert_eq!(drivers.len(), 1);
        assert_eq!(drivers[0].driver, expected, "{distro} {policy} {gpu}");
    }
    let allowed = json!({
        "graphics": { "policy": "auto" },
        "package_management": { "third_party_repos": ["rpmfusion"] },
    });
    assert_eq!(
        resolved("fedora", &allowed, &[RTX_4090]).graphics[0].driver,
        NvidiaOpen
    );
}

#[test]
fn a_driver_set_for_a_gpu_wins_over_the_policy() {
    let config = json!({ "graphics": {
        "policy": "open-source",
        "gpus": [
            { "match": "nvidia", "driver": "nouveau" },
            { "match": "10de:2684", "driver": "nvidia-open", "branch": "570" },
        ],
    } });
    let drivers = resolved("ubuntu", &config, &["8086:9a49", "10de:2684"]).graphics;
    assert_eq!(drivers[0].driver, GpuDriver::Mesa);
    assert_eq!(drivers[1].driver, GpuDriver::NvidiaOpen);
    assert_eq!(drivers[1].branch, "570");
}

#[test]
fn the_root_partition_decides_the_filesystem_of_a_manual_layout() {
    let changes = json!({ "disk": { "filesystem": "btrfs", "scheme": "manual", "partitions": [
        { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "512M" },
        { "action": "create", "mount": "/", "filesystem": "xfs" },
    ] } });
    let manual = resolved("arch", &changes, &[]);
    assert_eq!(manual.filesystem, Filesystem::Xfs);
    assert!(manual.has("disk.filesystem.xfs"));
    assert!(!manual.has("disk.filesystem.btrfs"));
}

#[test]
fn an_environment_that_uses_mise_installs_it() {
    let env = |manager: &str| json!({ "dev_envs": { "envs": { "node": { "manager": manager } } } });
    assert!(resolved("arch", &env("mise"), &[]).has("dev_envs.version_manager.mise"));
    assert!(!resolved("arch", &env("distro"), &[]).has("dev_envs.version_manager.mise"));
}

#[test]
fn servers_get_no_graphics_driver() {
    assert_eq!(
        resolved("debian", &json!({}), &["10de:2684"]).graphics,
        [] as [tuxsculpt::resolve::GraphicsDriver; 0]
    );
}

#[test]
fn hardware_of_another_computer_is_ignored() {
    let other = json!({
        "disk": { "target": "/dev/disk/by-id/other" },
        "desktop": { "environments": ["kde"] },
    });
    let resolved = resolved("arch", &other, &["10de:2684"]);
    assert!(resolved.hardware.is_none());
    assert_eq!(
        resolved.graphics,
        [] as [tuxsculpt::resolve::GraphicsDriver; 0]
    );
}

#[test]
fn firmware_and_processor_fixes_follow_the_computer() {
    let resolve_on = |hardware: &tuxsculpt::detect::Hardware, changes: Value| {
        resolve(&config("arch", &changes), Some(hardware)).unwrap()
    };
    let mut hardware = computer(&[]);
    let real = resolve_on(&hardware, json!({}));
    assert!(real.has("hardware.firmware"));
    assert!(real.has("hardware.microcode.amd"));
    assert!(!real.has("hardware.microcode.intel"));
    let off = resolve_on(&hardware, json!({ "hardware": { "microcode": false } }));
    assert!(!off.has("hardware.microcode.amd"));

    hardware.virtual_machine = Some("qemu".to_owned());
    let virtual_machine = resolve_on(&hardware, json!({}));
    assert!(!virtual_machine.has("hardware.firmware"));
    assert!(!virtual_machine.has("hardware.microcode.amd"));
    assert!(virtual_machine.has("hardware.guest_tools.qemu"));
    let off = resolve_on(&hardware, json!({ "hardware": { "guest_tools": false } }));
    assert!(!off.has("hardware.guest_tools.qemu"));
}

#[test]
fn an_unknown_computer_gets_fixes_for_both_processors() {
    let resolved = resolve(&config("arch", &json!({})), None).unwrap();
    assert!(resolved.has("hardware.firmware"));
    assert!(resolved.has("hardware.microcode.amd"));
    assert!(resolved.has("hardware.microcode.intel"));
}

#[test]
fn optional_guest_tools_never_block_an_install() {
    // Debian doesn't package VirtualBox's guest tools.
    let mut hardware = computer(&[]);
    hardware.virtual_machine = Some("virtualbox".to_owned());
    let resolved = resolve(&config("debian", &json!({})), Some(&hardware)).unwrap();
    assert!(!resolved.has("hardware.guest_tools.virtualbox"));
}

#[test]
fn a_desktop_gets_a_sign_in_screen_that_fits() {
    let chosen = |changes: &Value| {
        let resolved = resolved("arch", changes, &[]);
        resolved.config.desktop.unwrap().display_manager
    };
    for (desktop, expected) in [
        ("kde", DisplayManager::Sddm),
        ("gnome", DisplayManager::Gdm),
        ("hyprland", DisplayManager::Greetd),
        ("xfce", DisplayManager::Lightdm),
    ] {
        let changes = json!({ "desktop": { "environments": [desktop] } });
        assert_eq!(chosen(&changes), Some(expected), "{desktop}");
    }
    let none = json!({ "desktop": { "environments": ["kde"], "display_manager": "none" } });
    assert_eq!(chosen(&none), Some(DisplayManager::None));
    assert_eq!(chosen(&json!({ "desktop": { "environments": [] } })), None);
}

#[test]
fn sending_traffic_through_tor_brings_a_firewall() {
    let firewall = |changes: Value| {
        let config = serde_json::to_value(resolved("debian", &changes, &[]).config).unwrap();
        config["security"]["firewall"].clone()
    };
    for (level, expected) in [
        ("tor-available", Value::Null),
        ("tor-apps", json!("nftables")),
        ("tor-system", json!("nftables")),
    ] {
        assert_eq!(firewall(json!({ "privacy": { "tor": level } })), expected);
    }
    // Validation explains why another one doesn't work.
    let own = json!({ "privacy": { "tor": "tor-system" }, "security": { "firewall": "ufw" } });
    assert_eq!(firewall(own), "ufw");
}
