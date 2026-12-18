//! Finds what a config asks for that can't be installed yet, before anything is changed.

use serde_json::Value;

use crate::{
    config::{
        hardware::NetworkManager,
        security::Firewall,
        storage::{DiskScheme, Filesystem, UnlockMethod},
        system::{Bootloader, DistroName, Init},
    },
    diagnostic::Diagnostic,
    plan::{Action, Manager, Plan},
    resolve::Resolved,
};

/// The config fields that can be installed. Everything inside a field counts too.
const SUPPORTED: [&str; 39] = [
    "distro",
    "kernel.build",
    "kernel.source",
    "kernel.variant",
    "init",
    "system_libs",
    "disk.target",
    "disk.image",
    "disk.scheme",
    "disk.table",
    "disk.filesystem",
    "disk.subvolumes",
    "disk.swap",
    "encryption.luks",
    "encryption.unlock",
    "encryption.passphrase",
    "encryption.encrypted_swap",
    "boot.loader",
    "boot.firmware",
    "boot.timeout_seconds",
    "boot.kernel_parameters",
    "locale.language",
    "locale.timezone",
    "locale.console_keymap",
    "locale.ntp",
    "network.hostname",
    "network.manager",
    "network.dns",
    "hardware.firmware",
    "hardware.microcode",
    "users",
    "apps.catalog",
    "apps.custom",
    "post_install",
    "security.firewall",
    "security.ssh",
    "services.cloud_init",
    "services.enable",
    "services.disable",
];

/// Returns a problem for everything in the config that can't be installed yet.
pub(super) fn unsupported(plan: &Plan, resolved: &Resolved) -> Vec<Diagnostic> {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_value(&resolved.config).expect("a config converts to JSON");
    let mut fields = Vec::new();
    unsupported_fields(&json, "", &mut fields);
    let mut problems: Vec<_> = fields
        .iter()
        .map(|path| not_yet(path, &format!("\"{path}\" can't be installed yet.")))
        .collect();
    problems.extend(unsupported_values(resolved));
    problems.extend(unsafe_text(resolved));
    problems.extend(
        plan.steps
            .iter()
            .filter(|step| !is_supported(&step.action))
            .map(|step| {
                // The step's description says it best, and it has no field of its own.
                Diagnostic {
                    path: None,
                    ..not_yet(
                        "",
                        &format!("This step can't run yet: {}.", step.description),
                    )
                }
            }),
    );
    problems
}

fn not_yet(path: &str, message: &str) -> Diagnostic {
    Diagnostic::error("not_supported_yet", path, message.to_owned())
        .fix("Remove it from the config, or choose something else. Nothing was changed.")
}

/// Collects the fields that are set and not in [`SUPPORTED`]. Turning something off is always
/// supported.
fn unsupported_fields(value: &Value, path: &str, found: &mut Vec<String>) {
    if SUPPORTED.contains(&path) {
        return;
    }
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                let path = format!("{path}.{name}");
                unsupported_fields(field, path.trim_start_matches('.'), found);
            }
        }
        Value::Null | Value::Bool(false) => {}
        Value::String(text) if text == "none" => {}
        Value::Array(items) if items.is_empty() => {}
        _ => found.push(path.to_owned()),
    }
}

