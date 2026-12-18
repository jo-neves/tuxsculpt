//! Loading a config from several files, presets and command-line values.

use std::{cell::RefCell, collections::HashMap, fmt::Write as _, fs, path::Path};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tuxsculpt::{
    config::layers::{Inputs, load, preset, preset_names},
    diagnostic::Diagnostic,
};

/// Serves fixed text instead of reading standard input and the network.
#[derive(Default)]
struct FakeInputs {
    stdin: String,
    pages: HashMap<String, String>,
    downloads: RefCell<usize>,
}

impl Inputs for FakeInputs {
    fn read_stdin(&self) -> Result<String, String> {
        Ok(self.stdin.clone())
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, String> {
        *self.downloads.borrow_mut() += 1;
        self.pages
            .get(url)
            .map(|page| page.clone().into_bytes())
            .ok_or_else(|| "not found".to_owned())
    }
}

fn write(dir: &TempDir, name: &str, config: &Value) -> String {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, config.to_string()).unwrap();
    path.display().to_string()
}

fn load_files(files: &[String], set: &[&str]) -> Result<Value, Diagnostic> {
    let set: Vec<_> = set.iter().map(|&value| value.to_owned()).collect();
    load(files, &set, &FakeInputs::default()).map(|config| serde_json::to_value(config).unwrap())
}

fn hash(text: &str) -> String {
    Sha256::digest(text)
        .iter()
        .fold(String::new(), |mut hash, byte| {
            write!(hash, "{byte:02x}").unwrap();
            hash
        })
}

#[test]
fn later_files_win_and_null_unsets() {
    let dir = TempDir::new().unwrap();
    let base = write(
        &dir,
        "base.json",
        &json!({ "kernel": { "build": "source", "jobs": 8 }, "fonts": { "families": ["noto", "inter"] } }),
    );
    let change = write(
        &dir,
        "change.json",
        &json!({ "kernel": { "build": "precompiled", "jobs": null, "variant": "lts" }, "fonts": { "families": ["noto"] } }),
    );
    assert_eq!(
        load_files(&[base, change], &[]).unwrap(),
        json!({ "kernel": { "build": "precompiled", "variant": "lts" }, "fonts": { "families": ["noto"] } })
    );
}

#[test]
fn set_overrides_every_file() {
    let dir = TempDir::new().unwrap();
    let base = write(
        &dir,
        "base.json",
        &json!({ "kernel": { "variant": "zen" } }),
    );
    let config = load_files(
        &[base],
        &[
            "kernel.variant=lts",
            "disk.lvm=true",
            "fonts.families=[\"noto\"]",
            "disk.target=/dev/disk/by-id/a=b",
        ],
    )
    .unwrap();
    assert_eq!(
        config,
        json!({
            "kernel": { "variant": "lts" },
            "disk": { "lvm": true, "target": "/dev/disk/by-id/a=b" },
            "fonts": { "families": ["noto"] },
        })
    );
}

#[test]
fn set_accepts_numbers_where_the_config_needs_text() {
    assert_eq!(
        load_files(&[], &["distro.release=13", "boot.timeout_seconds=3"]).unwrap(),
        json!({ "distro": { "release": "13" }, "boot": { "timeout_seconds": 3 } })
    );
}

#[test]
fn set_without_a_value_is_rejected() {
    for set in ["kernel.variant", "=lts", "kernel..variant=lts"] {
        let error = load_files(&[], &[set]).unwrap_err();
        assert_eq!(error.code, "invalid_set", "{set}");
    }
}

#[test]
fn set_errors_do_not_show_the_value() {
    let error = load_files(&[], &["encryption.passphrase=hunter2"]).unwrap_err();
    assert!(!format!("{error:?}").contains("hunter2"), "{error:?}");
}

#[test]
fn reads_a_config_from_standard_input() {
    let inputs = FakeInputs {
        stdin: json!({ "init": "openrc" }).to_string(),
        ..FakeInputs::default()
    };
    let config = load(&["-".to_owned()], &[], &inputs).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        json!({ "init": "openrc" })
    );
}

#[test]
fn every_preset_loads() {
    assert!(preset_names().count() > 0);
    for name in preset_names() {
        load_files(&[name.to_owned()], &[]).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert!(preset(name).is_some());
    }
}

#[test]
fn extends_a_preset_and_keeps_its_other_values() {
    let dir = TempDir::new().unwrap();
    let file = write(
        &dir,
        "my.json",
        &json!({ "$schema": "x", "extends": "fedora-kde", "disk": { "filesystem": "xfs" } }),
    );
    let config = load_files(&[file], &[]).unwrap();
    assert_eq!(config["disk"]["filesystem"], "xfs");
    assert_eq!(config["disk"]["scheme"], "auto");
    assert_eq!(config["distro"]["name"], "fedora");
    // Only the result matters from here on, not how it was put together.
    assert_eq!(config.get("extends"), None);
    assert_eq!(config.get("$schema"), None);
}

