//! Plans: the ordered steps, what they erase, what code they run, and what they still need.

mod common;

use std::{collections::BTreeSet, fmt::Write as _};

use common::{DISK, add_disk, computer, config, mac, manual, t2_mac, windows_computer};
use jiff::civil::{Date, date};
use serde_json::{Value, json};
use tuxsculpt::{
    config::{
        Config,
        layers::{preset, preset_names},
        system::{DistroName, Firmware},
    },
    detect::{Hardware, Partition},
    plan::{NeedKind, PartitionFate, Plan, plan},
};

const TODAY: Date = date(2026, 12, 17);
const RTX_4090: &str = "10de:2684";

fn plan_on(config: &Config, hardware: Option<&Hardware>) -> Plan {
    plan(config, hardware, TODAY).unwrap_or_else(|problems| panic!("{problems:#?}"))
}

fn plan_for(distro: &str, changes: &Value) -> Plan {
    plan_on(&config(distro, changes), Some(&computer(&[])))
}

fn ids(plan: &Plan) -> Vec<&str> {
    plan.steps.iter().map(|step| step.id.as_str()).collect()
}

#[track_caller]
fn assert_order(plan: &Plan, expected: &[&str]) {
    let ids = ids(plan);
    let positions: Vec<_> = expected
        .iter()
        .map(|id| {
            ids.iter()
                .position(|step| step == id)
                .unwrap_or_else(|| panic!("no step {id} in {ids:#?}"))
        })
        .collect();
    assert!(
        positions.is_sorted(),
        "{expected:?} out of order in {ids:#?}"
    );
}

/// Writes a plan as 1 line per step, which is easy to review in a snapshot.
fn steps(plan: &Plan) -> String {
    plan.steps.iter().fold(String::new(), |mut text, step| {
        let mark = if step.destroys_data { "!" } else { " " };
        let action = serde_json::to_value(&step.action).unwrap();
        let packages = action["packages"].as_array().map_or_default(|packages| {
            let names: Vec<_> = packages.iter().filter_map(Value::as_str).collect();
            format!(" [{}]", names.join(" "))
        });
        writeln!(text, "{mark} {}: {}{packages}", step.id, step.description).unwrap();
        text
    })
}

fn preset_config(name: &str) -> Config {
    let mut config: Value = serde_json::from_str(preset(name).unwrap()).unwrap();
    json_patch::merge(
        &mut config,
        &json!({
            "disk": { "target": DISK },
            "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "me" } }] },
        }),
    );
    serde_json::from_value(config).unwrap()
}

