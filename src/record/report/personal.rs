//! Knows which details are personal: in a config, in a hardware report, and on this computer.

use std::{fs, process::Command};

use serde_json::Value;

use crate::{
    config::Config,
    detect::Hardware,
    record::{
        redact::{Kind, split_partition},
        secret,
    },
};

/// The config fields that say who the user is. `*` stands for every item in a list. Addresses,
/// home folders and disk names are found by their form, wherever they are.
const CONFIG: [(&str, Kind); 20] = [
    ("users.accounts.*.password_hash", Kind::Secret),
    // Who gets a private bridge depends on them staying unknown.
    ("privacy.tor_bridges.lines.*", Kind::Secret),
    ("users.accounts.*.name", Kind::User),
    ("post_install.files.*.owner", Kind::User),
    ("dotfiles.user", Kind::User),
    ("apps.git.user", Kind::User),
    ("users.accounts.*.full_name", Kind::Name),
    ("apps.git.name", Kind::Name),
    ("apps.git.email", Kind::Email),
    ("apps.git.gpg_key_id", Kind::Key),
    ("users.accounts.*.ssh_keys.*", Kind::Key),
    ("network.hostname", Kind::Hostname),
    ("network.proxy.exceptions.*", Kind::Hostname),
    ("network.proxy.http", Kind::Address),
    ("network.proxy.https", Kind::Address),
    ("network.proxy.socks", Kind::Address),
    ("dotfiles.repo", Kind::Address),
    ("network.wifi.*.ssid", Kind::Network),
    ("network.vpn.*.name", Kind::Network),
    ("disk.partitions.*.label", Kind::Label),
];

const HARDWARE: [(&str, Kind); 7] = [
    ("disks.*.serial", Kind::Serial),
    ("disks.*.ids.*", Kind::Disk),
    ("disks.*.partitions.*.ids.*", Kind::Disk),
    ("disks.*.partitions.*.label", Kind::Label),
    ("disks.*.volumes.*.label", Kind::Label),
    ("disks.*.volumes.*.path", Kind::Volume),
    ("disks.*.volumes.*.ids.*", Kind::Volume),
];

const BY_ID: &str = "/dev/disk/by-id/";

/// Returns every secret and personal detail that's known. `sources` says where the config came from.
pub(super) fn details(
    sources: &[String],
    configs: [Option<&Config>; 2],
    computers: [Option<&Hardware>; 2],
) -> Vec<(Kind, String)> {
    let mut found: Vec<_> = secret::values()
        .into_iter()
        .map(|value| (Kind::Secret, value))
        .collect();
    // Both only hold text, numbers, lists and maps with text keys, which always convert.
    let configs = serde_json::to_value(configs).expect("configs convert to JSON");
    let computers = serde_json::to_value(computers).expect("hardware converts to JSON");
    for (fields, json) in [(&CONFIG[..], &configs), (&HARDWARE[..], &computers)] {
        for json in json.as_array().into_iter().flatten() {
            for (path, kind) in fields {
                let path: Vec<_> = path.split('.').collect();
                strings_at(json, &path, &mut |text| add(&mut found, *kind, text));
            }
        }
    }
    for source in sources.iter().filter(|source| source.contains("://")) {
        let url = source.split('#').next().unwrap_or(source);
        add(&mut found, Kind::Address, url);
    }
    found.extend(this_computer());
    found
}

/// Adds a value, and the parts of it that also appear on their own.
fn add(found: &mut Vec<(Kind, String)>, kind: Kind, value: &str) {
    match kind {
        Kind::Disk => {
            // The other names are found by their form, or say only where the disk is plugged in.
            if let Some(name) = value.strip_prefix(BY_ID) {
                found.push((kind, split_partition(name).0.to_owned()));
            }
            return;
        }
        Kind::Volume if value.starts_with("/dev/disk/") => return,
        Kind::Key => {
            // "ssh-ed25519 <key> <comment>"
            let mut parts = value.splitn(3, ' ').skip(1);
            found.extend(parts.next().map(|key| (kind, key.to_owned())));
            found.extend(parts.next().map(|comment| (Kind::Name, comment.to_owned())));
        }
        Kind::Address => {
            let rest = value.split_once("://").map_or(value, |(_, rest)| rest);
            let rest = rest.split_once('@').map_or(rest, |(_, rest)| rest);
            let is_port = |part: &&str| part.bytes().all(|byte| byte.is_ascii_digit());
            let mut parts = rest.split(['/', ':']).filter(|part| !is_port(part));
            let host = parts.next().unwrap_or_default();
            // "github.com/<owner>/<repository>"
            match parts.next() {
                Some(owner) => found.push((Kind::User, owner.to_owned())),
                None => found.push((Kind::Hostname, host.to_owned())),
            }
        }
        _ => {}
    }
    found.push((kind, value.to_owned()));
}

/// Calls `use_text` for every text at `path`.
fn strings_at(value: &Value, path: &[&str], use_text: &mut impl FnMut(&str)) {
    match (path, value) {
        ([], Value::String(text)) => use_text(text),
        (["*", rest @ ..], Value::Array(items)) => {
            for item in items {
                strings_at(item, rest, use_text);
            }
        }
        ([name, rest @ ..], Value::Object(fields)) => {
            if let Some(field) = fields.get(*name) {
                strings_at(field, rest, use_text);
            }
        }
        _ => {}
    }
}