/// Finds supported fields with a value that isn't.
fn unsupported_values(resolved: &Resolved) -> Vec<Diagnostic> {
    let config = &resolved.config;
    let unlock = config
        .encryption
        .as_ref()
        .and_then(|encryption| encryption.unlock.as_ref());
    let manager = config.network.as_ref().and_then(|network| network.manager);
    let security = config.security.as_ref();
    let firewall = security.and_then(|security| security.firewall);
    let ssh_port = security.and_then(|security| security.ssh.as_ref()?.port);
    let scheme = config.disk.as_ref().and_then(|disk| disk.scheme);
    let checks = [
        (
            resolved.target.distro == DistroName::Arch,
            "distro.name",
            "Only Arch can be installed so far.",
        ),
        (
            resolved.init == Init::Systemd,
            "init",
            "Only systemd can be installed so far.",
        ),
        (
            matches!(scheme, None | Some(DiskScheme::Auto)),
            "disk.scheme",
            "Only the \"auto\" layout, which uses the whole disk, can be installed so far.",
        ),
        (
            resolved.filesystem != Filesystem::Zfs,
            "disk.filesystem",
            "ZFS can't be installed yet.",
        ),
        (
            unlock.is_none_or(|methods| {
                methods
                    .iter()
                    .all(|method| *method == UnlockMethod::Passphrase)
            }),
            "encryption.unlock",
            "Only a passphrase can unlock the disk so far.",
        ),
        (
            matches!(resolved.loader, Bootloader::Grub | Bootloader::SystemdBoot),
            "boot.loader",
            "Only GRUB and systemd-boot can be installed so far.",
        ),
        (
            matches!(
                manager,
                None | Some(NetworkManager::Networkmanager | NetworkManager::SystemdNetworkd)
            ),
            "network.manager",
            "Only NetworkManager and systemd-networkd can be set up so far.",
        ),
        (
            firewall != Some(Firewall::Ufw),
            "security.firewall",
            "ufw can't be set up yet.",
        ),
        (
            firewall != Some(Firewall::Firewalld) || ssh_port.is_none(),
            "security.ssh.port",
            "firewalld can't let in another SSH port yet.",
        ),
    ];
    checks
        .into_iter()
        .filter(|(is_supported, _, _)| !is_supported)
        .map(|(_, path, message)| not_yet(path, message))
        .collect()
}

/// Finds text that would mean something else in the file or command it ends up in.
fn unsafe_text(resolved: &Resolved) -> Vec<Diagnostic> {
    let config = &resolved.config;
    let locale = config.locale.as_ref();
    let texts = |text: Option<&String>| text.into_iter().cloned().collect::<Vec<_>>();
    let parameters = config
        .boot
        .as_ref()
        .and_then(|boot| boot.kernel_parameters.clone());
    let subvolumes = config
        .disk
        .as_ref()
        .and_then(|disk| disk.subvolumes.as_ref());
    let subvolumes = || subvolumes.into_iter().flatten();
    let fields = [
        // These files are read by shells.
        (
            "boot.kernel_parameters",
            "_.,:=/@+%-",
            parameters.unwrap_or_default(),
        ),
        (
            "locale.language",
            "_.@-",
            texts(locale.and_then(|locale| locale.language.as_ref())),
        ),
        (
            "locale.console_keymap",
            "_.-",
            texts(locale.and_then(|locale| locale.console_keymap.as_ref())),
        ),
        (
            "locale.timezone",
            "_/+-",
            texts(locale.and_then(|locale| locale.timezone.as_ref())),
        ),
        // These become mount options, also on the kernel's command line, where a space ends them.
        (
            "disk.subvolumes.name",
            "_.@/-",
            subvolumes()
                .map(|subvolume| subvolume.name.clone())
                .collect(),
        ),
        (
            "disk.subvolumes.mount",
            "_.@/ -",
            subvolumes()
                .map(|subvolume| subvolume.mount.as_str().to_owned())
                .collect(),
        ),
    ];
    let is_safe = |text: &str, symbols: &str| {
        !text.is_empty()
            && !text.split('/').any(|part| part == "..")
            && text
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || symbols.contains(character))
    };
    fields
        .into_iter()
        .filter(|(_, symbols, texts)| !texts.iter().all(|text| is_safe(text, symbols)))
        .map(|(path, symbols, _)| {
            not_yet(
                path,
                &format!("\"{path}\" has characters that can't be used."),
            )
            .fix(format!(
                "Use only letters, numbers, and these characters: {symbols}"
            ))
        })
        .collect()
}