#[test]
fn fedora_kde_preset() {
    let plan = plan_on(
        &preset_config("fedora-kde"),
        Some(&computer(&["1002:744c"])),
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn endeavouros_like_preset() {
    let plan = plan_on(
        &preset_config("endeavouros-like"),
        Some(&computer(&[RTX_4090])),
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn a_mac_with_a_t2_chip_on_each_distro() {
    for distro in ["arch", "debian", "ubuntu", "fedora"] {
        let repo = if distro == "arch" {
            "arch-mact2"
        } else {
            "t2linux"
        };
        let changes = json!({
            "package_management": { "third_party_repos": [repo] },
            "audio": { "server": "pipewire" },
            "apple": { "fn_keys": "media" },
        });
        let plan = plan_on(&config(distro, &changes), Some(&t2_mac()));
        // macOS stays as it is.
        assert!(!plan.erases_data, "{distro}");
        assert!(plan.needs.iter().all(|need| need.kind == NeedKind::Secret));
        let start = ids(&plan).iter().position(|id| *id == "boot.install");
        let settings = ids(&plan).iter().position(|id| *id == "configure.apple");
        assert!(settings < start, "{distro}");
        insta::assert_snapshot!(format!("t2_{distro}"), steps(&plan));
    }
}

#[test]
fn an_intel_mac_without_a_t2_chip() {
    let mut hardware = mac();
    hardware.broadcom_wifi = true;
    let changes = json!({ "dual_boot": { "system": "macos", "linux_size": "20G" } });
    let plan = plan_on(&config("debian", &changes), Some(&hardware));
    assert!(!plan.erases_data);
    assert!(!ids(&plan).contains(&"disk.shrink"));
    let fates = plan.disks[0].partitions.iter();
    assert!(
        fates
            .map(|partition| partition.fate)
            .all(|fate| fate == PartitionFate::Keep)
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn small_server_on_each_distro() {
    for distro in ["arch", "debian", "ubuntu", "fedora", "alpine", "gentoo"] {
        let changes = json!({
            "gentoo": (distro == "gentoo").then(|| json!({
                "accept_licenses": ["linux-fw-redistributable"],
            })),
            "security": { "ssh": { "enable": true }, "firewall": "nftables" },
        });
        insta::assert_snapshot!(distro, steps(&plan_for(distro, &changes)));
    }
}

#[test]
fn video_acceleration_installs_each_distros_drivers() {
    for (distro, expected) in [
        ("debian", &["intel-media-va-driver", "mesa-va-drivers"][..]),
        // Ubuntu's and Fedora's Mesa drivers already include Mesa's video drivers.
        ("ubuntu", &["intel-media-va-driver"][..]),
        ("fedora", &["libva-intel-media-driver"][..]),
    ] {
        let changes = json!({ "graphics": {
            "gpus": [{ "match": "amd", "driver": "mesa" }],
            "video_acceleration": true,
        } });
        let plan = plan_on(&config(distro, &changes), None);
        let text = steps(&plan);
        for package in expected {
            assert!(text.contains(package), "{distro}: {text}");
        }
    }
}

#[test]
fn video_acceleration_works_with_nouveau_on_debian() {
    let changes = json!({ "graphics": {
        "gpus": [{ "match": "nvidia", "driver": "nouveau" }],
        "video_acceleration": true,
    } });
    let text = steps(&plan_on(&config("debian", &changes), None));
    assert!(text.contains("mesa-va-drivers"), "{text}");
}

#[test]
fn steps_follow_the_install_phases() {
    let plan = plan_for(
        "arch",
        &json!({
            "encryption": { "luks": true, "unlock": ["passphrase"], "passphrase": { "secret": "disk" } },
            "desktop": { "environments": ["kde"], "display_manager": "sddm" },
            "post_install": { "scripts": ["./x.sh"] },
        }),
    );
    assert_order(
        &plan,
        &[
            "preflight.check",
            "disk.partition",
            "disk.encrypt",
            "disk.format",
            "disk.mount",
            "system.bootstrap",
            "system.packages",
            "boot.install",
            "users.me",
            "desktop.packages",
            "services.enable",
            "post_install.script.1",
            "state.write",
            "disk.unmount",
        ],
    );
    assert!(plan.steps.is_sorted_by_key(|step| step.phase));
}

#[test]
fn step_ids_are_unique() {
    let plan = plan_on(&preset_config("fedora-kde"), None);
    let mut ids = ids(&plan);
    ids.sort_unstable();
    let count = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), count);
}

fn layout(plan: &Plan) -> Vec<(String, Option<String>, Option<String>)> {
    let step = plan
        .steps
        .iter()
        .find(|step| step.id == "disk.partition")
        .unwrap();
    let action = serde_json::to_value(&step.action).unwrap();
    let text = |value: &Value| value.as_str().map(str::to_owned);
    action["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|partition| {
            (
                text(&partition["name"]).unwrap(),
                text(&partition["mount"]),
                text(&partition["size"]),
            )
        })
        .collect()
}

#[test]
fn the_automatic_layout_fits_the_bootloader_and_encryption() {
    let names = |changes: Value| -> Vec<String> {
        layout(&plan_for("arch", &changes))
            .into_iter()
            .map(|(name, mount, _)| format!("{name}:{}", mount.unwrap_or_default()))
            .collect()
    };
    let luks = json!({ "luks": true, "unlock": ["passphrase"] });
    assert_eq!(names(json!({})), ["esp:/boot/efi", "root:/"]);
    assert_eq!(
        names(json!({ "boot": { "loader": "systemd-boot" } })),
        ["esp:/boot", "root:/"]
    );
    // GRUB opens LUKS slowly, so /boot only moves inside when asked to.
    assert_eq!(
        names(json!({ "encryption": luks })),
        ["esp:/boot/efi", "boot:/boot", "root:/"]
    );
    let mut encrypted_boot = luks.clone();
    encrypted_boot["encrypted_boot"] = json!(true);
    assert_eq!(
        names(json!({ "encryption": encrypted_boot })),
        ["esp:/boot/efi", "root:/"]
    );
    assert_eq!(
        names(json!({ "boot": { "firmware": "bios" } })),
        ["bios:", "root:/"]
    );
    assert_eq!(
        names(json!({ "disk": { "swap": { "type": "partition", "size": "4G" } } })),
        ["esp:/boot/efi", "swap:", "root:/"]
    );
}

#[test]
fn systemd_boot_outside_arch_keeps_boot_on_the_root_filesystem() {
    for distro in ["debian", "ubuntu", "fedora"] {
        let plan = plan_for(distro, &json!({ "boot": { "loader": "systemd-boot" } }));
        let names: Vec<_> = layout(&plan)
            .into_iter()
            .map(|(name, mount, size)| {
                format!(
                    "{name}:{}:{}",
                    mount.unwrap_or_default(),
                    size.unwrap_or_default()
                )
            })
            .collect();
        // It holds a copy of each kernel.
        assert_eq!(names, ["esp:/boot/efi:1G", "root:/:"], "{distro}");
        // The package's scripts add the kernels to the menu with these options.
        let ids = ids(&plan);
        let options = ids.iter().position(|id| *id == "configure.boot");
        let package = ids.iter().position(|id| *id == "boot.packages");
        assert!(options.is_some() && options < package, "{distro}: {ids:?}");
    }
    let arch = plan_for("arch", &json!({ "boot": { "loader": "systemd-boot" } }));
    assert!(!ids(&arch).contains(&"configure.boot"));
}

#[test]
fn swap_for_hibernation_holds_all_memory() {
    let plan = plan_for(
        "arch",
        &json!({
            "disk": { "swap": { "type": "partition" } },
            "encryption": { "hibernation": true },
        }),
    );
    let swap = layout(&plan)
        .into_iter()
        .find(|(name, ..)| name == "swap")
        .unwrap();
    assert_eq!(swap.2.as_deref(), Some("16G"));
}

#[test]
fn dual_boot_keeps_the_other_system() {
    let plan = plan_on(
        &config(
            "ubuntu",
            &json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } }),
        ),
        Some(&windows_computer("ntfs")),
    );
    assert_order(&plan, &["disk.shrink", "disk.partition", "disk.format"]);
    let fates: Vec<_> = plan.disks[0]
        .partitions
        .iter()
        .map(|partition| partition.fate)
        .collect();
    assert_eq!(fates, [PartitionFate::Keep, PartitionFate::Shrink]);
    let format = plan
        .steps
        .iter()
        .find(|step| step.id == "disk.format")
        .unwrap();
    let action = serde_json::to_value(&format.action).unwrap();
    let formatted: Vec<_> = action["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|partition| partition["name"].as_str().unwrap())
        .collect();
    assert!(!formatted.contains(&"esp"), "formats the shared ESP");
}

#[test]
fn a_manual_layout_only_touches_marked_partitions() {
    let plan = plan_on(
        &config(
            "arch",
            &json!({ "disk": { "scheme": "manual", "partitions": [
                { "action": "keep", "device": format!("{DISK}-part1"), "mount": "/boot/efi" },
                { "action": "format", "device": "/dev/nvme0n1p2", "mount": "/", "filesystem": "ext4" },
            ] } }),
        ),
        Some(&windows_computer("ntfs")),
    );
    let fates: Vec<_> = plan.disks[0]
        .partitions
        .iter()
        .map(|partition| partition.fate)
        .collect();
    assert_eq!(fates, [PartitionFate::Keep, PartitionFate::Erase]);
}

/// A computer whose second partition is btrfs, with `/home` where `folder` says.
fn computer_with_home(folder: &Value) -> Hardware {
    let mut hardware = windows_computer("btrfs");
    let mut home =
        json!({ "path": "/home", "device": format!("{DISK}-part2"), "filesystem": "btrfs" });
    json_patch::merge(&mut home, folder);
    hardware.folders = Some(vec![serde_json::from_value(home).unwrap()]);
    hardware
}

fn keep_home(changes: &Value) -> Config {
    let mut keep = json!({ "disk": { "keep": ["/home"] } });
    json_patch::merge(&mut keep, changes);
    config("arch", &keep)
}

fn changes_of(plan: &Plan) -> Vec<(String, String)> {
    let action = action(plan, "disk.partition");
    let partitions = action["partitions"].as_array().unwrap();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let change = |partition: &Value| (text(&partition["change"]), text(&partition["name"]));
    partitions.iter().map(change).collect()
}

#[test]
fn a_kept_partition_stays_and_the_others_make_room() {
    let hardware = computer_with_home(&json!({ "encrypted": true }));
    let encrypted = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
    let plan = plan_on(&keep_home(&encrypted), Some(&hardware));
    let expected = [
        ("delete", "old-1"),
        ("create", "esp"),
        ("create", "boot"),
        ("create", "root"),
        ("keep", "home"),
    ];
    let expected = expected.map(|(change, name)| (change.to_owned(), name.to_owned()));
    assert_eq!(changes_of(&plan), expected);
    assert_eq!(partition(&plan, "home")["mount"], json!("/home"));
    assert_eq!(partition(&plan, "home")["locked"], json!(true));
    let fates: Vec<_> = plan.disks[0]
        .partitions
        .iter()
        .map(|found| found.fate)
        .collect();
    assert_eq!(fates, [PartitionFate::Erase, PartitionFate::Keep]);
    assert!(plan.erases_data);
    let action = action(&plan, "disk.partition");
    assert_eq!(action["erase_disk"], json!(false));
}

#[test]
fn a_kept_subvolume_shares_its_partition_with_the_new_system() {
    let hardware = computer_with_home(&json!({ "subvolume": "home", "with_system": true }));
    let config = keep_home(&json!({ "disk": {
        "filesystem": "btrfs",
        "subvolumes": [{ "name": "@", "mount": "/" }, { "name": "@home", "mount": "/home" }],
    } }));
    let plan = plan_on(&config, Some(&hardware));
    let expected = [("delete", "old-1"), ("create", "esp"), ("clear", "root")];
    let expected = expected.map(|(change, name)| (change.to_owned(), name.to_owned()));
    assert_eq!(changes_of(&plan), expected);
    assert_eq!(partition(&plan, "root")["keeps"], json!(["home"]));
    // The new system uses the old name.
    let format = action(&plan, "disk.format");
    assert_eq!(
        format["subvolumes"],
        json!([{ "name": "@", "mount": "/" }, { "name": "home", "mount": "/home" }])
    );
    assert_eq!(plan.disks[0].partitions[1].fate, PartitionFate::Erase);
    assert_eq!(plan.disks[0].partitions[1].keeps, ["/home"]);
    let step = plan
        .steps
        .iter()
        .find(|step| step.id == "disk.format")
        .unwrap();
    assert_eq!(step.description, "Erase the old system except /home");
    assert!(step.destroys_data);
}

#[test]
fn the_new_system_never_lands_next_to_the_kept_subvolumes() {
    let hardware = computer_with_home(&json!({ "subvolume": "@home", "with_system": true }));
    let config = keep_home(&json!({ "disk": { "filesystem": "btrfs" } }));
    let format = action(&plan_on(&config, Some(&hardware)), "disk.format");
    assert_eq!(
        format["subvolumes"],
        json!([{ "name": "@", "mount": "/" }, { "name": "@home", "mount": "/home" }])
    );
}

fn needs(plan: &Plan, kind: NeedKind) -> Vec<&str> {
    plan.needs
        .iter()
        .filter(|need| need.kind == kind)
        .filter_map(|need| need.provide_with.as_deref())
        .collect()
}

#[test]
fn erasing_data_needs_its_own_consent() {
    const FLAG: &str = "--i-understand-data-risk";
    let config = config("arch", &json!({}));
    let empty = plan_on(&config, Some(&computer(&[])));
    assert!(!needs(&empty, NeedKind::Confirmation).contains(&FLAG));
    assert!(!empty.erases_data);

    let used = plan_on(&config, Some(&windows_computer("ntfs")));
    assert!(needs(&used, NeedKind::Confirmation).contains(&FLAG));
    assert!(used.erases_data);
    assert!(
        used.steps
            .iter()
            .find(|step| step.id == "disk.partition")
            .unwrap()
            .destroys_data
    );

    // Nothing is known about another computer's disk, so it may hold data.
    let unknown = plan_on(&config, None);
    assert!(needs(&unknown, NeedKind::Confirmation).contains(&FLAG));
}

#[test]
fn a_disk_with_a_filesystem_but_no_partitions_holds_data() {
    let mut hardware = computer(&[]);
    hardware.disks[0].filesystem = Some("ext4".to_owned());
    let plan = plan_on(&config("arch", &json!({})), Some(&hardware));
    assert!(plan.erases_data);
    assert_eq!(plan.disks[0].filesystem.as_deref(), Some("ext4"));
}

#[test]
fn raid_lists_every_disk_it_erases() {
    let mut hardware = computer(&[]);
    let mut second = hardware.disks[0].clone();
    second.path = "/dev/nvme1n1".to_owned();
    second.ids = vec!["/dev/disk/by-id/second".to_owned()];
    second.partitions = vec![Partition {
        path: "/dev/nvme1n1p1".to_owned(),
        ids: Vec::new(),
        size_bytes: 1 << 30,
        used_bytes: None,
        filesystem: Some("ext4".to_owned()),
        label: Some("photos".to_owned()),
        mounted: false,
        inside: Vec::new(),
    }];
    hardware.disks.push(second);
    let plan = plan_on(
        &config(
            "arch",
            &json!({ "disk": { "raid": { "level": "raid1", "disks": [DISK, "/dev/disk/by-id/second"] } } }),
        ),
        Some(&hardware),
    );
    assert_eq!(plan.disks.len(), 2);
    assert_eq!(plan.disks[1].partitions[0].label.as_deref(), Some("photos"));
    assert_eq!(plan.disks[1].partitions[0].fate, PartitionFate::Erase);
    assert!(plan.erases_data);
}

#[test]
fn a_disk_image_erases_nothing() {
    let plan = plan_for(
        "debian",
        &json!({ "disk": { "target": "image", "image": { "path": "a.qcow2", "format": "qcow2", "size": "20G" } } }),
    );
    assert!(!plan.erases_data);
    assert_eq!(plan.disks, [] as [tuxsculpt::plan::AffectedDisk; 0]);
    assert!(plan.steps.iter().all(|step| !step.destroys_data));
    assert_order(&plan, &["image.create", "disk.partition", "image.finish"]);
}

#[test]
fn lists_the_secrets_it_needs_and_how_to_give_them() {
    let plan = plan_for(
        "arch",
        &json!({
            "network": { "wifi": [{ "ssid": "Home", "passphrase": { "secret": "wifi_home" } }] },
        }),
    );
    assert_eq!(
        needs(&plan, NeedKind::Secret),
        ["tuxsculpt_wifi_home", "tuxsculpt_me"]
    );
}

#[test]
fn asks_for_secrets_the_config_does_not_name() {
    let plan = plan_for(
        "arch",
        &json!({
            "encryption": { "luks": true },
            "apps": { "git": { "user": "me", "ssh_key": "generate" } },
        }),
    );
    let unnamed: Vec<_> = plan
        .needs
        .iter()
        .filter(|need| need.kind == NeedKind::Secret && need.provide_with.is_none())
        .map(|need| need.path.as_deref().unwrap())
        .collect();
    assert_eq!(
        unnamed,
        ["encryption.passphrase", "apps.git.ssh_key_passphrase"]
    );
}

#[test]
fn password_hashes_never_appear_in_a_plan() {
    let hash = "$6$examplesalt$0123456789012345678901234567890123456789";
    let plan = plan_for(
        "arch",
        &json!({ "users": { "accounts": [{ "name": "me", "admin": true, "password_hash": hash }] } }),
    );
    let text = serde_json::to_string(&plan).unwrap();
    assert!(!text.contains("examplesalt"), "{text}");
}

#[test]
fn lists_the_code_a_config_runs() {
    let plan = plan_for(
        "arch",
        &json!({
            "post_install": { "scripts": ["./setup.sh"] },
            "dotfiles": { "repo": "https://example.com/dots", "user": "me", "method": "script" },
            "kernel": { "build": "source", "version": "6.12.8", "patches": ["a.patch"] },
            "package_management": { "third_party_repos": ["cachyos"] },
            "apps": { "catalog": ["claude-code", "vscode"], "custom": { "pacman": ["htop"], "aur": ["foo"] } },
        }),
    );
    let code: Vec<_> = plan
        .runs_code
        .iter()
        .map(|code| (code.kind, code.source.as_str(), code.user.as_str()))
        .map(|(kind, source, user)| {
            format!(
                "{} {source} as {user}",
                serde_json::to_value(kind).unwrap().as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        code,
        [
            "script ./setup.sh as root",
            "dotfiles-script https://example.com/dots as me",
            "kernel-patch a.patch as root",
            "third-party-repo cachyos as root",
            "aur-package visual-studio-code-bin as root",
            "aur-package foo as root",
            "install-script https://claude.ai/install.sh as me",
            "custom-package htop as root",
        ]
    );
    assert!(needs(&plan, NeedKind::Confirmation).contains(&"--allow-scripts"));
}

#[test]
fn a_config_without_scripts_needs_no_consent_for_them() {
    let plan = plan_for("arch", &json!({ "apps": { "catalog": ["firefox"] } }));
    assert!(plan.runs_code.is_empty(), "{:#?}", plan.runs_code);
    assert!(plan.needs.iter().all(|need| need.kind == NeedKind::Secret));
}

#[test]
fn flatpak_apps_set_up_flathub_first() {
    let plan = plan_for("debian", &json!({ "apps": { "catalog": ["obsidian"] } }));
    assert_order(&plan, &["packages.flathub", "packages.flatpak"]);
}

#[test]
fn repos_are_added_before_their_packages() {
    let plan = plan_for("debian", &json!({ "apps": { "catalog": ["vscode"] } }));
    assert_order(&plan, &["repo.vscode", "packages.repo.vscode"]);
}

#[test]
fn the_plan_id_ignores_how_full_a_running_system_is() {
    let dual_boot =
        json!({ "disk": { "scheme": "dual-boot" }, "dual_boot": { "system": "windows" } });
    let config = config("arch", &dual_boot);
    let id = |used| {
        let mut computer = windows_computer("ntfs");
        computer.disks[0].partitions[1].used_bytes = Some(used);
        plan_on(&config, Some(&computer)).plan_id
    };
    assert_eq!(id(20_000_000_000), id(20_000_004_096));
}

#[test]
fn the_plan_id_changes_with_the_config_and_the_disk() {
    let base = config("arch", &json!({}));
    let id = |config: &Config, hardware: &Hardware| plan_on(config, Some(hardware)).plan_id;
    let empty = computer(&[]);
    assert_eq!(id(&base, &empty), id(&base, &empty));
    assert_ne!(id(&base, &empty), id(&base, &windows_computer("ntfs")));
    let timeout = config("arch", &json!({ "boot": { "timeout_seconds": 1 } }));
    assert_ne!(id(&base, &empty), id(&timeout, &empty));
    let hash = |text: &str| {
        config(
            "arch",
            &json!({ "users": { "accounts": [{ "name": "me", "password_hash": format!("$6$salt${}", text.repeat(20)) }] } }),
        )
    };
    assert_ne!(id(&hash("a"), &empty), id(&hash("b"), &empty));
}

#[test]
fn a_config_with_errors_has_no_plan() {
    let problems = plan(
        &config("alpine", &json!({ "init": "systemd" })),
        None,
        TODAY,
    )
    .unwrap_err();
    assert!(problems.iter().any(|problem| problem.code == "unavailable"));
}

/// Returns every package the plan installs.
fn installed(plan: &Plan) -> Vec<String> {
    plan.steps
        .iter()
        .map(|step| serde_json::to_value(&step.action).unwrap())
        .filter_map(|action| action["packages"].as_array().cloned())
        .flatten()
        .filter_map(|package| package.as_str().map(str::to_owned))
        .collect()
}

#[test]
fn compiled_drivers_get_the_headers_of_the_chosen_kernel() {
    let packages = |distro: &str, changes: Value, gpu: &str| {
        installed(&plan_on(&config(distro, &changes), Some(&computer(&[gpu]))))
    };
    let nvidia = json!({ "policy": "proprietary" });
    let zen = packages(
        "arch",
        json!({ "kernel": { "variant": "zen" }, "graphics": nvidia }),
        RTX_4090,
    );
    assert!(zen.contains(&"linux-zen-headers".to_owned()), "{zen:?}");
    assert!(!zen.contains(&"linux-headers".to_owned()), "{zen:?}");
    let debian = packages("debian", json!({ "graphics": nvidia }), RTX_4090);
    assert!(
        debian.contains(&"linux-headers-amd64".to_owned()),
        "{debian:?}"
    );
    let liquorix = packages(
        "ubuntu",
        json!({
            "kernel": { "source": "liquorix" },
            "package_management": { "third_party_repos": ["liquorix"] },
            "graphics": nvidia,
        }),
        RTX_4090,
    );
    assert!(
        liquorix.contains(&"linux-headers-liquorix-amd64".to_owned()),
        "{liquorix:?}"
    );

    // Nothing to compile.
    let ubuntu = packages("ubuntu", json!({ "graphics": nvidia }), RTX_4090);
    let amd = packages("arch", json!({}), "1002:744c");
    for packages in [ubuntu, amd] {
        assert!(
            !packages.iter().any(|name| name.contains("headers")),
            "{packages:?}"
        );
    }
}

#[test]
fn languages_come_from_the_distro_unless_a_version_manager_is_chosen() {
    let packages = |manager: Value| {
        installed(&plan_for(
            "debian",
            &json!({ "dev_envs": { "version_manager": manager, "envs": { "ruby": {}, "php": {} } } }),
        ))
    };
    for manager in [Value::Null, json!("none")] {
        assert!(packages(manager).contains(&"ruby".to_owned()));
    }
    let managed = packages(json!("mise"));
    assert!(!managed.contains(&"ruby".to_owned()), "{managed:?}");
    // No version manager covers PHP well.
    assert!(managed.contains(&"php-cli".to_owned()), "{managed:?}");
}

#[test]
fn versions_reach_what_installs_the_language() {
    let tools = |manager: &str, envs: Value| {
        plan_for(
            "debian",
            &json!({ "dev_envs": { "version_manager": manager, "envs": envs } }),
        )
    };
    let envs = json!({ "java": { "version": "21" }, "kotlin": {}, "go": { "version": "1.26", "tools": ["gopls"] } });
    let mise = tools("mise", envs.clone());
    // Kotlin needs any Java, so it uses the chosen one.
    assert_eq!(
        action(&mise, "packages.mise")["tools"],
        json!([
            "go@1.26",
            "go:golang.org/x/tools/gopls",
            "java@21",
            "kotlin@latest"
        ])
    );
    assert_eq!(action(&mise, "packages.mise")["users"], json!(["me"]));

    let native = tools("native", envs);
    let recipes: Vec<_> = native
        .steps
        .iter()
        .filter(|step| step.id.starts_with("packages.tool."))
        .map(|step| serde_json::to_value(&step.action).unwrap()["recipe"].clone())
        .collect();
    assert_eq!(
        recipes,
        [
            "go 1.26",
            "go-tool golang.org/x/tools/gopls@latest",
            "sdkman java 21",
            "sdkman java",
            "sdkman kotlin"
        ]
    );
}

#[test]
fn mise_is_installed_when_only_the_tools_of_a_language_need_it() {
    let lua = json!({ "manager": "mise", "tools": ["lua-language-server"] });
    let plan = plan_for("arch", &json!({ "dev_envs": { "envs": { "lua": lua } } }));
    let tools = action(&plan, "packages.mise")["tools"].clone();
    assert_eq!(tools, json!(["lua-language-server"]));
    assert!(installed(&plan).contains(&"mise".to_owned()));
}

#[test]
fn installers_that_would_ask_or_get_lost_have_recipes() {
    let shell = plan_for("fedora", &json!({ "shell": { "profile": "nushell" } }));
    assert_eq!(action(&shell, "desktop.tool.1")["recipe"], "starship");
    let dotfiles = json!({ "repo": "https://example.com/d", "user": "me", "method": "chezmoi" });
    let dotfiles = plan_for("debian", &json!({ "dotfiles": dotfiles }));
    assert_eq!(action(&dotfiles, "desktop.tool.1")["recipe"], "chezmoi");
    assert_order(&dotfiles, &["desktop.tool.1", "dotfiles.apply"]);
}

#[test]
fn only_rust_has_a_toolchain() {
    let envs = json!({ "go": { "toolchain": "1.26" }, "rust": { "toolchain": "nightly" } });
    let changes = json!({ "dev_envs": { "version_manager": "native", "envs": envs } });
    let plan = plan_for("arch", &changes);
    assert_eq!(action(&plan, "packages.tool.1")["recipe"], "go");
    assert_eq!(action(&plan, "packages.tool.2")["recipe"], "rust nightly");
}

#[test]
fn language_servers_follow_the_environments() {
    let plan = plan_for(
        "arch",
        &json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "go": {}, "rust": {}, "cpp": {} } } }),
    );
    let tools = action(&plan, "packages.mise")["tools"].clone();
    assert_eq!(tools, json!(["go@latest", "go:golang.org/x/tools/gopls"]));
    assert!(installed(&plan).contains(&"clang".to_owned()));
    let text = serde_json::to_string(&plan.steps).unwrap();
    assert!(text.contains("rust-component rust-analyzer"), "{text}");
}

