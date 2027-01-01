//! Changing an installed system: only the difference to what was applied last is planned.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use common::{computer, config};
use jiff::civil::{Date, date};
use serde_json::{Value, json};
use tuxsculpt::{
    config::Config,
    detect::Hardware,
    diagnostic::Diagnostic,
    plan::{Applied, Change, Mode, Plan, Recorded, change, plan, restore, undo, upgrade},
    resolve::resolve,
};

const TODAY: Date = date(2026, 12, 27);

/// The computer while it runs the installed system, so its disk is in use.
fn running() -> Hardware {
    let mut hardware = computer(&[]);
    hardware.disks[0].partitions = serde_json::from_value(json!([
        { "path": "/dev/nvme0n1p1", "ids": [], "size_bytes": 1 << 30, "mounted": true },
    ]))
    .unwrap();
    hardware
}

fn installed_with(config: &Config) -> Applied {
    let hardware = computer(&[]);
    let plan = plan(config, Some(&hardware), TODAY).unwrap_or_else(|found| panic!("{found:#?}"));
    let resolved = resolve(config, Some(&hardware)).unwrap();
    Applied::new(&plan, &resolved.config)
}

fn installed(distro: &str, changes: &Value) -> Applied {
    installed_with(&config(distro, changes))
}

fn change_to(from: &Applied, to: &Config) -> Result<Change, Vec<Diagnostic>> {
    change(from, to, Some(&running()), &BTreeMap::new(), TODAY)
}

#[track_caller]
fn changed(distro: &str, before: &Value, after: &Value) -> Plan {
    let to = config(distro, after);
    let change = change_to(&installed(distro, before), &to);
    change.unwrap_or_else(|found| panic!("{found:#?}")).plan
}

fn ids(plan: &Plan) -> Vec<&str> {
    plan.steps.iter().map(|step| step.id.as_str()).collect()
}

/// Writes a plan as 1 line per step, with the names each step is about.
fn steps(plan: &Plan) -> String {
    plan.steps.iter().fold(String::new(), |mut text, step| {
        let action = serde_json::to_value(&step.action).unwrap();
        let names = action.get("packages").or_else(|| action.get("services"));
        let names = names.and_then(Value::as_array).map_or_default(|names| {
            let names: Vec<_> = names.iter().filter_map(Value::as_str).collect();
            format!(" [{}]", names.join(" "))
        });
        writeln!(text, "{}: {}{names}", step.id, step.description).unwrap();
        text
    })
}

#[track_caller]
fn position(plan: &Plan, id: &str) -> usize {
    let ids = ids(plan);
    let found = ids.iter().position(|step| *step == id);
    found.unwrap_or_else(|| panic!("no step {id} in {ids:#?}"))
}

