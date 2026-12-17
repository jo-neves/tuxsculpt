//! Plans: the ordered steps, what they erase, what code they run, and what they still need.

mod common;

use std::fmt::Write as _;

use common::{DISK, computer, config, windows_computer};
use jiff::civil::{Date, date};
use serde_json::{Value, json};
use tuxsculpt::{
    config::{Config, layers::preset},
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
fn small_server_on_each_distro() {
    for distro in ["arch", "debian", "ubuntu", "fedora", "alpine"] {
        let changes = json!({ "security": { "ssh": { "enable": true }, "firewall": "nftables" } });
        insta::assert_snapshot!(distro, steps(&plan_for(distro, &changes)));
    }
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
            "install-script https://claude.ai/install.sh as root",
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
    let manual = |action: &str| {
        json!({ "disk": { "scheme": "manual", "partitions": [
            { "action": action, "device": "/dev/nvme0n1p2" },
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
        (manual("keep"), false),
        (manual("delete"), true),
        (manual("format"), true),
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