#[test]
fn tools_in_home_folders_are_listed_for_each_user() {
    let plan = plan_for(
        "debian",
        &json!({
            "users": { "accounts": [{ "name": "ana", "admin": true }, { "name": "rui" }] },
            "dev_envs": { "envs": { "python": { "tools": ["ruff"] } } },
        }),
    );
    let code: Vec<_> = plan
        .runs_code
        .iter()
        .map(|code| (code.source.as_str(), code.user.as_str(), code.path.as_str()))
        .collect();
    let python = "dev_envs.envs.python";
    let ruff = "dev_envs.envs.python.tools[0]";
    assert_eq!(
        code,
        [
            ("https://astral.sh/uv/install.sh", "ana", python),
            ("https://astral.sh/uv/install.sh", "rui", python),
            ("uv-python", "ana", python),
            ("uv-python", "rui", python),
            ("uv-tool ruff", "ana", ruff),
            ("uv-tool ruff", "rui", ruff),
        ]
    );
}

#[test]
fn aur_packages_get_the_tools_that_build_them() {
    let plan = plan_for("arch", &json!({ "apps": { "custom": { "aur": ["foo"] } } }));
    assert_order(&plan, &["packages.native", "packages.aur"]);
    let packages = installed(&plan);
    for tool in ["base-devel", "git"] {
        assert!(packages.contains(&tool.to_owned()), "{packages:?}");
    }
}