#[test]
fn the_same_config_changes_nothing() {
    for distro in ["arch", "debian", "ubuntu", "fedora", "alpine", "gentoo"] {
        let gentoo = json!({ "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] });
        let setup = json!({
            "gentoo": (distro == "gentoo").then_some(gentoo),
            "desktop": { "environments": ["kde"] },
            "apps": { "catalog": ["firefox"] },
            "themes": { "theme": "nord" },
        });
        let plan = changed(distro, &setup, &setup);
        assert_eq!(ids(&plan), [""; 0], "{distro}");
        assert_eq!(plan.mode, Mode::Manage);
        assert!(!plan.erases_data && plan.disks.is_empty() && plan.needs.is_empty());
    }
}

/// Returns a config with these apps for Gentoo, whose packages are named after their category.
fn gentoo_with(apps: &[&str]) -> Value {
    json!({
        "apps": { "catalog": apps },
        "themes": { "theme": "nord" },
        "gentoo": { "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] },
    })
}

#[test]
fn an_app_of_gentoo_is_removed_although_another_of_its_category_stays() {
    let plan = changed(
        "gentoo",
        &gentoo_with(&["alacritty", "ghostty"]),
        &gentoo_with(&["ghostty"]),
    );
    let text = steps(&plan);
    assert!(text.contains("[gui-terms/alacritty]"), "{text}");
}

#[test]
fn a_new_bar_on_gentoo_gets_its_flags_before_its_package() {
    let with = |bar: &str| {
        let mut config = gentoo_with(&[]);
        config["desktop"] = json!({ "environments": ["sway"] });
        config["shell"] = json!({ "desktop_shell": bar });
        config
    };
    let plan = changed("gentoo", &with("none"), &with("waybar"));
    let text = steps(&plan);
    let flags = text.find("configure.gentoo:");
    let package = text.find("gui-apps/waybar");
    assert!(flags.is_some() && flags < package, "{text}");
}

#[test]
fn portage_s_settings_follow_the_bootloader_and_the_mirrors() {
    let with = |changes: &Value| {
        let mut config = gentoo_with(&[]);
        config["init"] = json!("systemd");
        json_patch::merge(&mut config, changes);
        config
    };
    for (before, after) in [
        (
            json!({ "boot": { "loader": "grub" } }),
            json!({ "boot": { "loader": "systemd-boot" } }),
        ),
        (
            json!({}),
            json!({ "distro": { "mirrors": ["https://mirror.example/gentoo"] } }),
        ),
    ] {
        let plan = changed("gentoo", &with(&before), &with(&after));
        position(&plan, "configure.gentoo");
    }
}

#[test]
fn a_new_app_of_gentoo_with_colors_gets_them() {
    let plan = changed(
        "gentoo",
        &gentoo_with(&["firefox"]),
        &gentoo_with(&["firefox", "neovim"]),
    );
    position(&plan, "configure.themes");
}

#[test]
fn a_new_app_is_all_that_is_installed() {
    let plan = changed(
        "arch",
        &json!({ "apps": { "catalog": ["firefox"] } }),
        &json!({ "apps": { "catalog": ["firefox", "vlc"] } }),
    );
    insta::assert_snapshot!(steps(&plan));
}

#[test]
fn another_desktop_replaces_the_old_one() {
    let desktop = |name: &str| json!({ "desktop": { "environments": [name] }, "themes": { "theme": "nord" } });
    let plan = changed("arch", &desktop("kde"), &desktop("gnome"));
    insta::assert_snapshot!(steps(&plan));
}

/// Its own package goes too, and nothing else can remove apps from Flathub.
#[test]
fn the_last_flatpak_app_goes_before_flatpak() {
    let setup = |app: &str| json!({ "apps": { "catalog": [app] } });
    let plan = changed("arch", &setup("onlyoffice"), &setup("vlc"));
    assert!(steps(&plan).contains("[flatpak]"), "{}", steps(&plan));
    assert!(position(&plan, "packages.remove.flatpak") < position(&plan, "packages.remove"));
}

#[test]
fn a_new_kernel_can_start_before_the_old_one_is_removed() {
    let kernel = |variant: &str| json!({ "kernel": { "variant": variant } });
    let plan = changed("arch", &kernel("default"), &kernel("lts"));
    let order = [
        "system.packages",
        "boot.install",
        "system.remove",
        "boot.refresh",
    ];
    let positions = order.map(|id| position(&plan, id));
    assert!(positions.is_sorted(), "{:#?}", ids(&plan));
    let text = steps(&plan);
    assert!(
        text.contains("[linux]") && text.contains("linux-lts"),
        "{text}"
    );
}

#[test]
fn a_compiled_kernel_replaces_the_old_one_and_goes_again() {
    let compiled = json!({ "kernel": { "build": "source", "version": "7.3.11" } });
    let plan = changed("arch", &json!({}), &compiled);
    let order = [
        "system.packages",
        "kernel.build",
        "boot.install",
        "system.remove",
        "boot.refresh",
    ];
    assert!(
        order.map(|id| position(&plan, id)).is_sorted(),
        "{:#?}",
        ids(&plan)
    );

    let plan = changed("arch", &compiled, &json!({}));
    assert!(position(&plan, "boot.install") < position(&plan, "system.remove"));
    let text = steps(&plan);
    assert!(text.contains("linux-tuxsculpt"), "{text}");
    assert!(!ids(&plan).contains(&"kernel.build"));

    let newer = json!({ "kernel": { "build": "source", "version": "7.3.12" } });
    let plan = changed("arch", &compiled, &newer);
    assert!(position(&plan, "kernel.build") < position(&plan, "boot.install"));
    assert!(!ids(&plan).contains(&"system.remove"));
}

#[test]
fn a_compiled_kernel_is_only_compiled_again_when_it_changes() {
    let about_compiling = |plan: &Plan| {
        let mut warnings = plan.warnings.iter();
        warnings.any(|warning| warning.code == "compiles_kernel")
    };
    let kernel = json!({ "build": "source", "version": "7.3.11" });
    let compiled = json!({ "kernel": kernel });
    let with_app = json!({ "kernel": kernel, "apps": { "catalog": ["firefox"] } });
    let plan = changed("arch", &compiled, &with_app);
    assert!(!ids(&plan).contains(&"kernel.build") && !about_compiling(&plan));

    let with = |changes: Value| {
        let mut kernel = kernel.clone();
        json_patch::merge(&mut kernel, &changes);
        changed("arch", &compiled, &json!({ "kernel": kernel }))
    };
    assert!(!ids(&with(json!({ "jobs": 2 }))).contains(&"kernel.build"));
    let alone = with(json!({ "fallback_kernel": false }));
    assert!(!ids(&alone).contains(&"kernel.build"));
    assert!(steps(&alone).contains("linux-lts"), "{}", steps(&alone));
    let patched = with(json!({ "patches": ["/fix.patch"] }));
    assert!(ids(&patched).contains(&"kernel.build") && about_compiling(&patched));
}

#[test]
fn what_needs_a_reinstall_is_refused() {
    let from = installed("arch", &json!({}));
    for (changes, path) in [
        (
            json!({ "disk": { "filesystem": "btrfs" } }),
            "disk.filesystem",
        ),
        (
            json!({ "encryption": { "luks": true, "passphrase": { "secret": "x" } } }),
            "encryption.luks",
        ),
        (
            json!({ "disk": { "swap": { "type": "zram" } } }),
            "disk.swap.type",
        ),
        (json!({ "boot": { "firmware": "bios" } }), "boot.firmware"),
    ] {
        let found = change_to(&from, &config("arch", &changes)).unwrap_err();
        let problem = found
            .iter()
            .find(|problem| problem.path.as_deref() == Some(path));
        let problem = problem.unwrap_or_else(|| panic!("no {path} in {found:#?}"));
        assert_eq!(problem.code, "fixed_after_install");
    }
    let found = change_to(&from, &config("debian", &json!({}))).unwrap_err();
    assert_eq!(found[0].path.as_deref(), Some("distro.name"));
}

#[test]
fn a_config_can_leave_out_what_cannot_change() {
    let setup = json!({ "disk": { "filesystem": "btrfs" }, "apps": { "catalog": ["firefox"] } });
    let from = installed("arch", &setup);
    let users = json!([{ "name": "me", "admin": true, "password": { "secret": "me" } }]);
    let network = json!({ "manager": "networkmanager" });
    let to = json!({ "apps": { "catalog": ["firefox"] }, "network": network, "users": { "accounts": users } });
    let to: Config = serde_json::from_value(to).unwrap();
    let plan = change_to(&from, &to).unwrap().plan;
    assert_eq!(ids(&plan), [""; 0]);
}

#[test]
fn turning_secure_boot_on_or_off_in_the_firmware_changes_nothing() {
    let config = config("debian", &json!({}));
    let with = |secure_boot: Option<bool>, hardware: Hardware| Hardware {
        secure_boot,
        ..hardware
    };
    for (before, after) in [(true, false), (false, true)] {
        let hardware = with(Some(before), computer(&[]));
        let first = plan(&config, Some(&hardware), TODAY).unwrap();
        let resolved = resolve(&config, Some(&hardware)).unwrap();
        let from = Applied::new(&first, &resolved.config);
        let now = with(Some(after), running());
        let change = change(&from, &config, Some(&now), &BTreeMap::new(), TODAY);
        let change = change.unwrap_or_else(|found| panic!("{found:#?}"));
        assert!(change.plan.steps.is_empty(), "{:#?}", change.plan.steps);
    }
}

#[test]
fn risky_changes_need_their_own_agreement() {
    let flags = |plan: &Plan| -> Vec<String> {
        plan.needs
            .iter()
            .filter_map(|need| need.provide_with.clone())
            .collect()
    };
    let loader = |name: &str| json!({ "boot": { "loader": name } });
    let risky = changed("arch", &loader("systemd-boot"), &loader("limine"));
    assert_eq!(flags(&risky), ["--allow-risky-changes"]);
    let safe = changed(
        "arch",
        &json!({}),
        &json!({ "apps": { "catalog": ["vlc"] } }),
    );
    assert_eq!(flags(&safe), [""; 0]);
}

#[test]
fn another_bootloader_needs_the_partitions_it_starts_from() {
    let loader = |name: &str| config("arch", &json!({ "boot": { "loader": name } }));
    let found = change_to(&installed_with(&loader("grub")), &loader("systemd-boot")).unwrap_err();
    assert_eq!(found[0].path.as_deref(), Some("boot.loader"));
}

/// Returns the changes for a config with these users.
fn accounts(names: &[&str]) -> Value {
    let accounts: Vec<_> = names
        .iter()
        .map(|name| json!({ "name": name, "admin": true, "password": { "secret": name } }))
        .collect();
    json!({ "users": { "accounts": accounts } })
}

#[test]
fn only_new_users_need_a_password() {
    let added = changed("arch", &accounts(&["me"]), &accounts(&["me", "ana"]));
    let secrets: Vec<_> = added
        .needs
        .iter()
        .filter_map(|need| need.provide_with.as_deref())
        .collect();
    assert_eq!(secrets, ["tuxsculpt_ana"]);
    assert!(!ids(&added).contains(&"users.me"));

    let removed = changed("arch", &accounts(&["me", "ana"]), &accounts(&["me"]));
    assert_eq!(removed.warnings[0].code, "user_kept");
    assert_eq!(ids(&removed), ["state.write"]);
}

#[test]
fn a_new_password_hash_is_noticed_without_saving_the_old_one() {
    let with = |hash: &str| {
        let accounts = json!([{ "name": "me", "password_hash": hash }]);
        config("arch", &json!({ "users": { "accounts": accounts } }))
    };
    let old = "$6$abcdefgh$0123456789012345678901234567890";
    let from = installed_with(&with(old));
    assert!(!serde_json::to_string(&from).unwrap().contains(old));
    assert_eq!(ids(&change_to(&from, &with(old)).unwrap().plan), [""; 0]);
    let new = with("$6$abcdefgh$9999999999012345678901234567890");
    assert!(ids(&change_to(&from, &new).unwrap().plan).contains(&"users.me"));
}

#[test]
fn services_follow_the_config() {
    let plan = changed(
        "arch",
        &json!({ "security": { "ssh": { "enable": true } }, "services": { "enable": ["fstrim.timer"] } }),
        &json!({ "services": { "disable": ["systemd-homed"] } }),
    );
    let text = steps(&plan);
    assert!(
        text.contains("services.stop: Turn off 2 services: sshd, fstrim.timer"),
        "{text}"
    );
    assert!(
        text.contains("services.disable: Turn off 1 service: systemd-homed"),
        "{text}"
    );
    let order = ["services.stop", "packages.remove", "services.disable"];
    assert!(order.map(|id| position(&plan, id)).is_sorted());
}

#[test]
fn scripts_run_only_once() {
    let scripts = |paths: &[&str]| json!({ "post_install": { "scripts": paths } });
    let plan = changed("arch", &scripts(&["/a"]), &scripts(&["/b", "/a"]));
    let run: Vec<_> = plan
        .steps
        .iter()
        .filter(|step| step.description.starts_with("Run "))
        .collect();
    assert_eq!(run.len(), 1);
    assert_eq!(run[0].description, "Run /b as root");
    assert_eq!(
        plan.needs[0].provide_with.as_deref(),
        Some("--allow-scripts")
    );
    let again = changed(
        "arch",
        &scripts(&["/a"]),
        &json!({ "apps": { "catalog": ["vlc"] }, "post_install": { "scripts": ["/a"] } }),
    );
    assert!(again.needs.is_empty() && again.runs_code.is_empty());
}

#[test]
fn settings_that_are_left_out_are_removed() {
    let rendering = json!({ "fonts": { "rendering": { "hinting": "slight" } } });
    let file = json!({ "post_install": { "files": [
        { "source": "/tmp/a", "destination": "/etc/a" },
    ] } });
    for before in [rendering, file] {
        let plan = changed("arch", &before, &json!({}));
        let expected = ["preflight.check", "settings.remove", "state.write"];
        assert_eq!(ids(&plan), expected, "{before}");
    }
}

#[test]
fn edited_files_are_only_replaced_with_agreement() {
    let theme = |name: &str| {
        config(
            "arch",
            &json!({ "desktop": { "environments": ["sway"] }, "themes": { "theme": name } }),
        )
    };
    let from = installed_with(&theme("nord"));
    let edited = BTreeMap::from([
        (
            "/home/me/.config/gtk-4.0/gtk.css".to_owned(),
            vec!["configure.themes".to_owned()],
        ),
        (
            "/etc/locale.gen".to_owned(),
            vec!["configure.locale".to_owned()],
        ),
    ]);
    let plan = change(&from, &theme("dracula"), Some(&running()), &edited, TODAY)
        .unwrap()
        .plan;
    let need = &plan.needs[0];
    assert_eq!(
        need.provide_with.as_deref(),
        Some("--overwrite-edited-files")
    );
    assert!(
        need.reason.contains("gtk.css") && !need.reason.contains("locale.gen"),
        "{}",
        need.reason
    );
}

#[test]
fn a_snapshot_comes_first_where_they_were_set_up() {
    let setup = |app: &str| {
        json!({
            "disk": { "filesystem": "btrfs" }, "snapshots": { "tool": "snapper" }, "apps": { "catalog": [app] },
        })
    };
    let plan = changed("arch", &setup("firefox"), &setup("vlc"));
    assert_eq!(
        ids(&plan)[..3],
        ["preflight.check", "change.snapshot", "change.back_up"]
    );
    let first = changed(
        "arch",
        &json!({ "disk": { "filesystem": "btrfs" } }),
        &setup("vlc"),
    );
    assert!(!ids(&first).contains(&"change.snapshot"));
}

#[test]
fn undoing_goes_back_without_running_anything_again() {
    let before =
        json!({ "apps": { "catalog": ["firefox"] }, "post_install": { "scripts": ["/a"] } });
    let after = json!({ "apps": { "catalog": ["vlc"] }, "users": { "accounts": [{ "name": "me", "password": { "secret": "me" } }] } });
    let (before, after) = (installed("arch", &before), installed("arch", &after));
    let recorded = Recorded {
        files: vec!["/etc/locale.gen".to_owned()],
        services: Vec::new(),
        updated_packages: false,
    };
    let plan = undo(
        &after,
        &before,
        Some(&running()),
        &recorded,
        &BTreeMap::new(),
        TODAY,
    );
    let plan = plan.unwrap_or_else(|found| panic!("{found:#?}")).plan;
    insta::assert_snapshot!(steps(&plan));
    assert!(plan.needs.is_empty(), "{:#?}", plan.needs);
}

#[test]
fn a_snapshot_replaces_every_other_step() {
    let setup = |app: &str| {
        json!({
            "disk": { "filesystem": "btrfs" }, "snapshots": { "tool": "snapper" }, "apps": { "catalog": [app] },
        })
    };
    let (before, after) = (
        installed("arch", &setup("firefox")),
        installed("arch", &setup("vlc")),
    );
    let recorded = Recorded {
        files: vec!["/etc/a".to_owned()],
        services: Vec::new(),
        updated_packages: false,
    };
    let edited = BTreeMap::from([("/etc/a".to_owned(), vec!["configure.locale".to_owned()])]);
    let change = restore(
        &after,
        &before,
        3,
        Some(&running()),
        &recorded,
        &edited,
        TODAY,
    )
    .unwrap();
    let expected = [
        "preflight.check",
        "change.snapshot",
        "change.back_up",
        "snapshot.restore",
        "state.write",
    ];
    assert_eq!(ids(&change.plan), expected);
    assert_eq!(change.applied.steps, before.steps);
    assert_eq!(
        change.plan.needs[0].provide_with.as_deref(),
        Some("--overwrite-edited-files")
    );
}

#[test]
fn going_back_says_what_stays_different() {
    let setup = |app: &str| {
        json!({
            "disk": { "filesystem": "btrfs" }, "snapshots": { "tool": "snapper" }, "apps": { "catalog": [app] },
        })
    };
    let (before, after) = (
        installed("arch", &setup("firefox")),
        installed("arch", &setup("vlc")),
    );
    let (recorded, edited) = (Recorded::default(), BTreeMap::new());
    let codes = |change: Change| -> Vec<_> {
        change
            .plan
            .warnings
            .into_iter()
            .map(|found| found.code)
            .collect()
    };
    let without = undo(&after, &before, Some(&running()), &recorded, &edited, TODAY).unwrap();
    assert!(codes(without).contains(&"undo_without_snapshot"));
    let with = restore(
        &after,
        &before,
        1,
        Some(&running()),
        &recorded,
        &edited,
        TODAY,
    )
    .unwrap();
    let with = codes(with);
    assert!(with.contains(&"undo_from_snapshot") && !with.contains(&"undo_without_snapshot"));

    // Settings come back exactly, so there's nothing to say.
    let hostname = json!({ "network": { "hostname": "new" } });
    let (before, after) = (installed("arch", &json!({})), installed("arch", &hostname));
    let settings = undo(&after, &before, Some(&running()), &recorded, &edited, TODAY).unwrap();
    assert!(!codes(settings).contains(&"undo_without_snapshot"));
}

/// The systems that connect without a network manager in the config: the distro, its init system, and
/// the packages and service that do it.
const CONNECTS_ITSELF: [(&str, &str, &str, &str); 3] = [
    ("alpine", "openrc", "", "networking"),
    ("gentoo", "openrc", "net-misc/dhcpcd", "dhcpcd"),
    ("gentoo", "systemd", "", "systemd-networkd"),
];

/// Returns the same system without a network manager in the config, and with `NetworkManager`.
fn without_and_with_manager(distro: &str, init: &str) -> [Value; 2] {
    let gentoo = json!({ "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] });
    let without = json!({
        "gentoo": (distro == "gentoo").then_some(gentoo),
        "init": init,
        "network": { "hostname": "web-1" },
    });
    let mut with = without.clone();
    with["network"]["manager"] = json!("networkmanager");
    [without, with]
}

fn network_manager(distro: &str) -> (&str, &str) {
    match distro {
        "alpine" => ("networkmanager", "networkmanager"),
        _ => ("net-misc/networkmanager", "NetworkManager"),
    }
}

#[track_caller]
fn assert_connects_itself(plan: &Plan, distro: &str, package: &str, service: &str) {
    let text = steps(plan);
    let (manager_package, manager) = network_manager(distro);
    let on = format!("Turn on 1 service: {service} [{service}]");
    assert!(text.contains(&on), "{distro}: {text}");
    assert!(
        text.contains(&format!("Turn off 1 service: {manager} [{manager}]")),
        "{distro}: {text}"
    );
    assert!(text.contains(package), "{distro}: {text}");
    // The old one goes last, because installing the new one needs a connection.
    let removed = plan
        .steps
        .iter()
        .position(|step| step.id == "system.remove");
    assert!(removed > Some(position(plan, "services.enable")), "{text}");
    assert!(text.contains(manager_package), "{distro}: {text}");
}

#[test]
fn a_system_without_its_network_manager_still_connects() {
    for (distro, init, package, service) in CONNECTS_ITSELF {
        let [without, with] = without_and_with_manager(distro, init);
        let plan = changed(distro, &with, &without);
        assert_connects_itself(&plan, distro, package, service);
    }
}

#[test]
fn a_new_network_manager_is_the_only_one() {
    for (distro, init, package, service) in CONNECTS_ITSELF {
        let [without, with] = without_and_with_manager(distro, init);
        let plan = changed(distro, &without, &with);
        let text = steps(&plan);
        let (_, manager) = network_manager(distro);
        for part in [
            format!("Turn off 1 service: {service} [{service}]"),
            format!("Turn on 1 service: {manager} [{manager}]"),
            package.to_owned(),
        ] {
            assert!(text.contains(&part), "{distro} {init}: {text}");
        }
    }
}

#[test]
fn undoing_a_new_network_manager_connects_as_before() {
    for (distro, init, package, service) in CONNECTS_ITSELF {
        let [before, after] =
            without_and_with_manager(distro, init).map(|config| installed(distro, &config));
        let recorded = Recorded {
            files: Vec::new(),
            services: vec![service.to_owned()],
            updated_packages: false,
        };
        let undone = undo(
            &after,
            &before,
            Some(&running()),
            &recorded,
            &BTreeMap::new(),
            TODAY,
        );
        let plan = undone.unwrap_or_else(|found| panic!("{found:#?}")).plan;
        assert_connects_itself(&plan, distro, package, service);
    }
}

#[test]
fn a_new_name_leaves_the_wired_connection_alone() {
    let name = |name: &str| json!({ "network": { "hostname": name } });
    let plan = changed("alpine", &name("web-1"), &name("web-2"));
    position(&plan, "configure.network");
    // Someone may have set a fixed address in its file.
    assert!(!ids(&plan).contains(&"configure.network.default"));
    let [without, with] = without_and_with_manager("alpine", "openrc");
    let plan = changed("alpine", &with, &without);
    position(&plan, "configure.network.default");
}

#[test]
fn another_sound_server_on_gentoo_changes_the_flags_before_the_packages() {
    let setup = |server: &str| {
        json!({
            "gentoo": { "accept_licenses": ["linux-fw-redistributable"] },
            "audio": { "server": server },
        })
    };
    let plan = changed("gentoo", &setup("pipewire"), &setup("pulseaudio"));
    assert!(position(&plan, "configure.gentoo") < position(&plan, "packages.native"));
}

#[test]
fn undoing_turns_on_what_was_turned_off() {
    let before = installed("arch", &json!({}));
    let after = installed(
        "arch",
        &json!({ "services": { "disable": ["systemd-homed", "cups"] } }),
    );
    let recorded = Recorded {
        files: Vec::new(),
        services: vec!["systemd-homed".to_owned()],
        updated_packages: false,
    };
    let plan = undo(
        &after,
        &before,
        Some(&running()),
        &recorded,
        &BTreeMap::new(),
        TODAY,
    )
    .unwrap()
    .plan;
    assert!(
        steps(&plan).contains("Turn on 1 service: systemd-homed"),
        "{}",
        steps(&plan)
    );
}

#[test]
fn a_disk_with_another_name_is_not_guessed() {
    let from = installed("arch", &json!({}));
    let mut hardware = running();
    hardware.disks[0].ids.clear();
    let to = config("arch", &json!({ "apps": { "catalog": ["vlc"] } }));
    let found = change(&from, &to, Some(&hardware), &BTreeMap::new(), TODAY).unwrap_err();
    assert_eq!(
        (found[0].code, found[0].path.as_deref()),
        ("disk_not_found", Some("disk.target"))
    );
}

#[test]
fn a_changed_plan_gets_another_id() {
    let app = |name: &str| json!({ "apps": { "catalog": [name] } });
    let one = changed("arch", &json!({}), &app("vlc"));
    assert_eq!(
        one.plan_id,
        changed("arch", &json!({}), &app("vlc")).plan_id
    );
    assert_ne!(
        one.plan_id,
        changed("arch", &app("firefox"), &app("vlc")).plan_id
    );
}

#[test]
fn what_ansible_and_nix_also_manage_is_said() {
    let setup = |app: &str, theme: &str| {
        json!({
            "desktop": { "environments": ["gnome"] },
            "themes": { "theme": theme },
            "apps": { "catalog": [app] },
            "config_management": {
                "ansible": { "install": true, "scaffold": true },
                "nix": { "install": true, "home_manager": true },
            },
        })
    };
    let codes = |to: &Value| -> Vec<_> {
        let warnings = changed("arch", &setup("firefox", "nord"), to).warnings;
        warnings.into_iter().map(|found| found.code).collect()
    };
    let removes = codes(&setup("vlc", "nord"));
    assert!(removes.contains(&"managed_by_ansible"), "{removes:?}");
    assert!(!removes.contains(&"managed_by_nix"), "{removes:?}");
    let themes = codes(&setup("firefox", "dracula"));
    assert!(themes.contains(&"managed_by_nix"), "{themes:?}");
    assert!(!themes.contains(&"managed_by_ansible"), "{themes:?}");
    // Without them, there's nothing that undoes the change, but Nix leaves its folder.
    let mut without = setup("vlc", "dracula");
    without["config_management"] = json!({});
    let without = codes(&without);
    assert!(without.contains(&"nix_kept"), "{without:?}");
    assert!(!without.iter().any(|code| code.starts_with("managed_by")));
}

#[test]
fn a_release_that_is_left_out_is_cleaned_up() {
    let plan = changed(
        "arch",
        &json!({ "gaming": { "proton_ge": true } }),
        &json!({}),
    );
    assert_eq!(
        ids(&plan),
        ["preflight.check", "settings.remove", "state.write"]
    );
}

#[test]
fn an_image_can_not_change_to_timeshift() {
    let image =
        json!({ "disk": { "target": "image", "image": { "path": "a.qcow2", "size": "20G" } } });
    let from = config("arch", &image);
    let resolved = resolve(&from, None).unwrap();
    let from = Applied::new(&plan(&from, None, TODAY).unwrap(), &resolved.config);
    let change_tool = |tool: &str| {
        let mut to = image.clone();
        to["snapshots"] = json!({ "tool": tool });
        change(&from, &config("arch", &to), None, &BTreeMap::new(), TODAY)
    };
    assert!(change_tool("none").is_ok());
    let found = change_tool("timeshift").unwrap_err();
    let problem = found.iter().find(|problem| problem.is_error()).unwrap();
    assert_eq!(problem.code, "not_supported_yet");
    assert_eq!(problem.path.as_deref(), Some("snapshots.tool"));
}

/// Copying it again would set aside the one that the others may have changed.
#[test]
fn only_new_users_get_the_neovim_setup_that_is_there() {
    let setup = |names: &[&str], app: &str| {
        let mut setup = accounts(names);
        setup["apps"] = json!({ "catalog": [app] });
        setup
    };
    let copies = |plan: &Plan| -> Vec<Value> {
        let steps = plan.steps.iter();
        let actions = steps.map(|step| serde_json::to_value(&step.action).unwrap());
        let copies = actions.filter(|action| action["type"] == "clone-repository");
        copies.map(|action| action["users"].clone()).collect()
    };
    let old = setup(&["me"], "lazyvim");
    let added = changed("arch", &old, &setup(&["me", "ana"], "lazyvim"));
    assert_eq!(copies(&added), [json!(["ana"])]);
    assert!(steps(&added).contains("/LazyVim/starter for ana"));
    assert!(position(&added, "users.ana") < position(&added, "packages.repository.1"));

    let removed = changed("arch", &setup(&["me", "ana"], "lazyvim"), &old);
    assert_eq!(copies(&removed), [Value::Null; 0]);
    let another = changed("arch", &old, &setup(&["me", "ana"], "nvchad"));
    assert_eq!(copies(&another), [json!(["me", "ana"])]);
}

fn actions(plan: &Plan, kind: &str) -> Vec<Value> {
    let steps = plan.steps.iter();
    let actions = steps.map(|step| serde_json::to_value(&step.action).unwrap());
    actions.filter(|action| action["type"] == kind).collect()
}

#[track_caller]
fn warning<'a>(plan: &'a Plan, code: &str) -> &'a Diagnostic {
    let found = plan.warnings.iter().find(|problem| problem.code == code);
    found.unwrap_or_else(|| panic!("no {code} in {:#?}", plan.warnings))
}

#[test]
fn new_users_get_the_programming_tools_that_are_there() {
    let setup = |names: &[&str], envs: Value| {
        let mut setup = accounts(names);
        setup["dev_envs"] = json!({ "version_manager": "mise", "envs": envs });
        setup
    };
    let old = setup(&["me"], json!({ "go": {}, "rust": {} }));
    let added = changed(
        "arch",
        &old,
        &setup(&["me", "ana"], json!({ "go": {}, "rust": {} })),
    );
    let mise = actions(&added, "install-with-mise");
    assert_eq!(mise[0]["users"], json!(["ana"]));
    let rust = actions(&added, "install-tool");
    assert_eq!(rust[0]["users"], json!(["ana"]), "{rust:#?}");
    assert!(position(&added, "users.ana") < position(&added, "packages.mise"));

    // mise gets the whole list, because it removes what isn't in it.
    let version = json!({ "go": { "version": "1.26" }, "rust": {}, "zig": {} });
    let other = changed("arch", &old, &setup(&["me"], version));
    let mise = actions(&other, "install-with-mise");
    assert_eq!(mise[0]["tools"], json!(["go@1.26", "zig@latest"]));
    assert_eq!(mise[0]["users"], json!(["me"]));
    assert_eq!(actions(&other, "install-tool"), [Value::Null; 0]);
}

#[test]
fn what_stays_in_home_folders_is_said() {
    let before = json!({
        "dev_envs": { "version_manager": "mise", "envs": { "go": {}, "rust": {} } },
        "apps": { "git": { "user": "me", "ssh_key": "generate", "ssh_key_passphrase": "none" } },
    });
    let plan = changed("arch", &before, &json!({}));
    let tools = &warning(&plan, "tools_kept").message;
    assert!(
        tools.contains("rust") && tools.contains("~/.local/share/mise"),
        "{tools}"
    );
    let go = |version: &str| json!({ "dev_envs": { "version_manager": "native", "envs": { "go": { "version": version } } } });
    let newer = changed("arch", &go("1.25"), &go("1.26"));
    let codes: Vec<_> = newer.warnings.iter().map(|found| found.code).collect();
    assert!(!codes.contains(&"tools_kept"), "{codes:?}");
    assert_eq!(
        warning(&plan, "ssh_key_kept").message,
        "The SSH key of me stays."
    );
}

#[test]
fn an_app_with_colors_applies_the_theme_again() {
    let setup = |apps: &[&str]| {
        json!({
            "desktop": { "environments": ["xfce"] },
            "themes": { "theme": "mint-y" },
            "apps": { "custom": { "apt": apps } },
        })
    };
    let has_theme = |app: &str| {
        let plan = changed("debian", &setup(&["cowsay"]), &setup(&["cowsay", app]));
        ids(&plan).contains(&"configure.themes")
    };
    assert!(has_theme("slick-greeter"));
    assert!(!has_theme("sl"));
}

#[test]
fn printer_discovery_also_changes_the_firewall() {
    let setup = |discovery: bool| {
        json!({
            "printing": { "cups": true, "discovery": discovery },
            "security": { "firewall": "firewalld" },
        })
    };
    let plan = changed("fedora", &setup(true), &setup(false));
    position(&plan, "configure.security");
}

#[test]
fn tor_also_changes_the_firewall() {
    let before = json!({ "privacy": { "tor": "tor-available" } });
    let after = json!({ "privacy": { "tor": "tor-system" } });
    let plan = changed("debian", &before, &after);
    assert!(ids(&plan).contains(&"configure.security"));
    let bridges = json!({ "transport": "snowflake" });
    let network = json!({ "manager": "networkmanager" });
    let before = json!({ "network": network, "privacy": { "tor": "tor-system" } });
    let privacy = json!({ "tor": "tor-system", "tor_bridges": bridges });
    let after = json!({ "network": network, "privacy": privacy });
    let plan = changed("debian", &before, &after);
    assert!(ids(&plan).contains(&"configure.security"));
}

#[test]
fn new_users_and_a_new_firefox_get_the_privacy_settings() {
    let tor = json!({ "tor": "tor-available" });
    let before = json!({ "privacy": tor });
    let after = json!({ "privacy": tor, "apps": { "catalog": ["firefox"] } });
    let plan = changed("debian", &before, &after);
    assert!(ids(&plan).contains(&"configure.privacy"));
    let mut after = json!({ "privacy": tor });
    json_patch::merge(&mut after, &accounts(&["me", "ana"]));
    let plan = changed("debian", &before, &after);
    assert!(ids(&plan).contains(&"configure.privacy"));
}

#[test]
fn a_change_says_when_home_folders_forget_it() {
    let amnesic = json!({ "amnesic": { "home": "tmpfs" } });
    let before = json!({ "privacy": amnesic });
    let after = json!({ "privacy": amnesic, "apps": { "catalog": ["mpv"] } });
    let has_warning = |plan: &Plan| {
        let mut codes = plan.warnings.iter().map(|warning| warning.code);
        codes.any(|code| code == "home_forgets")
    };
    assert!(!has_warning(&changed("debian", &before, &after)));
    let mut after = before.clone();
    json_patch::merge(&mut after, &accounts(&["me", "ana"]));
    assert!(has_warning(&changed("debian", &before, &after)));

    // The menu entries that start an app through Tor come back, and what they start doesn't.
    let apps = json!({ "catalog": ["mpv"] });
    let tor = json!({ "tor": "tor-apps", "tor_apps": ["mpv"], "amnesic": { "home": "tmpfs" } });
    let with_tor = json!({ "privacy": tor, "apps": apps });
    let without_tor = json!({ "privacy": amnesic, "apps": apps });
    assert!(has_warning(&changed("debian", &with_tor, &without_tor)));

    let copies = |destination: &str| {
        let files = json!([{ "source": "/tmp/x", "destination": destination }]);
        json!({ "privacy": amnesic, "post_install": { "files": files } })
    };
    assert!(has_warning(&changed(
        "debian",
        &before,
        &copies("/home/me/x")
    )));
    assert!(!has_warning(&changed("debian", &before, &copies("/etc/x"))));
}

/// Without the rest, it would be an ordinary user that anyone can sign in as.
#[test]
fn the_session_user_stays_and_this_is_said() {
    let before = json!({ "privacy": { "amnesic": { "home": "session-user" } } });
    let plan = changed("debian", &before, &json!({}));
    let warning = plan
        .warnings
        .iter()
        .find(|warning| warning.code == "user_kept");
    let fix = warning.and_then(|warning| warning.fix.as_deref()).unwrap();
    assert!(fix.contains("userdel --remove amnesic"), "{fix}");

    // An account of their own with a password replaces them.
    let account = json!({ "name": "amnesic", "password": { "secret": "amnesic_password" } });
    let after = json!({ "users": { "accounts": [account] } });
    let plan = changed("debian", &before, &after);
    let is_about_them =
        |warning: &Diagnostic| warning.path.as_deref() == Some("privacy.amnesic.home");
    assert!(
        !plan.warnings.iter().any(is_about_them),
        "{:#?}",
        plan.warnings
    );
}

#[test]
fn other_function_keys_are_also_set_before_the_disk_is_unlocked() {
    let keys = |keys: &str| json!({ "apple": { "fn_keys": keys } });
    let plan = changed("arch", &keys("media"), &keys("function"));
    assert!(position(&plan, "configure.apple") < position(&plan, "boot.install"));
}

/// Returns the setup of a release, with something from a vendor's repo and an app of the distro.
fn release(release: &str) -> Value {
    json!({
        "distro": { "release": release, "allow_unsupported": true },
        "apps": { "catalog": ["firefox"] },
        "package_management": { "third_party_repos": ["docker"] },
    })
}

fn upgraded(distro: &str, from: &str, to: Option<&str>) -> Result<Option<Change>, Vec<Diagnostic>> {
    let from = installed(distro, &release(from));
    upgrade(
        &from,
        to,
        Some(&running()),
        &BTreeMap::new(),
        TODAY,
        &BTreeSet::new(),
    )
}

#[test]
fn an_upgrade_goes_to_the_newest_release_that_the_distro_allows() {
    for (distro, from, to, expected) in [
        ("debian", "11", None, Some("12")),
        ("debian", "12", None, Some("13")),
        ("debian", "13", None, None),
        ("debian", "13", Some("13"), None),
        ("ubuntu", "24.04", None, Some("26.04")),
        ("ubuntu", "25.10", None, Some("26.04")),
        // Only for people who ask for a release with short support.
        ("ubuntu", "26.04", None, None),
        ("ubuntu", "26.04", Some("26.10"), Some("26.10")),
        ("ubuntu", "26.10", None, None),
        ("fedora", "43", None, Some("45")),
        ("fedora", "43", Some("44"), Some("44")),
        ("alpine", "3.21", None, Some("3.25")),
    ] {
        let change = upgraded(distro, from, to).unwrap_or_else(|found| panic!("{found:#?}"));
        let release = change.and_then(|change| change.applied.config.distro?.release);
        assert_eq!(release.as_deref(), expected, "{distro} {from}");
    }
}

#[test]
fn a_release_that_cannot_be_reached_is_refused() {
    for (distro, from, to, code, fix) in [
        (
            "debian",
            "11",
            "13",
            "unreachable_release",
            "Upgrade to 12 first",
        ),
        ("debian", "13", "12", "older_release", "reinstall"),
        ("debian", "12", "14", "unknown_release", "\"13\""),
        (
            "ubuntu",
            "24.04",
            "26.10",
            "unreachable_release",
            "Upgrade to 26.04 first",
        ),
        ("ubuntu", "24.04", "25.10", "release_ended", "\"26.04\""),
        ("arch", "", "13", "unknown_release", "without \"--to\""),
    ] {
        let setup = if from.is_empty() {
            json!({})
        } else {
            release(from)
        };
        let from = installed(distro, &setup);
        let found = upgrade(
            &from,
            Some(to),
            Some(&running()),
            &BTreeMap::new(),
            TODAY,
            &BTreeSet::new(),
        );
        let problem = &found.unwrap_err()[0];
        assert_eq!(problem.code, code, "{distro} {to}");
        let advice = problem.fix.as_ref().unwrap();
        assert!(advice.contains(fix), "{advice}");
    }
}

#[test]
fn an_upgrade_points_the_repos_at_the_new_release_first() {
    let change = upgraded("debian", "12", None).unwrap().unwrap();
    insta::assert_snapshot!(steps(&change.plan));
    let prepares = &change.plan.steps[position(&change.plan, "upgrade.prepare")];
    let action = serde_json::to_value(&prepares.action).unwrap();
    let repos = json!(["debian-non-free-firmware", "docker"]);
    assert_eq!(action["repos"], repos);
    // Without a snapshot, packages can't go back to an older release.
    warning(&change.plan, "no_way_back");
}

/// Their files are still there, and point at the old release.
#[test]
fn an_upgrade_includes_the_repos_that_the_config_dropped() {
    let from = installed("debian", &release("12"));
    let there = BTreeSet::from(["docker".to_owned(), "vscode".to_owned()]);
    let change = upgrade(
        &from,
        None,
        Some(&running()),
        &BTreeMap::new(),
        TODAY,
        &there,
    );
    let plan = change.unwrap().unwrap().plan;
    let prepares = &plan.steps[position(&plan, "upgrade.prepare")];
    let action = serde_json::to_value(&prepares.action).unwrap();
    // The other one is in the config.
    assert_eq!(action["dropped_repos"], json!(["vscode"]));
    let message = &warning(&plan, "repo_not_in_config").message;
    assert!(
        message.contains("vscode") && message.contains("Debian 13"),
        "{message}"
    );
}

#[test]
fn fedora_is_upgraded_during_a_restart() {
    let change = upgraded("fedora", "44", None).unwrap().unwrap();
    insta::assert_snapshot!(steps(&change.plan));
}

#[test]
fn arch_only_gets_newer_packages() {
    let from = installed("arch", &release_free());
    let change = upgrade(
        &from,
        None,
        Some(&running()),
        &BTreeMap::new(),
        TODAY,
        &BTreeSet::new(),
    );
    let plan = change.unwrap().unwrap().plan;
    assert_eq!(
        ids(&plan),
        [
            "preflight.check",
            "upgrade.update",
            "settings.remove",
            "state.write"
        ]
    );
}

fn release_free() -> Value {
    json!({ "apps": { "catalog": ["firefox"] } })
}

#[test]
fn a_kernel_from_backports_is_not_removed_for_the_one_of_the_new_release() {
    let setup = |release: &str| json!({ "distro": { "release": release }, "kernel": { "source": "backports" } });
    let from = installed("debian", &setup("12"));
    let change = upgrade(
        &from,
        None,
        Some(&running()),
        &BTreeMap::new(),
        TODAY,
        &BTreeSet::new(),
    );
    let plan = change.unwrap().unwrap().plan;
    let text = steps(&plan);
    assert!(text.contains("trixie-backports"), "{text}");
    assert!(!text.contains("bookworm-backports"), "{text}");
}

#[test]
fn packages_named_after_the_release_are_replaced() {
    let setup = json!({
        "distro": { "release": "24.04" }, "kernel": { "variant": "hwe" },
    });
    let from = installed("ubuntu", &setup);
    let change = upgrade(
        &from,
        None,
        Some(&running()),
        &BTreeMap::new(),
        TODAY,
        &BTreeSet::new(),
    );
    let plan = change.unwrap().unwrap().plan;
    let (installs, removes) = (
        position(&plan, "system.packages"),
        position(&plan, "system.remove"),
    );
    assert!(position(&plan, "upgrade.install") < installs && installs < removes);
    let text = steps(&plan);
    assert!(text.contains("linux-generic-hwe-26.04"), "{text}");
    assert!(text.contains("linux-generic-hwe-24.04"), "{text}");
}

#[test]
fn edited_repos_are_only_replaced_with_agreement() {
    let edited =
        |path: &str| BTreeMap::from([(path.to_owned(), vec!["system.bootstrap".to_owned()])]);
    let from = installed("debian", &release("12"));
    let needs = |path: &str| {
        let change = upgrade(
            &from,
            None,
            Some(&running()),
            &edited(path),
            TODAY,
            &BTreeSet::new(),
        );
        change.unwrap().unwrap().plan.needs.len()
    };
    assert_eq!(needs("/etc/apt/sources.list.d/debian.sources"), 1);
    assert_eq!(needs("/etc/fstab"), 0);
}

#[test]
fn a_change_says_when_its_release_ends() {
    for (release, code) in [("43", "release_ended"), ("44", "release_ends_soon")] {
        let from = |app: &str| {
            json!({
                "distro": { "release": release, "allow_unsupported": true },
                "apps": { "catalog": [app] },
            })
        };
        let plan = changed("fedora", &from("firefox"), &from("vlc"));
        let fix = warning(&plan, code).fix.as_ref().unwrap();
        assert!(fix.contains("tuxsculpt system-upgrade"), "{fix}");
    }
}

#[test]
fn an_upgrade_that_did_not_start_is_undone_with_its_old_release() {
    for (distro, old, new) in [("debian", "12", "13"), ("fedora", "44", "45")] {
        let (before, after) = (
            installed(distro, &release(old)),
            installed(distro, &release(new)),
        );
        let recorded = Recorded {
            files: vec!["/etc/a".to_owned()],
            services: Vec::new(),
            updated_packages: false,
        };
        let undone = undo(
            &after,
            &before,
            Some(&running()),
            &recorded,
            &BTreeMap::new(),
            TODAY,
        );
        let undone = undone.unwrap_or_else(|found| panic!("{found:#?}"));
        assert_eq!(undone.applied.config, before.config);
        // Otherwise the next restart would still upgrade the system.
        let cancels = ids(&undone.plan).contains(&"upgrade.cancel");
        assert_eq!(cancels, distro == "fedora");
    }
}

/// Otherwise the next "undo" would find the same change again.
#[test]
fn undoing_a_change_without_differences_is_still_recorded() {
    let system = installed("arch", &json!({}));
    let none = (Recorded::default(), BTreeMap::new());
    let undone = undo(&system, &system, Some(&running()), &none.0, &none.1, TODAY).unwrap();
    assert_eq!(ids(&undone.plan), ["state.write"]);
}

#[test]
fn menu_entries_of_web_apps_follow_the_config() {
    const STEP: &str = "configure.apps.catalog";
    let setup = |apps: &[&str]| json!({ "apps": { "catalog": apps } });
    let one = setup(&["firefox", "netflix"]);
    let plan = changed("arch", &one, &setup(&["firefox", "netflix", "canva"]));
    assert!(ids(&plan).contains(&STEP), "{:?}", ids(&plan));
    let plan = changed("arch", &one, &setup(&["firefox", "netflix", "mpv"]));
    assert!(!ids(&plan).contains(&STEP), "{:?}", ids(&plan));
    let plan = changed("arch", &one, &setup(&["firefox"]));
    assert!(ids(&plan).contains(&"settings.remove"), "{:?}", ids(&plan));
}

/// Each desktop keeps the font in its own settings.
#[test]
fn a_new_desktop_gets_the_chosen_font() {
    let setup = |environments: &[&str]| {
        json!({
            "fonts": { "monospace": "fira-code-nerd" },
            "desktop": { "environments": environments },
        })
    };
    let plan = changed("arch", &setup(&["gnome"]), &setup(&["gnome", "kde"]));
    assert!(ids(&plan).contains(&"configure.fonts"), "{:?}", ids(&plan));
}