/// Returns the names of this computer and of the user who runs `tuxsculpt`.
fn this_computer() -> impl Iterator<Item = (Kind, String)> {
    let users = ["USER", "LOGNAME", "SUDO_USER", "USERNAME"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|user| (Kind::User, user));
    let hostname = hostname().unwrap_or_default();
    let short = hostname.split('.').next().unwrap_or_default().to_owned();
    users.chain([(Kind::Hostname, hostname), (Kind::Hostname, short)])
}

fn hostname() -> Option<String> {
    if let Ok(name) = fs::read_to_string("/proc/sys/kernel/hostname") {
        return Some(name.trim().to_owned());
    }
    // Windows and macOS have this command.
    let output = Command::new("hostname").output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Text fields that say nothing about the user, or whose values are found by their form.
    const NOT_PERSONAL: [&str; 73] = [
        "$schema",
        "apps.catalog.*",
        "apps.custom.*.*",
        "apps.file",
        "apps.git.default_branch",
        "apps.git.editor",
        "apps.git.pager",
        "boot.kernel_parameters.*",
        "dev_envs.envs.*.components.*",
        "dev_envs.envs.*.frameworks.*",
        "dev_envs.envs.*.package_managers.*",
        "dev_envs.envs.*.toolchain",
        "dev_envs.envs.*.tools.*",
        "dev_envs.envs.*.version",
        "disk.image.path",
        "disk.image.size",
        "disk.keep.*",
        "disk.partitions.*.device",
        "disk.partitions.*.disk",
        "disk.partitions.*.mount",
        "disk.partitions.*.size",
        "disk.raid.disks.*",
        "disk.subvolumes.*.mount",
        "disk.subvolumes.*.name",
        "disk.swap.size",
        "disk.target",
        "distro.mirrors.*",
        "distro.release",
        "dotfiles.packages.*",
        "dotfiles.ref",
        "dual_boot.linux_size",
        "extends",
        "extends.sha256",
        "extends.url",
        "fonts.families.*",
        "fonts.monospace",
        "gentoo.accept_licenses.*",
        "gentoo.cflags",
        "gentoo.package_use.*.*",
        "gentoo.testing_packages.*",
        "gentoo.use.*",
        "graphics.gpus.*.branch",
        "graphics.gpus.*.match",
        "hardware.monitors.*.name",
        "hardware.monitors.*.resolution",
        "kernel.config.base",
        "kernel.config.fragments.*",
        "kernel.from",
        "kernel.patches.*",
        "kernel.source",
        "kernel.variant",
        "kernel.version",
        "locale.console_keymap",
        "locale.input_method.engines.*",
        "locale.keyboard_layouts.*",
        "locale.language",
        "locale.timezone",
        "network.dns.*",
        "network.interfaces.*.addresses.*",
        "network.interfaces.*.gateway",
        "network.interfaces.*.name",
        "network.proxy.ca_certificate",
        "package_management.third_party_repos.*",
        "post_install.files.*.destination",
        "post_install.files.*.mode",
        "post_install.files.*.source",
        "post_install.scripts.*",
        "printing.drivers.*",
        "privacy.tor_apps.*",
        "services.disable.*",
        "services.enable.*",
        "system_libs.extra.*",
        "users.accounts.*.groups.*",
    ];

    /// Adds the path of every field in `schema` that holds free text.
    fn text_fields(root: &Value, schema: &Value, path: &str, found: &mut BTreeSet<String>) {
        if let Some(name) = schema["$ref"].as_str() {
            let name = name.rsplit('/').next().unwrap();
            // A secret's name isn't secret.
            if name != "SecretRef" {
                text_fields(root, &root["$defs"][name], path, found);
            }
            return;
        }
        if schema.get("const").is_some() || schema.get("enum").is_some() {
            return;
        }
        for options in ["anyOf", "oneOf"] {
            for option in schema[options].as_array().into_iter().flatten() {
                text_fields(root, option, path, found);
            }
        }
        let kind = &schema["type"];
        if kind == "string"
            || kind
                .as_array()
                .is_some_and(|kinds| kinds.contains(&"string".into()))
        {
            found.insert(path.to_owned());
        }
        let inside = |name: &str| format!("{path}.{name}").trim_start_matches('.').to_owned();
        for (name, field) in schema["properties"].as_object().into_iter().flatten() {
            text_fields(root, field, &inside(name), found);
        }
        // Maps whose keys have rules of their own.
        for (_, field) in schema["patternProperties"]
            .as_object()
            .into_iter()
            .flatten()
        {
            text_fields(root, field, &inside("*"), found);
        }
        for (key, name) in [("items", "*"), ("additionalProperties", "*")] {
            if schema[key].is_object() {
                text_fields(root, &schema[key], &inside(name), found);
            }
        }
    }

    #[test]
    fn every_text_field_is_known_to_be_personal_or_not() {
        let schema = crate::config::schema();
        let mut fields = BTreeSet::new();
        text_fields(&schema, &schema, "", &mut fields);
        let known: BTreeSet<_> = CONFIG
            .iter()
            .map(|(path, _)| (*path).to_owned())
            .chain(NOT_PERSONAL.map(str::to_owned))
            .collect();
        assert_eq!(fields, known);
    }
}