#[test]
fn settings_are_written_after_the_packages_that_own_them() {
    let plan = plan_for(
        "debian",
        &json!({
            "package_management": { "parallel_downloads": 5 },
            "apps": { "catalog": ["vscode"] },
            "network": { "manager": "networkmanager" },
            "security": { "firewall": "nftables" },
        }),
    );
    // Package manager settings and repos decide where packages come from.
    assert_order(
        &plan,
        &[
            "configure.package_management",
            "repo.vscode",
            "system.packages",
            "configure.network",
        ],
    );
    assert_order(&plan, &["packages.native", "configure.security"]);
}

#[test]
fn the_summary_and_the_steps_agree_on_erasing() {
    let layout = |action: &str| {
        json!({ "disk": { "scheme": "manual", "partitions": [
            { "action": "keep", "device": format!("{DISK}-part1"), "mount": "/boot/efi" },
            { "action": action, "device": format!("{DISK}-part2") },
            { "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" },
        ] } })
    };
    let cases = [
        (json!({}), true),
        (json!({ "dual_boot": { "system": "windows" } }), false),
        (
            json!({ "dual_boot": { "system": "windows", "linux_size": "100G" } }),
            true,
        ),
        (layout("keep"), false),
        (layout("delete"), true),
        (layout("format"), true),
    ];
    for (changes, erases) in cases {
        for hardware in [Some(windows_computer("ntfs")), None] {
            let plan = plan_on(&config("arch", &changes), hardware.as_ref());
            let destroys = plan.steps.iter().any(|step| step.destroys_data);
            assert_eq!((plan.erases_data, destroys), (erases, erases), "{changes}");
            if hardware.is_some() {
                let kept = plan.disks[0]
                    .partitions
                    .iter()
                    .all(|partition| partition.fate == PartitionFate::Keep);
                assert_eq!(kept, !erases, "{changes}");
            }
        }
    }
}

/// Returns what a step does, as JSON.
#[track_caller]
fn action(plan: &Plan, id: &str) -> Value {
    let step = plan.steps.iter().find(|step| step.id == id);
    let step = step.unwrap_or_else(|| panic!("no step {id} in {:#?}", ids(plan)));
    serde_json::to_value(&step.action).unwrap()
}