fn is_supported(action: &Action) -> bool {
    match action {
        Action::InstallPackages { manager, .. } => *manager == Manager::Native,
        Action::Configure { section, .. } => {
            matches!(
                section.as_str(),
                "locale" | "network" | "security" | "disk.swap"
            )
        }
        Action::Check
        | Action::CreateImage { .. }
        | Action::FinishImage { .. }
        | Action::Partition { .. }
        | Action::Encrypt { .. }
        | Action::Format { .. }
        | Action::Mount
        | Action::Bootstrap { .. }
        | Action::InstallBootloader { .. }
        | Action::CreateUser { .. }
        | Action::JoinGroups { .. }
        | Action::EnableServices { .. }
        | Action::DisableServices { .. }
        | Action::CopyFile { .. }
        | Action::RunScript { .. }
        | Action::WriteState
        | Action::Unmount => true,
        Action::Shrink { .. }
        | Action::Raid { .. }
        | Action::CreateVolumes { .. }
        | Action::AddRepo { .. }
        | Action::RunInstaller { .. }
        | Action::InstallRelease { .. }
        | Action::CloneRepository { .. }
        | Action::BuildKernel { .. }
        | Action::ApplyDotfiles { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{plan_for, resolved};

    fn paths(changes: &Value) -> Vec<String> {
        unsupported(&plan_for(changes), &resolved(changes))
            .into_iter()
            .map(|problem| {
                assert_eq!(problem.code, "not_supported_yet");
                assert!(problem.fix.is_some());
                problem.path.unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn a_server_is_supported() {
        let server = json!({
            "disk": { "filesystem": "btrfs", "subvolumes": [{ "name": "@", "mount": "/" }], "swap": { "type": "partition" } },
            "encryption": { "luks": true, "passphrase": { "secret": "disk" }, "recovery_key": false },
            "boot": { "loader": "systemd-boot", "timeout_seconds": 3, "secure_boot": "none" },
            "locale": { "language": "en_US.UTF-8", "timezone": "UTC", "console_keymap": "us", "ntp": true },
            "network": { "hostname": "web-1", "manager": "systemd-networkd", "dns": ["9.9.9.9"] },
            "security": { "firewall": "nftables", "ssh": { "enable": true, "port": 2222 } },
            "apps": { "catalog": ["neovim"], "custom": { "pacman": ["htop"] } },
            "post_install": { "files": [{ "source": "a", "destination": "/etc/a" }], "scripts": ["b"] },
            "services": { "enable": ["fstrim.timer"] },
        });
        assert_eq!(paths(&server), [""; 0]);
    }

    #[test]
    fn anything_else_is_refused_by_its_field() {
        for (changes, path) in [
            (json!({ "distro": { "name": "debian" } }), "distro.name"),
            (json!({ "disk": { "lvm": true } }), "disk.lvm"),
            (
                json!({ "encryption": { "luks": true, "unlock": ["passphrase", "tpm2"] } }),
                "encryption.unlock",
            ),
            (
                json!({ "encryption": { "luks": true, "recovery_key": true } }),
                "encryption.recovery_key",
            ),
            (json!({ "boot": { "loader": "limine" } }), "boot.loader"),
            (json!({ "boot": { "splash": true } }), "boot.splash"),
            (
                json!({ "security": { "usbguard": true } }),
                "security.usbguard",
            ),
            (
                json!({ "security": { "firewall": "ufw" } }),
                "security.firewall",
            ),
            (
                json!({ "network": { "manager": "connman" } }),
                "network.manager",
            ),
            (
                json!({ "desktop": { "environments": ["kde"] } }),
                "desktop.environments",
            ),
            (json!({ "themes": { "theme": "catppuccin" } }), "themes"),
        ] {
            let found = paths(&changes);
            assert!(
                found.iter().any(|found| found.starts_with(path)),
                "{path}: {found:?}"
            );
        }
    }

    #[test]
    fn packages_from_elsewhere_are_refused() {
        let changes = json!({ "apps": { "custom": { "aur": ["yay-bin"] } } });
        assert_ne!(paths(&changes), [""; 0]);
    }

    #[test]
    fn subvolumes_stay_inside_the_new_system() {
        let with = |name: &str, mount: &str| {
            paths(
                &json!({ "disk": { "filesystem": "btrfs", "subvolumes": [{ "name": name, "mount": mount }] } }),
            )
        };
        for name in ["../x", "a,b", "my home"] {
            assert_eq!(with(name, "/"), ["disk.subvolumes.name"], "{name}");
        }
        assert_eq!(with("@", "/../x"), ["disk.subvolumes.mount"]);
        assert_eq!(with("@", "/my files"), [""; 0]);
    }
}
