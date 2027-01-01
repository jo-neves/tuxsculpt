//! One test for each validation rule.

mod apple;
#[path = "../common/mod.rs"]
mod common;
mod disks;
mod disks_with_data;
mod gentoo;
mod graphics;
mod privacy;
mod software;
mod system;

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

fn raid1(changes: &Value) -> Value {
    let raid = json!({ "level": "raid1", "disks": [DISK, "/dev/disk/by-id/b"] });
    merged(json!({ "disk": { "raid": raid } }), changes)
}

fn merged(mut config: Value, changes: &Value) -> Value {
    json_patch::merge(&mut config, changes);
    config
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

fn codes(found: &[Diagnostic], severity: Severity) -> Vec<&'static str> {
    let found = found.iter().filter(|problem| problem.severity == severity);
    found.map(|problem| problem.code).collect()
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

fn keep(changes: &Value) -> Value {
    merged(
        json!({ "disk": { "keep": ["/home"], "filesystem": "btrfs" } }),
        changes,
    )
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