fn root(filesystem: &str) -> Value {
    json!({ "action": "create", "mount": "/", "filesystem": filesystem, "size": "50G" })
}

#[test]
fn creating_partitions_erases_a_filesystem_on_the_whole_disk() {
    let mut hardware = computer(&[]);
    hardware.disks[0].filesystem = Some("crypto_LUKS".to_owned());
    let esp =
        json!({ "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" });
    let changes = json!({ "disk": { "scheme": "manual", "partitions": [esp, root("ext4")] } });
    let plan = plan_on(&config("arch", &changes), Some(&hardware));
    assert!(plan.erases_data);
    let step = plan.steps.iter().find(|step| step.id == "disk.partition");
    assert!(step.unwrap().destroys_data);
    assert!(needs(&plan, NeedKind::Confirmation).contains(&"--i-understand-data-risk"));
}

#[test]
fn replacing_a_disk_image_needs_consent() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("old.img");
    let changes =
        json!({ "disk": { "target": "image", "image": { "path": path, "size": "20G" } } });
    let config = config("debian", &changes);
    assert!(!plan_on(&config, None).erases_data);

    std::fs::write(&path, "data").unwrap();
    let plan = plan_on(&config, None);
    assert!(plan.erases_data);
    let destroys: Vec<_> = plan
        .steps
        .iter()
        .filter(|step| step.destroys_data)
        .map(|step| step.id.as_str())
        .collect();
    assert_eq!(destroys, ["image.create"]);
    let need = &plan.needs[0];
    assert_eq!(need.path.as_deref(), Some("disk.image.path"));
    assert_eq!(
        need.provide_with.as_deref(),
        Some("--i-understand-data-risk")
    );
}

#[test]
fn swap_gets_a_random_key_without_encrypting_the_rest() {
    let plan = plan_for(
        "arch",
        &json!({
            "disk": { "swap": { "type": "partition" } },
            "privacy": { "amnesic": { "swap": "random-key" } },
        }),
    );
    assert_eq!(action(&plan, "disk.encrypt")["partitions"], json!(["swap"]));
    assert_eq!(action(&plan, "disk.encrypt")["unlock"], json!([]));
}

#[test]
fn encrypted_boot_includes_the_boot_partition() {
    let encrypted = |changes: Value, encrypted_boot: bool| {
        let mut changes = changes;
        changes["encryption"] = json!({ "luks": true, "encrypted_boot": encrypted_boot });
        let plan = plan_on(&config("arch", &changes), Some(&windows_computer("ntfs")));
        action(&plan, "disk.encrypt")["partitions"].clone()
    };
    let boot = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    let layout = manual(&[boot, root("ext4")]);
    assert_eq!(encrypted(layout.clone(), true), json!(["boot", "root"]));
    assert_eq!(encrypted(layout, false), json!(["root"]));
}