#[test]
fn unknown_preset_suggests_a_close_name() {
    let dir = TempDir::new().unwrap();
    let file = write(&dir, "my.json", &json!({ "extends": "fedora-kd" }));
    let error = load_files(&[file], &[]).unwrap_err();
    assert_eq!(error.code, "unknown_preset");
    assert!(error.fix.unwrap().contains("fedora-kde"));
}

#[test]
fn extended_files_are_found_next_to_the_file_that_names_them() {
    let dir = TempDir::new().unwrap();
    write(&dir, "shared/base.json", &json!({ "init": "systemd" }));
    write(
        &dir,
        "shared/server.json",
        &json!({ "extends": "./base.json" }),
    );
    let file = write(&dir, "my.json", &json!({ "extends": "shared/server.json" }));
    assert_eq!(
        load_files(&[file], &[]).unwrap(),
        json!({ "init": "systemd" })
    );
}

#[test]
fn files_that_extend_each_other_are_rejected() {
    let dir = TempDir::new().unwrap();
    let file = write(&dir, "a.json", &json!({ "extends": "./b.json" }));
    write(&dir, "b.json", &json!({ "extends": "./a.json" }));
    assert_eq!(load_files(&[file], &[]).unwrap_err().code, "extends_loop");
}

#[test]
fn files_that_extend_each_other_through_folders_are_rejected() {
    let dir = TempDir::new().unwrap();
    // Each round makes the path longer, so the text alone never repeats.
    let file = write(&dir, "x/a.json", &json!({ "extends": "../x/a.json" }));
    assert_eq!(load_files(&[file], &[]).unwrap_err().code, "extends_loop");
}

#[test]
fn null_unsets_a_value_from_an_earlier_file_even_with_extends() {
    let dir = TempDir::new().unwrap();
    let first = write(
        &dir,
        "first.json",
        &json!({ "printing": { "cups": true }, "init": "openrc" }),
    );
    write(&dir, "base.json", &json!({ "init": "systemd" }));
    let second = write(
        &dir,
        "second.json",
        &json!({ "extends": "./base.json", "printing": null }),
    );
    assert_eq!(
        load_files(&[first, second], &[]).unwrap(),
        json!({ "init": "systemd" })
    );
}

#[test]
fn local_paths_are_relative_to_the_file_that_sets_them() {
    let dir = TempDir::new().unwrap();
    write(
        &dir,
        "shared/base.json",
        &json!({
            "kernel": { "build": "source", "config": { "base": "distro", "fragments": ["./my.config"] }, "patches": ["p/*.patch"] },
            "post_install": { "scripts": ["./setup.sh", "/opt/x.sh"], "files": [{ "source": "motd", "destination": "/etc/motd" }] },
            "network": { "proxy": { "ca_certificate": "ca.pem" } },
            "disk": { "image": { "path": "out.qcow2" } },
        }),
    );
    let file = write(&dir, "my.json", &json!({ "extends": "shared/base.json" }));
    let config = load_files(&[file], &[]).unwrap();
    let shared = format!("{}/shared", dir.path().display());
    assert_eq!(config["kernel"]["config"]["base"], "distro");
    assert_eq!(
        config["kernel"]["config"]["fragments"],
        json!([format!("{shared}/my.config")])
    );
    assert_eq!(
        config["kernel"]["patches"],
        json!([format!("{shared}/p/*.patch")])
    );
    assert_eq!(
        config["post_install"]["scripts"],
        json!([format!("{shared}/setup.sh"), "/opt/x.sh"])
    );
    assert_eq!(
        config["post_install"]["files"][0]["source"],
        format!("{shared}/motd")
    );
    assert_eq!(
        config["network"]["proxy"]["ca_certificate"],
        format!("{shared}/ca.pem")
    );
    assert_eq!(
        config["disk"]["image"]["path"],
        format!("{shared}/out.qcow2")
    );
}

#[test]
fn the_app_file_is_added_to_the_catalog_list() {
    let dir = TempDir::new().unwrap();
    write(&dir, "more.json", &json!(["gimp", "firefox"]));
    let file = write(
        &dir,
        "my.json",
        &json!({ "apps": { "catalog": ["firefox"], "file": "./more.json" } }),
    );
    assert_eq!(
        load_files(&[file], &[]).unwrap(),
        json!({ "apps": { "catalog": ["firefox", "gimp"] } })
    );
}

