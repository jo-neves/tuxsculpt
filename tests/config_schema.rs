//! The JSON Schema and the Rust parser must agree on what a valid config is.

use std::{collections::BTreeSet, fs, path::PathBuf};

use serde_json::{Value, json};
use tuxsculpt::config::{Config, schema};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn examples() -> Vec<(String, Value)> {
    let examples: Vec<_> = fs::read_dir(repo_root().join("examples"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (
                path.display().to_string(),
                serde_json::from_str(&text).unwrap(),
            )
        })
        .collect();
    assert!(!examples.is_empty(), "no examples found");
    examples
}

/// Returns every ` ```json ` block in a Markdown file. Blocks that show a single section are
/// wrapped in braces to make a full document.
fn markdown_configs(file: &str) -> Vec<Value> {
    let text = fs::read_to_string(repo_root().join(file)).unwrap();
    text.split("```json")
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap().trim())
        .map(|block| {
            let document = if block.starts_with('{') {
                block.to_owned()
            } else {
                format!("{{{block}}}")
            };
            serde_json::from_str(&document).unwrap_or_else(|e| panic!("{file}: {e}\n{block}"))
        })
        .collect()
}

#[track_caller]
fn assert_accepted(name: &str, config: &Value) {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(config)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{name}: schema rejected it: {errors:#?}");

    let parsed: Config = serde_json::from_value(config.clone())
        .unwrap_or_else(|e| panic!("{name}: parser rejected it: {e}"));
    let written = serde_json::to_value(&parsed).unwrap();
    assert_eq!(&written, config, "{name}: round trip changed the config");
}

#[track_caller]
fn assert_rejected(config: &Value) {
    let validator = jsonschema::validator_for(&schema()).unwrap();
    assert!(!validator.is_valid(config), "schema accepted {config}");
    let parsed = serde_json::from_value::<Config>(config.clone());
    assert!(parsed.is_err(), "parser accepted {config}");
}

#[test]
fn schema_is_valid_json_schema() {
    jsonschema::meta::validate(&schema()).unwrap();
}

#[test]
fn schema_id_points_at_the_release_tag() {
    let expected = format!(
        "https://raw.githubusercontent.com/jo-neves/tuxsculpt/v{}/schema/tuxsculpt.schema.json",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(schema()["$id"], json!(expected));
}

#[test]
fn examples_are_valid() {
    for (name, config) in examples() {
        assert_accepted(&name, &config);
    }
}

#[test]
fn examples_cover_every_section() {
    let schema = schema();
    let sections: BTreeSet<_> = schema["properties"].as_object().unwrap().keys().collect();
    let examples = examples();
    let used: BTreeSet<_> = examples
        .iter()
        .flat_map(|(_, config)| config.as_object().unwrap().keys())
        .collect();
    let missing: Vec<_> = sections.difference(&used).collect();
    assert!(missing.is_empty(), "no example uses {missing:?}");
}

#[test]
fn configs_in_the_readme_are_valid() {
    for config in markdown_configs("README.md") {
        assert_accepted("README.md", &config);
    }
}

#[test]
fn rejects_unknown_fields() {
    assert_rejected(&json!({ "dsitro": { "name": "arch" } }));
    assert_rejected(&json!({ "distro": { "nmae": "arch" } }));
    assert_rejected(&json!({ "kernel": { "build": "precompiled", "varient": "lts" } }));
}

#[test]
fn rejects_plain_text_secrets() {
    let account = |field: &str, value: Value| json!({ "users": { "accounts": [{ "name": "me", field: value }] } });
    assert_rejected(&account("password", json!("hunter2")));
    assert_rejected(&account("password_hash", json!("hunter2")));
    assert_rejected(&account(
        "ssh_keys",
        json!(["-----BEGIN OPENSSH PRIVATE KEY-----"]),
    ));
    assert_rejected(&json!({ "encryption": { "passphrase": "hunter2" } }));
    assert_rejected(
        &json!({ "network": { "wifi": [{ "ssid": "home", "passphrase": "hunter2" }] } }),
    );
    assert_rejected(&json!({ "network": { "proxy": { "http": "http://me:hunter2@proxy:8080" } } }));
    assert_rejected(&json!({ "dotfiles": { "repo": "https://token@github.com/me/dots" } }));
}

#[test]
fn misplaced_secrets_are_not_echoed() {
    let account = |field: &str, value: &Value| json!({ "users": { "accounts": [{ "name": "me", field: value }] } });
    for secret in [
        json!("hunter2"),
        json!(7_315_550),
        json!({ "secret": "hunter2!" }),
    ] {
        let configs = [
            account("password", &secret),
            account("password_hash", &secret),
            account("ssh_keys", &secret),
            account("ssh_keys", &json!([secret])),
            json!({ "encryption": { "passphrase": secret } }),
            json!({ "encryption": { "keyfile": secret } }),
            json!({ "network": { "wifi": [{ "ssid": "home", "passphrase": secret }] } }),
            json!({ "network": { "vpn": [{ "name": "a", "type": "wireguard", "config": secret }] } }),
            json!({ "network": { "proxy": { "credentials": secret } } }),
            json!({ "apps": { "git": { "ssh_key_passphrase": secret } } }),
        ];
        for config in configs {
            assert_rejected(&config);
            let error = serde_json::from_value::<Config>(config.clone())
                .unwrap_err()
                .to_string();
            let leaked = error.contains("hunter2") || error.contains("7315550");
            assert!(!leaked, "{config} leaked its value: {error}");
        }
    }
}

#[test]
fn rejected_password_hash_says_how_to_create_one() {
    let config = json!({ "users": { "accounts": [{ "name": "me", "password_hash": "hunter2" }] } });
    let error = serde_json::from_value::<Config>(config)
        .unwrap_err()
        .to_string();
    assert!(error.contains("openssl passwd -6"), "{error}");
}

#[test]
fn kernel_build_selects_the_allowed_fields() {
    assert_rejected(&json!({ "kernel": { "build": "precompiled", "jobs": 8 } }));
    assert_rejected(&json!({ "kernel": { "build": "source", "variant": "lts" } }));
    assert_rejected(&json!({ "kernel": { "build": "other" } }));
}

#[test]
fn layers_can_change_one_field() {
    for layer in [
        json!({ "kernel": { "version": "6.13" } }),
        json!({ "kernel": { "variant": "lts" } }),
        json!({ "kernel": { "jobs": 4 } }),
        json!({ "distro": { "release": "26.04" } }),
        json!({ "disk": { "swap": { "size": "8G" } } }),
        json!({ "disk": { "image": { "size": "8G" } } }),
        json!({ "disk": { "raid": { "backend": "mdadm" } } }),
        json!({ "dotfiles": { "ref": "v2" } }),
        json!({ "locale": { "input_method": { "engines": ["mozc"] } } }),
        json!({ "privacy": { "tor_bridges": { "lines": ["obfs4 192.0.2.1:443"] } } }),
    ] {
        // The round trip also proves that parsing adds nothing the layer didn't set.
        assert_accepted("layer", &layer);
    }
}

#[test]
fn layers_can_unset_fields_of_the_other_kernel_build() {
    let layer = json!({ "kernel": { "build": "precompiled", "jobs": null, "patches": null } });
    assert!(
        jsonschema::validator_for(&schema())
            .unwrap()
            .is_valid(&layer)
    );
    serde_json::from_value::<Config>(layer).unwrap();
}

#[test]
fn remote_base_config_needs_https_and_a_hash() {
    let hash = "a".repeat(64);
    assert_accepted(
        "pinned",
        &json!({ "extends": { "url": "https://example.com/a.json", "sha256": hash } }),
    );
    assert_rejected(&json!({ "extends": "https://example.com/a.json" }));
    assert_rejected(&json!({ "extends": { "url": "https://example.com/a.json" } }));
    assert_rejected(&json!({ "extends": { "url": "http://example.com/a.json", "sha256": hash } }));
}

#[test]
fn local_base_config_can_be_a_preset_or_a_path() {
    for base in [
        "fedora-kde",
        "./base.json",
        "/etc/base.json",
        r"C:\configs\base.json",
    ] {
        assert_accepted(base, &json!({ "extends": base }));
    }
}

#[test]
fn rejects_malformed_values() {
    assert_rejected(&json!({ "disk": { "target": "sda" } }));
    assert_rejected(&json!({ "disk": { "keep": ["home"] } }));
    assert_rejected(&json!({ "disk": { "swap": { "type": "file", "size": "8 gigs" } } }));
    for full_name in ["Ops: web", "Ana\nB"] {
        let account = json!({ "name": "ana", "full_name": full_name });
        assert_rejected(&json!({ "users": { "accounts": [account] } }));
    }
    assert_rejected(&json!({ "network": { "hostname": "my_pc!" } }));
    assert_rejected(&json!({ "users": { "accounts": [{ "name": "Me" }] } }));
    assert_rejected(&json!({ "dev_envs": { "envs": { "cobol": {} } } }));
}

#[test]
fn rejects_out_of_range_tpm2_registers() {
    assert_accepted(
        "highest",
        &json!({ "encryption": { "tpm2_pcrs": [0, 23] } }),
    );
    assert_rejected(&json!({ "encryption": { "tpm2_pcrs": [24] } }));
}

#[test]
fn rejects_raid_with_fewer_than_2_disks() {
    let raid = |disks: Value| json!({ "disk": { "raid": { "level": "raid1", "disks": disks } } });
    assert_accepted("2 disks", &raid(json!(["/dev/sda", "/dev/sdb"])));
    assert_rejected(&raid(json!(["/dev/sda"])));
    assert_rejected(&raid(json!([])));
}

#[test]
fn rejects_zero_where_it_makes_no_sense() {
    assert_rejected(&json!({ "kernel": { "build": "source", "jobs": 0 } }));
    assert_rejected(&json!({ "security": { "ssh": { "port": 0 } } }));
    assert_rejected(&json!({ "package_management": { "parallel_downloads": 0 } }));
}

#[test]
fn rejects_the_same_raid_disk_twice() {
    assert_rejected(
        &json!({ "disk": { "raid": { "level": "raid1", "disks": ["/dev/sda", "/dev/sda"] } } }),
    );
}

#[test]
fn raid10_needs_4_disks() {
    let raid10 =
        |disks: Value| json!({ "disk": { "raid": { "level": "raid10", "disks": disks } } });
    assert_accepted(
        "4 disks",
        &raid10(json!(["/dev/sda", "/dev/sdb", "/dev/sdc", "/dev/sdd"])),
    );
    assert_rejected(&raid10(json!(["/dev/sda", "/dev/sdb", "/dev/sdc"])));
}

#[test]
fn rejects_impossible_monitor_settings() {
    for (field, value) in [
        ("scale", 0.0),
        ("scale", -1.5),
        ("refresh_hz", 0.0),
        ("refresh_hz", -1.0),
    ] {
        assert_rejected(&json!({ "hardware": { "monitors": [{ "name": "DP-1", field: value }] } }));
    }
}

#[test]
fn rejects_command_line_options_as_values() {
    for repo in [
        "--upload-pack=evil@h:x",
        "-x@h:y",
        "me@-oProxyCommand=evil:x",
        "ssh://-oProxyCommand=evil/x",
    ] {
        assert_rejected(&json!({ "dotfiles": { "repo": repo } }));
    }
    assert_rejected(&json!({ "dotfiles": { "ref": "--upload-pack=evil" } }));
    assert_rejected(&json!({ "dotfiles": { "packages": ["--target=/"] } }));
    assert_rejected(&json!({ "apps": { "custom": { "pacman": ["--config=evil"] } } }));
    assert_rejected(&json!({ "services": { "enable": ["--root=/"] } }));
    assert_rejected(&json!({ "services": { "disable": ["--root=/"] } }));
    assert_rejected(&json!({ "kernel": { "build": "source", "from": "--upload-pack=evil" } }));
}

#[test]
fn accepts_common_repo_addresses_and_refs() {
    for repo in [
        "https://github.com/me/dots",
        "git@github.com:me/dots.git",
        "ssh://git@example.com:2222/me/dots",
        "ssh://example.com/dots",
    ] {
        assert_accepted(repo, &json!({ "dotfiles": { "repo": repo } }));
    }
    for reference in ["main", "feature/new-bar", "v1.2.3", "3d3c42e5aac5"] {
        assert_accepted(reference, &json!({ "dotfiles": { "ref": reference } }));
    }
}

/// Builds IP addresses from every mix of groups before and after `::`, and checks that the schema,
/// the parser and the standard library agree on each one.
#[test]
fn ip_addresses_match_the_standard_library() {
    let mut addresses: Vec<String> = [
        "192.168.1.1",
        "0.0.0.0",
        "255.255.255.255",
        "256.1.1.1",
        "1.2.3",
        "1.2.3.4.5",
        "01.2.3.4",
        "not-an-ip",
        "",
        "fe80::1%eth0",
        "12345::",
        "g::",
        ":::",
        "1::2::3",
        " ::1",
    ]
    .map(str::to_owned)
    .to_vec();
    for before in 0..=9 {
        for after in 0..=9 {
            let (head, tail) = (vec!["ab0"; before].join(":"), vec!["1"; after].join(":"));
            addresses.push(format!("{head}::{tail}"));
            addresses.push(format!("{head}::{tail}:192.0.2.1"));
            addresses.push(format!("{head}:{tail}"));
            addresses.push(format!("{head}:{tail}:192.0.2.1"));
        }
        addresses.push(format!("{}::192.0.2.1", vec!["ab0"; before].join(":")));
    }
    let validator = jsonschema::validator_for(&schema()).unwrap();
    for address in addresses {
        let expected = address.parse::<std::net::IpAddr>().is_ok();
        for config in [
            json!({ "network": { "dns": [address] } }),
            json!({ "network": { "interfaces": [{ "name": "eth0", "gateway": address }] } }),
        ] {
            assert_eq!(validator.is_valid(&config), expected, "schema: {config}");
            assert_eq!(
                serde_json::from_value::<Config>(config.clone()).is_ok(),
                expected,
                "parser: {config}"
            );
        }
    }
}

#[test]
fn gentoo_options_are_checked() {
    assert_accepted(
        "gentoo",
        &json!({ "gentoo": {
            "hardened": true,
            "packages": "compile",
            "testing": false,
            "testing_packages": ["app-editors/neovim"],
            "use": ["wayland", "-X"],
            "package_use": { "media-video/mpv": ["pipewire", "-cuda"] },
            "cflags": "-O2 -pipe -march=native",
            "jobs": 4,
            "accept_licenses": ["linux-fw-redistributable", "@BINARY-REDISTRIBUTABLE"],
        } }),
    );
    for wrong in [
        json!({ "use": ["way land"] }),
        json!({ "use": ["\"; rm"] }),
        json!({ "package_use": { "mpv": ["pipewire"] } }),
        json!({ "package_use": { "media-video/mpv": ["$(id)"] } }),
        json!({ "testing_packages": ["neovim"] }),
        // These files are read like a shell script.
        json!({ "cflags": "-O2 $(id)" }),
        json!({ "cflags": "-O2\"" }),
        json!({ "cflags": "O2" }),
        json!({ "accept_licenses": ["*"] }),
        json!({ "jobs": 0 }),
        json!({ "packages": "both" }),
    ] {
        assert_rejected(&json!({ "gentoo": wrong }));
    }
}