#[test]
fn dotfile_managers_and_other_kernel_sources_run_code() {
    for method in ["auto", "chezmoi", "yadm", "script"] {
        let plan = plan_for(
            "arch",
            &json!({ "dotfiles": { "repo": "https://example.com/d", "user": "me", "method": method } }),
        );
        assert_eq!(plan.runs_code[0].path, "dotfiles.repo", "{method}");
        assert!(
            needs(&plan, NeedKind::Confirmation).contains(&"--allow-scripts"),
            "{method}"
        );
    }
    let kernel = |from: &str| {
        let plan = plan_for(
            "arch",
            &json!({ "kernel": { "build": "source", "version": "6.12.8", "from": from } }),
        );
        plan.runs_code
            .iter()
            .map(|code| (code.source.clone(), code.path.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(kernel("kernel.org"), []);
    let fork = "https://example.com/linux.git";
    assert_eq!(kernel(fork), [(fork.to_owned(), "kernel.from".to_owned())]);
}

#[test]
fn lists_every_disk_a_manual_layout_changes() {
    let mut hardware = windows_computer("ntfs");
    add_disk(&mut hardware, "/dev/sda", "/dev/disk/by-id/b");
    add_disk(&mut hardware, "/dev/sdb", "/dev/disk/by-id/c");
    let partition = |path: &str| Partition {
        path: path.to_owned(),
        ..hardware.disks[0].partitions[1].clone()
    };
    let (photos, kept) = (partition("/dev/sda1"), partition("/dev/sdb1"));
    hardware.disks[1].partitions = vec![Partition {
        ids: Vec::new(),
        ..photos
    }];
    hardware.disks[2].partitions = vec![Partition {
        ids: Vec::new(),
        filesystem: Some("ext4".to_owned()),
        ..kept
    }];
    let layout = manual(&[
        root("ext4"),
        json!({ "action": "create", "disk": "/dev/nvme0n1", "mount": "/srv", "filesystem": "ext4", "size": "1G" }),
        json!({ "action": "format", "device": "/dev/sda1", "mount": "/home", "filesystem": "ext4" }),
        json!({ "action": "keep", "device": "/dev/sdb1", "mount": "/media" }),
    ]);
    let plan = plan_on(&config("arch", &layout), Some(&hardware));
    let disks: Vec<_> = plan.disks.iter().map(|disk| disk.path.as_str()).collect();
    assert_eq!(disks, [DISK, "/dev/disk/by-id/b"]);
    assert_eq!(plan.disks[1].partitions[0].fate, PartitionFate::Erase);
    assert_eq!(action(&plan, "disk.partition")["disks"], json!(disks));
}

#[test]
fn formatting_a_volume_lists_it_with_its_disk() {
    let mut hardware = windows_computer("crypto_LUKS");
    let home = Partition {
        path: "/dev/mapper/vg-home".to_owned(),
        ids: Vec::new(),
        ..hardware.disks[0].partitions[1].clone()
    };
    hardware.disks[0].volumes = vec![home];
    let layout = manual(&[
        root("ext4"),
        json!({ "action": "format", "device": "/dev/mapper/vg-home", "mount": "/home", "filesystem": "ext4" }),
    ]);
    let plan = plan_on(&config("arch", &layout), Some(&hardware));
    let last = plan.disks[0].partitions.last().unwrap();
    assert_eq!(
        (last.path.as_str(), last.fate),
        ("/dev/mapper/vg-home", PartitionFate::Erase)
    );
}

#[test]
fn a_manual_root_partition_is_formatted_without_naming_a_filesystem() {
    let layout = manual(&[json!({ "action": "create", "mount": "/", "size": "50G" })]);
    let plan = plan_on(&config("arch", &layout), Some(&windows_computer("ntfs")));
    let formatted = action(&plan, "disk.format")["partitions"].clone();
    assert_eq!(formatted[0]["name"], "root");
    assert_eq!(formatted[0]["filesystem"], "ext4");
}

/// Returns the partitions of a plan, by name.
#[track_caller]
fn partition(plan: &Plan, name: &str) -> Value {
    let partitions = action(plan, "disk.partition")["partitions"].clone();
    let mut partitions = partitions.as_array().unwrap().iter();
    let found = partitions.find(|partition| partition["name"] == name);
    found.unwrap_or_else(|| panic!("no {name}")).clone()
}

#[test]
fn a_manual_layout_names_the_partitions_that_start_the_system() {
    let boot = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    let plan = plan_on(
        &config("arch", &manual(&[boot, root("ext4")])),
        Some(&windows_computer("ntfs")),
    );
    // The config doesn't say what the kept one has.
    assert_eq!(partition(&plan, "esp")["filesystem"], "vfat");
    assert_eq!(partition(&plan, "esp")["change"], "keep");
    assert_eq!(partition(&plan, "boot")["mount"], "/boot");
    // systemd-boot reads kernels from it.
    let esp = json!({ "action": "create", "mount": "/boot", "filesystem": "vfat", "size": "1G" });
    let mut layout = json!({ "disk": { "scheme": "manual", "partitions": [esp, root("ext4")] } });
    layout["boot"] = json!({ "loader": "systemd-boot" });
    let plan = plan_on(&config("arch", &layout), Some(&computer(&[])));
    assert_eq!(partition(&plan, "esp")["mount"], "/boot");
}

#[test]
fn a_manual_layout_on_a_bios_computer_has_room_for_grub() {
    let mut hardware = computer(&[]);
    hardware.firmware = Firmware::Bios;
    let layout = |table: &str| {
        let disk = json!({ "scheme": "manual", "table": table, "partitions": [root("ext4")] });
        let plan = plan_on(&config("arch", &json!({ "disk": disk })), Some(&hardware));
        layout(&plan)
            .into_iter()
            .map(|(name, ..)| name)
            .collect::<Vec<_>>()
    };
    assert_eq!(layout("gpt"), ["bios", "root"]);
    assert_eq!(layout("mbr"), ["root"]);
}

#[test]
fn a_kept_encrypted_partition_is_only_unlocked() {
    let mut hardware = windows_computer("crypto_LUKS");
    hardware.disks[0].partitions[1].label = None;
    let boot = json!({ "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" });
    let home = json!({ "action": "keep", "device": "/dev/nvme0n1p2", "mount": "/home", "filesystem": "ext4" });
    let mut layout = manual(&[boot, home, root("ext4")]);
    layout["encryption"] = json!({ "luks": true, "passphrase": { "secret": "disk" } });
    let plan = plan_on(&config("arch", &layout), Some(&hardware));
    assert_eq!(partition(&plan, "home")["locked"], true);
    assert_eq!(action(&plan, "disk.encrypt")["partitions"], json!(["root"]));
    let formatted = action(&plan, "disk.format")["partitions"].to_string();
    assert!(!formatted.contains("home"), "{formatted}");
}

#[test]
fn manual_layouts_get_the_swap_partition_the_config_asks_for() {
    let mut changes = manual(&[root("ext4")]);
    changes["disk"]["swap"] = json!({ "type": "partition", "size": "8G" });
    let plan = plan_on(&config("arch", &changes), Some(&windows_computer("ntfs")));
    let swap: Vec<_> = layout(&plan)
        .into_iter()
        .filter(|(name, ..)| name == "swap")
        .map(|(.., size)| size)
        .collect();
    assert_eq!(swap, [Some("8G".to_owned())]);
}

#[test]
fn actions_carry_every_setting() {
    let mut changes = manual(&[
        json!({ "action": "create", "mount": "/", "filesystem": "ext4", "label": "system" }),
    ]);
    changes["users"] = json!({ "accounts": [{ "name": "me", "full_name": "Ada Example", "login_shell": "fish", "admin": true }] });
    changes["dotfiles"] = json!({ "repo": "https://example.com/d", "user": "me", "method": "stow", "packages": ["nvim"] });
    changes["post_install"] = json!({ "files": [{ "source": "a", "destination": "/etc/a", "owner": "me", "mode": "0600" }] });
    changes["kernel"] = json!({ "source": "mainline", "version": "6.18.1" });
    let plan = plan_on(&config("ubuntu", &changes), Some(&windows_computer("ntfs")));
    assert_eq!(
        action(&plan, "disk.partition")["partitions"][1]["label"],
        "system"
    );
    let user = action(&plan, "users.me");
    assert_eq!(user["full_name"], "Ada Example");
    assert_eq!(user["login_shell"], "fish");
    assert_eq!(action(&plan, "dotfiles.apply")["packages"], json!(["nvim"]));
    let file = action(&plan, "post_install.file./etc/a");
    assert_eq!(
        (&file["owner"], &file["mode"]),
        (&json!("me"), &json!("0600"))
    );
    assert_eq!(action(&plan, "system.release.1")["version"], "6.18.1");
    let release = plan.steps.iter().find(|step| step.id == "system.release.1");
    assert!(release.unwrap().description.contains("6.18.1"));
}

#[test]
fn package_managers_are_set_up_before_their_packages() {
    let homebrew = plan_for(
        "arch",
        &json!({ "apps": { "custom": { "homebrew": ["jq"] } } }),
    );
    assert_order(
        &homebrew,
        &["packages.installer.homebrew", "packages.homebrew"],
    );

    let nix = json!({ "apps": { "custom": { "nix": ["hello"] } } });
    let mut with_install = nix.clone();
    with_install["config_management"] = json!({ "nix": { "install": true } });
    for changes in [nix, with_install] {
        let plan = plan_for("arch", &changes);
        assert_order(&plan, &["packages.native", "packages.nix"]);
        let count = installed(&plan)
            .iter()
            .filter(|name| *name == "nix")
            .count();
        assert_eq!(count, 1, "{changes}");
        assert!(
            action(&plan, "packages.native")["packages"]
                .as_array()
                .unwrap()
                .contains(&json!("nix"))
        );
    }

    // mise provides Node.js, so npm only works after it's set up.
    let npm = plan_for(
        "arch",
        &json!({
            "apps": { "catalog": ["codex"] },
            "dev_envs": { "version_manager": "mise", "envs": { "node": {} } },
        }),
    );
    assert_order(&npm, &["packages.mise", "packages.tool.1"]);
    assert_eq!(
        action(&npm, "packages.tool.1")["recipe"],
        "npm @openai/codex"
    );
}

#[test]
fn grub_packages_fit_the_firmware() {
    for (distro, bios, uefi) in [
        ("arch", "grub", "efibootmgr"),
        ("debian", "grub-pc", "grub-efi-amd64"),
        ("ubuntu", "grub-pc", "grub-efi-amd64"),
        ("fedora", "grub2-pc", "grub2-efi-x64"),
        ("alpine", "grub-bios", "grub-efi"),
    ] {
        let packages = |firmware: &str| {
            let changes = json!({ "boot": { "firmware": firmware } });
            action(&plan_for(distro, &changes), "boot.packages")["packages"].clone()
        };
        let has =
            |packages: &Value, name: &str| packages.as_array().unwrap().contains(&json!(name));
        let (on_bios, on_uefi) = (packages("bios"), packages("uefi"));
        assert!(has(&on_bios, bios), "{distro}: {on_bios}");
        assert!(!has(&on_bios, uefi), "{distro}: {on_bios}");
        assert!(has(&on_uefi, uefi), "{distro}: {on_uefi}");
    }
}

#[test]
fn new_partitions_on_an_unknown_disk_may_erase_data() {
    let config = config(
        "arch",
        &json!({ "boot": { "firmware": "uefi" }, "disk": { "scheme": "manual", "partitions": [
            { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" },
        ] } }),
    );
    let mut other = computer(&[]);
    other.disks[0].path = "/dev/sda".to_owned();
    other.disks[0].ids.clear();
    assert!(!plan_on(&config, Some(&computer(&[]))).erases_data);
    for hardware in [None, Some(&other)] {
        assert!(plan_on(&config, hardware).erases_data);
    }
}

#[test]
fn dotfiles_that_are_only_files_need_no_consent() {
    for method in ["stow", "bare", "copy"] {
        let plan = plan_for(
            "arch",
            &json!({ "dotfiles": { "repo": "https://example.com/d", "user": "me", "method": method } }),
        );
        assert!(
            !needs(&plan, NeedKind::Confirmation).contains(&"--allow-scripts"),
            "{method}"
        );
    }
}

#[test]
fn users_join_groups_after_the_packages_that_create_them() {
    let plan = plan_for(
        "arch",
        &json!({
            "apps": { "catalog": ["docker"] },
            "desktop": { "environments": ["kde"] },
            "users": { "accounts": [
                { "name": "me", "admin": true, "groups": ["docker", "video"] },
                { "name": "ada" },
            ] },
        }),
    );
    assert_order(
        &plan,
        &[
            "users.me",
            "packages.native",
            "desktop.packages",
            "users.me.groups",
            "services.enable",
        ],
    );
    let join = action(&plan, "users.me.groups");
    assert_eq!(join["user"], "me");
    assert_eq!(join["groups"], json!(["docker", "video"]));
    assert!(!ids(&plan).contains(&"users.ada.groups"));
    assert!(plan.steps.is_sorted_by_key(|step| step.phase));
}

#[test]
fn a_repeated_service_is_turned_off_once() {
    let plan = plan_for(
        "arch",
        &json!({ "services": { "disable": ["cups", "bluetooth", "cups"] } }),
    );
    assert_eq!(
        action(&plan, "services.disable")["services"],
        json!(["cups", "bluetooth"])
    );
}

#[test]
fn own_dotfiles_only_replace_the_shell_profile() {
    let plan = |shell: Value| {
        plan_for(
            "arch",
            &json!({
                "shell": shell,
                "dotfiles": { "repo": "https://example.com/d", "user": "me", "replace_builtin": true },
            }),
        )
    };
    let only_profile = plan(json!({ "profile": "modern-zsh" }));
    assert!(!ids(&only_profile).contains(&"configure.shell"));

    let both = plan(json!({ "profile": "modern-zsh", "desktop_shell": "waybar" }));
    let settings = action(&both, "configure.shell")["settings"].clone();
    assert_eq!(settings, json!({ "desktop_shell": "waybar" }));
}

#[test]
fn the_surface_kernel_is_installed_before_the_bootloader() {
    for distro in ["arch", "debian", "ubuntu", "fedora"] {
        let plan = plan_for(
            distro,
            &json!({
                "hardware": { "surface": true },
                "package_management": { "third_party_repos": ["linux-surface"] },
            }),
        );
        let kernel = plan.steps.iter().position(|step| {
            let action = serde_json::to_value(&step.action).unwrap();
            let packages = action["packages"].as_array();
            packages.is_some_and(|packages| {
                packages
                    .iter()
                    .any(|name| name.as_str().unwrap().contains("surface"))
            })
        });
        let bootloader = ids(&plan).iter().position(|id| *id == "boot.install");
        assert!(kernel.is_some() && kernel < bootloader, "{distro}");
    }
}

#[test]
fn only_gpt_disks_get_a_bios_partition() {
    let names = |changes: Value| -> Vec<String> {
        let plan = plan_on(&config("arch", &changes), None);
        layout(&plan).into_iter().map(|(name, ..)| name).collect()
    };
    let bios = |table: &str| json!({ "boot": { "firmware": "bios" }, "disk": { "table": table } });
    assert_eq!(names(bios("gpt")), ["bios", "root"]);
    assert_eq!(names(bios("mbr")), ["root"]);

    // Windows only starts from MBR disks on BIOS computers.
    let windows = json!({ "boot": { "firmware": "bios" }, "dual_boot": { "system": "windows" } });
    assert_eq!(names(windows.clone()), ["root"]);
    let plan = plan_on(&config("arch", &windows), None);
    assert_eq!(action(&plan, "disk.partition")["table"], "mbr");
}

#[test]
fn kernels_next_to_windows_get_their_own_partition() {
    let boot = |distro: &str, loader: &str| {
        let changes = json!({ "dual_boot": { "system": "windows" }, "boot": { "loader": loader } });
        let plan = plan_on(&config(distro, &changes), Some(&windows_computer("ntfs")));
        let partitions = action(&plan, "disk.partition")["partitions"].clone();
        let partitions = partitions.as_array().unwrap().clone();
        let boot = partitions
            .into_iter()
            .find(|partition| partition["name"] == "boot");
        boot.map(|boot| (boot["mount"].clone(), boot["filesystem"].clone()))
    };
    for loader in ["systemd-boot", "limine"] {
        assert_eq!(
            boot("arch", loader),
            Some((json!("/boot"), json!("vfat"))),
            "{loader}"
        );
        // dpkg can't update files on FAT, so /boot stays on the root filesystem.
        for distro in ["debian", "ubuntu", "fedora"] {
            let own = Some((json!("/boot/kernels"), json!("vfat")));
            assert_eq!(boot(distro, loader), own, "{distro} {loader}");
        }
    }
    assert_eq!(
        boot("alpine", "limine"),
        Some((json!("/boot"), json!("vfat")))
    );
    // GRUB reads them from the root filesystem.
    assert_eq!(boot("debian", "grub"), None);
}

#[test]
fn a_downloaded_bootloader_has_a_known_version() {
    let plan = plan_on(
        &config("debian", &json!({ "boot": { "loader": "limine" } })),
        None,
    );
    let release = action(&plan, "boot.release.1");
    assert_eq!(
        release["url"],
        "https://github.com/limine-bootloader/limine"
    );
    assert!(release["version"].is_string(), "{release}");
    let code = plan
        .runs_code
        .iter()
        .find(|code| code.source == "https://github.com/limine-bootloader/limine");
    assert_eq!(code.unwrap().path, "boot.loader");
}

/// Returns every package in a plan, with the manager that installs it.
#[test]
fn encrypted_partitions_are_unlocked_at_the_start_on_debian_and_ubuntu() {
    let has_unlocker = |distro: Value, changes: Value| {
        let mut config = json!({ "distro": distro });
        json_patch::merge(&mut config, &changes);
        let name = config["distro"]["name"].as_str().unwrap().to_owned();
        let packages = packages(&plan_for(&name, &config));
        packages
            .iter()
            .any(|(_, name)| name == "systemd-cryptsetup")
    };
    let luks = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
    assert!(has_unlocker(json!({ "name": "debian" }), luks.clone()));
    assert!(has_unlocker(json!({ "name": "ubuntu" }), luks.clone()));
    assert!(!has_unlocker(json!({ "name": "debian" }), json!({})));
    // systemd has it built in there.
    let old = json!({ "name": "debian", "release": "12" });
    assert!(!has_unlocker(old, luks.clone()));
    // It would bring systemd.
    let mut openrc = luks;
    openrc["init"] = json!("openrc");
    assert!(!has_unlocker(json!({ "name": "debian" }), openrc));
}

fn packages(plan: &Plan) -> Vec<(String, String)> {
    plan.steps
        .iter()
        .map(|step| serde_json::to_value(&step.action).unwrap())
        .flat_map(|action| {
            let manager = action["manager"].as_str().unwrap_or_default().to_owned();
            let names = action["packages"].as_array().cloned().unwrap_or_default();
            names
                .into_iter()
                .filter_map(move |name| Some((manager.clone(), name.as_str()?.to_owned())))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn graphics_options_add_packages_that_match_the_driver() {
    let options =
        json!({ "graphics": { "video_acceleration": true, "lib32": true, "hybrid": "offload" } });
    for (card, expected, unexpected) in [
        (
            "1002:744c",
            ["intel-media-driver", "lib32-mesa"].as_slice(),
            ["nvidia-prime", "libva-nvidia-driver"].as_slice(),
        ),
        (
            RTX_4090,
            &["libva-nvidia-driver", "lib32-nvidia-utils", "nvidia-prime"],
            &["lib32-mesa", "lib32-nvidia-580xx-utils"],
        ),
        (
            "10de:1b80",
            &["libva-nvidia-driver", "lib32-nvidia-580xx-utils"],
            &["lib32-nvidia-utils", "nvidia-open"],
        ),
    ] {
        let plan = plan_on(&config("arch", &options), Some(&computer(&[card])));
        let names: Vec<_> = packages(&plan).into_iter().map(|(_, name)| name).collect();
        for name in expected {
            assert!(
                names.iter().any(|found| found == name),
                "{card}: {name} in {names:?}"
            );
        }
        for name in unexpected {
            assert!(
                !names.iter().any(|found| found == name),
                "{card}: {name} in {names:?}"
            );
        }
    }
}

#[test]
fn nvidia_is_only_compiled_for_kernels_without_a_ready_made_module() {
    let names = |changes: &Value, card: &str| -> Vec<String> {
        let mut config = config("arch", changes);
        config.graphics = serde_json::from_value(json!({ "policy": "auto" })).unwrap();
        let plan = plan_on(&config, Some(&computer(&[card])));
        packages(&plan).into_iter().map(|(_, name)| name).collect()
    };
    let has = |names: &[String], name: &str| names.iter().any(|found| found == name);
    for (kernel, module) in [
        (json!({}), "nvidia-open"),
        (json!({ "variant": "lts" }), "nvidia-open-lts"),
    ] {
        let names = names(&json!({ "kernel": kernel }), RTX_4090);
        assert!(
            has(&names, module) && has(&names, "nvidia-utils"),
            "{names:?}"
        );
        for compiled in ["nvidia-open-dkms", "linux-headers", "linux-lts-headers"] {
            assert!(!has(&names, compiled), "{kernel}: {names:?}");
        }
    }
    for kernel in [
        json!({ "variant": "zen" }),
        json!({ "build": "source", "version": "6.12.8" }),
    ] {
        let names = names(&json!({ "kernel": kernel }), RTX_4090);
        assert!(has(&names, "nvidia-open-dkms"), "{kernel}: {names:?}");
        assert!(
            !has(&names, "nvidia-open") && !has(&names, "nvidia-open-lts"),
            "{names:?}"
        );
    }
    // Driver 580 always has to be compiled, and ZFS too.
    let old = names(&json!({}), "10de:1b80");
    assert!(
        has(&old, "nvidia-580xx-dkms") && has(&old, "linux-headers"),
        "{old:?}"
    );
    let zfs = names(&json!({ "disk": { "filesystem": "zfs" } }), RTX_4090);
    assert!(
        has(&zfs, "nvidia-open") && has(&zfs, "linux-headers"),
        "{zfs:?}"
    );
}

#[test]
fn graphics_extras_are_only_added_when_asked_for() {
    let config = config("arch", &json!({ "graphics": { "policy": "auto" } }));
    let plan = plan_on(&config, Some(&computer(&[RTX_4090])));
    for (_, name) in packages(&plan) {
        assert!(
            !name.starts_with("lib32-") && !name.starts_with("libva"),
            "{name}"
        );
    }
    assert!(!ids(&plan).contains(&"repo.multilib"));
}

#[test]
fn multilib_is_added_before_32_bit_libraries() {
    let config = config("arch", &json!({ "graphics": { "lib32": true } }));
    // The last card's 32-bit libraries come from the AUR, and need the repo too.
    for card in ["1002:744c", RTX_4090, "10de:1b80"] {
        let plan = plan_on(&config, Some(&computer(&[card])));
        assert_order(
            &plan,
            &[
                "repo.multilib",
                "packages.repo.multilib",
                "configure.graphics",
            ],
        );
    }
}

#[test]
fn manjaro_kde_like_preset() {
    let plan = plan_on(
        &preset_config("manjaro-kde-like"),
        Some(&computer(&["1002:744c"])),
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn omarchy_like_preset() {
    let plan = plan_on(
        &preset_config("omarchy-like"),
        Some(&computer(&["8086:a780"])),
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn the_kernel_build_follows_the_processor() {
    let xanmod = config(
        "debian",
        &json!({
            "kernel": { "source": "xanmod" },
            "package_management": { "third_party_repos": ["xanmod"] },
        }),
    );
    let installs = |hardware: Option<&Hardware>| {
        packages(&plan_on(&xanmod, hardware))
            .into_iter()
            .map(|(_, name)| name)
            .filter(|name| name.starts_with("linux-xanmod"))
            .collect::<BTreeSet<_>>()
    };
    let mut older = computer(&[]);
    older.cpu.x86_level = Some(2);
    assert_eq!(
        installs(Some(&computer(&[]))),
        ["linux-xanmod-x64v3".to_owned()].into()
    );
    assert_eq!(
        installs(Some(&older)),
        ["linux-xanmod-x64v2".to_owned()].into()
    );
    // Without the computer, the build that runs on more processors.
    assert_eq!(installs(None), ["linux-xanmod-x64v2".to_owned()].into());
    assert_ne!(
        plan_on(&xanmod, Some(&computer(&[]))).plan_id,
        plan_on(&xanmod, Some(&older)).plan_id
    );
}

#[test]
fn nix_is_there_before_its_service_and_home_manager() {
    let tools =
        json!({ "config_management": { "nix": { "install": true, "home_manager": true } } });
    let plan = plan_for("fedora", &tools);
    assert_order(
        &plan,
        &[
            "packages.native",
            "services.enable",
            "configure.config_management",
        ],
    );
    let code = plan
        .runs_code
        .iter()
        .find(|code| code.source == "https://github.com/nix-community/home-manager");
    assert_eq!(code.unwrap().path, "config_management.nix.home_manager");
}

#[test]
fn every_preset_can_connect() {
    for name in preset_names() {
        let config = preset_config(name);
        let distro = config.distro.as_ref().and_then(|distro| distro.name);
        // Alpine and Gentoo connect by themselves, and one without a distro goes on top of another.
        let connects = [DistroName::Alpine, DistroName::Gentoo];
        if distro.is_some_and(|distro| !connects.contains(&distro)) {
            let network = config.network.as_ref();
            assert!(
                network.and_then(|network| network.manager).is_some(),
                "{name}"
            );
        }
    }
}

#[test]
fn every_preset_that_names_a_distro_makes_a_plan() {
    for name in preset_names() {
        let mut config = preset_config(name);
        if let Some(gentoo) = &mut config.gentoo {
            // Only the user can accept them.
            let licenses = serde_json::from_value(json!(["@BINARY-REDISTRIBUTABLE"]));
            gentoo.accept_licenses = licenses.unwrap();
        }
        if config.distro.is_some() {
            plan_on(&config, Some(&computer(&["1002:744c"])));
        }
    }
}

#[test]
fn apple_silicon_only_adds_to_what_asahi_installed() {
    let hardware = common::apple_silicon("Apple MacBook Air (13-inch, M2, 2022)");
    let changes = json!({
        "locale": { "language": "en_US", "timezone": "Europe/Lisbon" },
        "desktop": { "environments": ["kde"] },
        "audio": { "server": "pipewire" },
        "apps": { "catalog": ["firefox"] },
        "apple": { "fn_keys": "function" },
    });
    let plan = plan_on(&config("fedora", &changes), Some(&hardware));
    assert!(!plan.erases_data && plan.disks.is_empty());
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn a_slash_at_the_end_of_a_kept_folder_changes_nothing() {
    let hardware = computer_with_home(&json!({}));
    let mut config = json!({ "disk": { "keep": ["/home/"] } });
    let plan = |config: &Value| plan_on(&self::config("arch", config), Some(&hardware));
    let with_slash = changes_of(&plan(&config));
    assert!(with_slash.contains(&("keep".to_owned(), "home".to_owned())));
    config["disk"]["keep"] = json!(["/home"]);
    assert_eq!(with_slash, changes_of(&plan(&config)));
}

#[test]
fn a_mounted_partition_is_never_named_like_one_with_a_purpose() {
    for (mount, name) in [
        ("/home", "home"),
        ("/var/log", "var-log"),
        ("/root", "partition-1"),
        ("/swap", "partition-1"),
        ("/var-log", "partition-1"),
        ("/my \"files\"", "partition-1"),
        ("/partition/3", "partition-1"),
        // The name on the disk would be cut off.
        ("/home/someone/documents/photos", "partition-1"),
    ] {
        let layout = json!({ "disk": { "scheme": "manual", "partitions": [
            { "action": "create", "mount": mount, "filesystem": "ext4", "size": "5G" },
            { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ] } });
        let plan = plan_on(&config("arch", &layout), None);
        let names: Vec<_> = changes_of(&plan)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, [name, "esp", "root"], "{mount}");
    }
}

#[test]
fn a_theme_on_gentoo_leaves_out_what_plasma_refuses() {
    for (environment, is_there) in [("sway", true), ("kde", false)] {
        let changes = json!({
            "gentoo": { "accept_licenses": ["linux-fw-redistributable"] },
            "themes": { "theme": "nord" },
            "desktop": { "environments": [environment] },
        });
        let text = steps(&plan_for("gentoo", &changes));
        assert_eq!(text.contains("qt6ct"), is_there, "{text}");
        assert!(text.contains("gnome-base/librsvg"), "{text}");
    }
}

/// Debian and Ubuntu have an older Neovim than these setups need.
#[test]
fn neovim_setups_get_a_newer_neovim_and_a_font() {
    let releases = |distro: &str, app: &str| -> Vec<String> {
        let changes = json!({ "apps": { "catalog": [app] } });
        let plan = plan_for(distro, &changes);
        let releases = plan.steps.iter().filter_map(|step| match &step.action {
            tuxsculpt::plan::Action::InstallRelease { url, version } => {
                let name = url.rsplit('/').next().unwrap();
                Some(format!("{name} {}", version.as_deref().unwrap()))
            }
            _ => None,
        });
        releases.collect()
    };
    for app in ["lazyvim", "nvchad", "astronvim"] {
        for distro in ["debian", "ubuntu"] {
            let found = releases(distro, app);
            assert!(
                found.iter().any(|name| name.starts_with("neovim ")),
                "{found:?}"
            );
            assert!(
                found.iter().any(|name| name.starts_with("JetBrainsMono ")),
                "{found:?}"
            );
            assert_eq!(found.len(), 2, "{found:?}");
        }
        assert_eq!(releases("fedora", app).len(), 1);
    }
    assert_eq!(releases("debian", "neovim"), [""; 0]);
}

/// `dconf update` fails without it, and Debian's Cinnamon doesn't need it by itself.
#[test]
fn a_font_for_a_desktop_with_dconf_brings_its_program() {
    let has_dconf = |distro: &str, environment: &str, name: &str| {
        let changes = json!({
            "desktop": { "environments": [environment] },
            "fonts": { "monospace": "jetbrains-mono" },
        });
        let plan = plan_for(distro, &changes);
        packages(&plan).iter().any(|(_, package)| package == name)
    };
    for distro in ["debian", "ubuntu"] {
        assert!(has_dconf(distro, "cinnamon", "dconf-cli"), "{distro}");
        assert!(!has_dconf(distro, "xfce", "dconf-cli"), "{distro}");
    }
    assert!(has_dconf("fedora", "budgie", "dconf"));
    assert!(has_dconf("arch", "gnome", "dconf"));
}