#[test]
fn remote_configs_must_match_their_hash() {
    let url = "https://example.com/base.json";
    let page = json!({ "init": "systemd" }).to_string();
    let inputs = FakeInputs {
        pages: HashMap::from([(url.to_owned(), page.clone())]),
        ..FakeInputs::default()
    };
    let good = format!("{url}#sha256={}", hash(&page));
    let config = load(&[good], &[], &inputs).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        json!({ "init": "systemd" })
    );

    let bad = format!("{url}#sha256={}", hash("something else"));
    let error = load(&[bad], &[], &inputs).unwrap_err();
    assert_eq!(error.code, "hash_mismatch");
}

#[test]
fn remote_configs_without_a_hash_are_never_downloaded() {
    for url in [
        "https://example.com/a.json",
        "https://example.com/a.json#sha256=abc",
        "http://example.com/a.json",
    ] {
        let inputs = FakeInputs::default();
        let error = load(&[url.to_owned()], &[], &inputs).unwrap_err();
        assert_eq!(error.code, "unpinned_url", "{url}");
        assert_eq!(*inputs.downloads.borrow(), 0);
    }
}

#[test]
fn remote_configs_cannot_use_local_files() {
    let url = "https://example.com/base.json";
    for config in [
        json!({ "post_install": { "scripts": ["./x.sh"] } }),
        json!({ "post_install": { "files": [{ "source": "/etc/shadow", "destination": "/srv/x" }] } }),
        json!({ "extends": "./other.json" }),
        json!({ "disk": { "target": "image", "image": { "path": "/home/me/photos.img" } } }),
    ] {
        let page = config.to_string();
        let inputs = FakeInputs {
            pages: HashMap::from([(url.to_owned(), page.clone())]),
            ..FakeInputs::default()
        };
        let error = load(&[format!("{url}#sha256={}", hash(&page))], &[], &inputs).unwrap_err();
        assert_eq!(error.code, "remote_local_path", "{config}");
    }
}

#[test]
fn errors_name_the_file_and_the_field() {
    let dir = TempDir::new().unwrap();
    let good = write(&dir, "good.json", &json!({ "init": "systemd" }));
    let bad = write(
        &dir,
        "bad.json",
        &json!({ "disk": { "filesystem": "ntfs" } }),
    );
    let error = load_files(&[good, bad.clone()], &[]).unwrap_err();
    assert_eq!(error.code, "invalid_value");
    assert_eq!(error.file.as_deref(), Some(bad.as_str()));
    assert_eq!(error.path.as_deref(), Some("disk.filesystem"));
}

#[test]
fn fields_that_only_clash_after_merging_are_reported() {
    let dir = TempDir::new().unwrap();
    let base = write(
        &dir,
        "a.json",
        &json!({ "kernel": { "build": "source", "jobs": 8 } }),
    );
    let change = write(
        &dir,
        "b.json",
        &json!({ "kernel": { "build": "precompiled" } }),
    );
    let error = load_files(&[base, change], &[]).unwrap_err();
    assert_eq!(error.path.as_deref(), Some("kernel"));
    assert_eq!(error.file, None);
}

#[test]
fn missing_and_broken_files_are_reported() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("none.json").display().to_string();
    assert_eq!(
        load_files(&[missing], &[]).unwrap_err().code,
        "unreadable_file"
    );

    let broken = dir.path().join("broken.json");
    fs::write(&broken, "{ \"init\": ").unwrap();
    let error = load_files(&[broken.display().to_string()], &[]).unwrap_err();
    assert_eq!(error.code, "invalid_json");
    assert!(error.message.contains("line 1"), "{}", error.message);
}

#[test]
fn a_config_must_be_an_object() {
    let dir = TempDir::new().unwrap();
    let file = write(&dir, "list.json", &json!(["firefox"]));
    assert_eq!(load_files(&[file], &[]).unwrap_err().code, "invalid_value");
}

#[test]
fn a_file_in_the_current_folder_keeps_short_paths() {
    // `examples/` is relative to the package root, where Cargo runs tests.
    assert!(Path::new("examples/source-kernel.json").exists());
    let config = load_files(&["examples/source-kernel.json".to_owned()], &[]).unwrap();
    assert_eq!(
        config["kernel"]["config"]["fragments"],
        json!(["examples/my.config"])
    );
}

#[test]
fn set_cannot_extend_a_config() {
    for set in ["extends=fedora-kde", "extends=null"] {
        let error = load_files(&[], &[set]).unwrap_err();
        assert_eq!(error.code, "invalid_set", "{set}");
        assert_eq!(error.path.as_deref(), Some("extends"), "{set}");
    }
}
