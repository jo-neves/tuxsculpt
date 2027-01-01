//! The options of a config by their paths, such as `boot.loader`, and which of them can change on an
//! installed system.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::Config;

/// Options that need a reinstall to change. Includes everything below them.
const FIXED_AFTER_INSTALL: [&str; 7] = [
    "disk",
    "encryption",
    "distro.name",
    "init",
    // It decides whether the swap partition is encrypted.
    "privacy.amnesic.swap",
    "system_libs.libc",
    "gentoo.hardened",
];
/// Options that can change later, but could stop the system from starting.
const RISKY_TO_CHANGE: [&str; 4] = [
    "boot.loader",
    "graphics.policy",
    "graphics.gpus",
    "kernel.build",
];
/// More options that a change can't touch. They follow from the fixed ones, or need other work than
/// `tuxsculpt` can do on a running system.
const ALSO_FIXED: [&str; 5] = [
    "boot.firmware",
    "boot.secure_boot",
    "distro.release",
    "dual_boot.linux_size",
    "dual_boot.system",
];

/// Returns whether an option is one of `parents`, or below one.
pub(crate) fn is_below(path: &str, parents: &[&str]) -> bool {
    parents.iter().any(|parent| {
        path.strip_prefix(parent)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

/// Returns whether only a reinstall can change an option.
pub(crate) fn needs_reinstall(path: &str) -> bool {
    is_below(path, &FIXED_AFTER_INSTALL)
}

/// Returns whether changing an option could stop the system from starting.
pub(crate) fn is_risky(path: &str) -> bool {
    is_below(path, &RISKY_TO_CHANGE)
}

/// Returns whether an option can't change after the install.
pub(crate) fn is_fixed(path: &str) -> bool {
    needs_reinstall(path) || is_below(path, &ALSO_FIXED)
}

impl Config {
    /// Returns every value in the config by its path. Lists count as 1 value, and password hashes are left
    /// out.
    pub(crate) fn options(&self) -> BTreeMap<String, Value> {
        fn collect(value: &Value, path: &str, found: &mut BTreeMap<String, Value>) {
            let Value::Object(fields) = value else {
                found.insert(path.to_owned(), value.clone());
                return;
            };
            for (name, value) in fields {
                let path = format!("{path}.{name}");
                collect(value, path.trim_start_matches('.'), found);
            }
        }
        let mut found = BTreeMap::new();
        collect(&self.without_password_hashes().to_json(), "", &mut found);
        found
    }

    /// Returns the config with what can't change filled in from the installed one.
    pub(crate) fn with_fixed_of(&self, installed: &Self) -> Self {
        let old = installed.to_json();
        let mut merged = Value::Object(Map::new());
        for path in FIXED_AFTER_INSTALL.into_iter().chain(ALSO_FIXED) {
            let names: Vec<_> = path.split('.').collect();
            let value = old.pointer(&format!("/{}", names.join("/")));
            let Some(value) = value.filter(|value| !value.is_null()) else {
                continue;
            };
            let patch = names.iter().rev().fold(value.clone(), |inner, name| {
                Value::Object(Map::from_iter([((*name).to_owned(), inner)]))
            });
            json_patch::merge(&mut merged, &patch);
        }
        json_patch::merge(&mut merged, &self.to_json());
        // Both were valid, and merging only fills in fields that one of them left out.
        serde_json::from_value(merged).unwrap_or_else(|_| self.clone())
    }

    fn to_json(&self) -> Value {
        // A config only holds text, numbers, lists and maps with text keys, which always convert.
        serde_json::to_value(self).expect("a config converts to JSON")
    }

    /// Returns whether the config allows the community repo `id`.
    pub(crate) fn allows_repo(&self, id: &str) -> bool {
        let packages = self.package_management.as_ref();
        let repos = packages.and_then(|packages| packages.third_party_repos.as_ref());
        repos.is_some_and(|repos| repos.iter().any(|repo| repo.as_str() == id))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn config(value: Value) -> Config {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_whole_names_count_as_below() {
        assert!(is_below("disk", &["disk"]) && is_below("disk.target", &["disk"]));
        assert!(!is_below("disks", &["disk"]) && !is_below("disk", &["disk.target"]));
    }

    #[test]
    fn options_that_need_a_reinstall_are_fixed_but_not_the_other_way_around() {
        assert!(needs_reinstall("disk.target") && is_fixed("disk.target"));
        assert!(!needs_reinstall("boot.firmware") && is_fixed("boot.firmware"));
        assert!(!is_fixed("boot.loader") && is_risky("boot.loader"));
    }

    #[test]
    fn password_hashes_are_no_options() {
        let account = json!({ "name": "ana", "password_hash": "$6$abcdefgh$0123456789012345678901234567890" });
        let options = config(json!({ "init": "systemd", "users": { "accounts": [account] } }));
        let options = options.options();
        assert_eq!(options["init"], "systemd");
        assert!(!format!("{options:?}").contains("$6$"));
    }

    #[test]
    fn a_config_only_gets_what_it_leaves_out_and_cannot_change() {
        let installed = json!({
            "disk": { "target": "/dev/sda", "filesystem": "ext4" },
            "network": { "hostname": "old" },
        });
        let chosen = config(json!({ "disk": { "filesystem": "xfs" } }));
        assert_eq!(
            chosen.with_fixed_of(&config(installed)),
            config(json!({ "disk": { "target": "/dev/sda", "filesystem": "xfs" } }))
        );
    }

    #[test]
    fn a_repo_is_only_allowed_by_its_own_name() {
        let config = config(json!({ "package_management": { "third_party_repos": ["docker"] } }));
        assert!(config.allows_repo("docker") && !config.allows_repo("rpmfusion"));
        assert!(!Config::default().allows_repo("docker"));
    }
}
