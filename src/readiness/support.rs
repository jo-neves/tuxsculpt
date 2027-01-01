//! Finds what a config asks for that can't be installed yet, before anything is changed.

use jiff::civil::Date;
use serde_json::Value;

use crate::{
    catalog::{Availability, Catalog, Source, Target},
    config::{
        Config,
        desktop::DesktopEnvironment,
        hardware::NetworkManager,
        security::{AccessControl, Firewall},
        storage::{DiskScheme, Filesystem, HomeEncryption, SwapKind, UnlockMethod},
        system::{Bootloader, DistroName, Firmware, Init, SecureBoot, SnapshotTool},
    },
    detect::Hardware,
    diagnostic::Diagnostic,
    plan::{Action, Manager, Mode, Plan, USE_UPGRADE},
    resolve::{GraphicsDriver, Resolved, resolve},
};

/// The entries whose pinned release can be unpacked.
const RELEASES: [&str; 22] = [
    "apps.catalog.aimp",
    "apps.catalog.deadbeef",
    "apps.catalog.docker-desktop",
    "apps.catalog.helm",
    "apps.catalog.k9s",
    "apps.catalog.kind",
    "apps.catalog.kubectl",
    "apps.catalog.lazydocker",
    "apps.catalog.lazygit",
    "apps.catalog.neovim",
    "apps.catalog.ollama",
    "apps.catalog.yazi",
    "apps.catalog.zellij",
    "boot.loader.limine",
    "desktop.file_managers.sigma-file-manager",
    "fonts.families.cascadia-code-nerd",
    "fonts.families.fira-code-nerd",
    "fonts.families.hack-nerd",
    "fonts.families.jetbrains-mono-nerd",
    "fonts.families.meslo-nerd",
    "fonts.families.nerd-symbols",
    "gaming.proton_ge",
];
/// The config fields that can be installed. Everything inside a field counts too.
const SUPPORTED: [&str; 106] = [
    "apple.broadcom_wifi",
    "apple.experimental",
    "apple.facetime_camera",
    "apple.fan_control",
    "apple.fn_keys",
    "apple.wifi_firmware",
    "distro",
    "kernel.build",
    "kernel.config",
    "kernel.fallback_kernel",
    "kernel.from",
    "kernel.jobs",
    "kernel.patches",
    "kernel.source",
    "kernel.variant",
    "kernel.version",
    "init",
    "system_libs",
    "disk.target",
    "disk.image",
    "disk.scheme",
    "disk.table",
    "disk.filesystem",
    "disk.subvolumes",
    "disk.swap",
    "disk.keep",
    "disk.partitions",
    "disk.raid",
    "dual_boot",
    "encryption.luks",
    "encryption.unlock",
    "encryption.passphrase",
    "encryption.encrypted_swap",
    "disk.lvm",
    "encryption.keyfile",
    "encryption.tpm2_pcrs",
    "encryption.recovery_key",
    "encryption.encrypted_boot",
    "encryption.hibernation",
    "encryption.home",
    "boot.loader",
    "boot.firmware",
    "boot.secure_boot",
    "boot.splash",
    "boot.timeout_seconds",
    "boot.kernel_parameters",
    "locale.language",
    "locale.timezone",
    "locale.console_keymap",
    "locale.keyboard_layouts",
    "locale.input_method",
    "locale.ntp",
    "network",
    "hardware.monitors",
    "hardware.touchpad",
    "hardware.bluetooth",
    "hardware.firmware_updates",
    "hardware.microcode",
    "hardware.power",
    "hardware.fingerprint",
    "hardware.mobile_broadband",
    "hardware.surface",
    "hardware.guest_tools",
    "graphics",
    "audio",
    "desktop",
    "shell",
    "snapshots.boot_entries",
    "snapshots.tool",
    "fonts",
    "themes",
    "dotfiles",
    "package_management.aur_helper",
    "package_management.flatpak",
    "package_management.flathub",
    "package_management.homebrew",
    "package_management.parallel_downloads",
    "package_management.snap",
    "package_management.third_party_repos",
    "users",
    "apps.catalog",
    "apps.custom",
    "apps.git",
    "dev_envs",
    "post_install",
    "printing",
    "privacy.amnesic",
    "privacy.randomize_hostname",
    "privacy.randomize_mac",
    "privacy.tor",
    "privacy.tor_apps",
    "privacy.tor_bridges",
    "security.access_control",
    "security.automatic_updates",
    "security.fail2ban",
    "security.firewall",
    "security.hardened_sysctls",
    "security.ssh",
    "security.usbguard",
    "gaming",
    "gentoo",
    "config_management.ansible",
    "config_management.nix",
    "services.cloud_init",
    "services.enable",
    "services.disable",
];

/// The fields of [`SUPPORTED`] that only work on Arch so far.
const ARCH_ONLY: [&str; 2] = [
    "package_management.aur_helper",
    "package_management.parallel_downloads",
];

/// The fields of [`SUPPORTED`] that don't work on Alpine yet.
const NOT_ON_ALPINE: [&str; 8] = [
    "boot.splash",
    "config_management.nix",
    "hardware.fingerprint",
    "printing",
    "privacy.amnesic",
    "privacy.randomize_hostname",
    "privacy.tor_apps",
    "services.cloud_init",
];

/// The fields of [`SUPPORTED`] that don't work on Gentoo yet.
const NOT_ON_GENTOO: [&str; 11] = [
    "apple.broadcom_wifi",
    "apple.facetime_camera",
    "apple.fan_control",
    "apple.wifi_firmware",
    "config_management.nix",
    "privacy.amnesic",
    "privacy.randomize_hostname",
    "privacy.tor_apps",
    "security.access_control",
    "services.cloud_init",
    "snapshots.tool",
];

/// The desktops that Alpine's own setup tool installs. On Gentoo, Portage finds packages that fit
/// together for them. Nothing says that the others work there.
const KNOWN_DESKTOPS: [DesktopEnvironment; 6] = [
    DesktopEnvironment::Kde,
    DesktopEnvironment::Gnome,
    DesktopEnvironment::Xfce,
    DesktopEnvironment::Lxqt,
    DesktopEnvironment::Mate,
    DesktopEnvironment::Sway,
];

/// The fields of [`SUPPORTED`] that don't work on Debian without systemd yet. Desktops and sound
/// start through systemd's user services.
const NOT_WITHOUT_SYSTEMD: [&str; 16] = [
    "apple.fan_control",
    "apple.wifi_firmware",
    "audio",
    "boot.splash",
    "config_management.nix",
    "desktop",
    "printing",
    "privacy.amnesic",
    "privacy.randomize_hostname",
    "privacy.randomize_mac",
    "privacy.tor",
    "privacy.tor_apps",
    "privacy.tor_bridges",
    "security.automatic_updates",
    "security.fail2ban",
    "services.cloud_init",
];

/// Returns whether everything inside a field can be installed on `distro` with `init`.
fn is_supported_field(path: &str, distro: DistroName, init: Init) -> bool {
    let is_debian_without_systemd = distro == DistroName::Debian && init != Init::Systemd;
    SUPPORTED.contains(&path)
        && (distro == DistroName::Arch || !ARCH_ONLY.contains(&path))
        && (distro != DistroName::Alpine || !NOT_ON_ALPINE.contains(&path))
        && (distro != DistroName::Gentoo || !NOT_ON_GENTOO.contains(&path))
        && (!is_debian_without_systemd || !NOT_WITHOUT_SYSTEMD.contains(&path))
}

/// The code for what can't be installed yet.
pub(crate) const CODE: &str = "not_supported_yet";

/// Returns a problem for everything in `config` that can't be installed yet, for commands that only
/// have its plan. A change is checked where it's planned, because its plan only has the differences.
pub(crate) fn problems(
    plan: &Plan,
    config: &Config,
    hardware: Option<&Hardware>,
    today: Date,
) -> Vec<Diagnostic> {
    let resolved = resolve(config, hardware).filter(|_| plan.mode == Mode::Install);
    resolved.map_or_default(|resolved| unsupported(plan, &resolved, today))
}

/// Returns a problem for everything in the config that can't be installed yet. `today` is the day
/// of the plan.
pub(crate) fn unsupported(plan: &Plan, resolved: &Resolved, today: Date) -> Vec<Diagnostic> {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_value(&resolved.config).expect("a config converts to JSON");
    let mut fields = Vec::new();
    unsupported_fields(
        &json,
        "",
        (resolved.target.distro, resolved.init),
        &mut fields,
    );
    let mut problems: Vec<_> = fields
        .iter()
        .map(|path| not_yet(path, &format!("\"{path}\" can't be installed yet.")))
        .collect();
    problems.extend(unsupported_values(resolved));
    problems.extend(ended_release(resolved, plan.mode, today));
    problems.extend(unsafe_text(resolved));
    problems.extend(
        plan.steps
            .iter()
            .filter(|step| !is_supported(&step.action, &resolved.target))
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

/// Returns where an app of the config is installed from.
pub(crate) fn sources(resolved: &Resolved, app: &str) -> Vec<Source> {
    let entry = Catalog::get().entry(&format!("apps.catalog.{app}"));
    match entry.map(|entry| entry.availability(&resolved.target)) {
        Some(Availability::Available(sources)) => sources,
        // Validation refuses the config before.
        Some(Availability::Unavailable(_)) | None => Vec::new(),
    }
}

/// Where Ubuntu publishes its test kernels. The catalog has the same address.
pub(crate) const MAINLINE: &str = "https://kernel.ubuntu.com/mainline/";

/// Returns whether the release from the project at `homepage` can be installed.
pub(crate) fn is_known_release(homepage: &str) -> bool {
    let pinned = Catalog::get().pinned_from(homepage);
    homepage == MAINLINE || pinned.is_some_and(|(path, _)| RELEASES.contains(&path))
}

fn not_yet(path: &str, message: &str) -> Diagnostic {
    Diagnostic::error(CODE, path, message.to_owned())
        .fix("Remove it from the config, or choose something else. Nothing was changed.")
}

/// Collects the fields that are set and not in [`SUPPORTED`]. Turning something off is always
/// supported.
fn unsupported_fields(
    value: &Value,
    path: &str,
    (distro, init): (DistroName, Init),
    found: &mut Vec<String>,
) {
    if is_supported_field(path, distro, init) {
        return;
    }
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                let path = format!("{path}.{name}");
                unsupported_fields(field, path.trim_start_matches('.'), (distro, init), found);
            }
        }
        Value::Null | Value::Bool(false) => {}
        Value::String(text) if text == "none" => {}
        Value::Array(items) if items.is_empty() => {}
        _ => found.push(path.to_owned()),
    }
}

/// Refuses a release that stopped getting updates. Its packages have moved off the servers that
/// the install downloads from, so it would fail after the disk was erased. `allow_unsupported`
/// doesn't change that.
fn ended_release(resolved: &Resolved, mode: Mode, today: Date) -> Option<Diagnostic> {
    let distro = resolved.target.distro;
    let release = &resolved.target.release;
    let releases = Catalog::get().releases(distro)?;
    let end = releases.ends.get(release)?;
    if *end >= today {
        return None;
    }
    let message = format!(
        "{distro} {release} stopped getting updates on {end}, and its packages are no longer where tuxsculpt downloads them."
    );
    let fix = match mode {
        Mode::Install => "Use a release that still gets updates. Nothing was changed.",
        Mode::Manage => USE_UPGRADE,
    };
    Some(Diagnostic::error(CODE, "distro.release", message).fix(fix))
}

/// Finds supported fields with a value that isn't.
fn unsupported_values(resolved: &Resolved) -> Vec<Diagnostic> {
    let config = &resolved.config;
    let manager = config.network.as_ref().and_then(|network| network.manager);
    let tools = config.config_management.as_ref();
    let nix = tools.and_then(|tools| tools.nix.as_ref());
    let console_keymap = config
        .locale
        .as_ref()
        .and_then(|locale| locale.console_keymap.as_ref());
    let checks = [
        (
            // Portage compiles NVIDIA's driver for one kernel, and Gentoo's own stays as a fallback.
            resolved.target.distro != DistroName::Gentoo
                || resolved.compiled_kernel().is_none()
                || !resolved.graphics.iter().any(GraphicsDriver::is_nvidia),
            "kernel.build",
            "NVIDIA's driver doesn't work with a kernel compiled from source on Gentoo yet. Use Gentoo's own kernel, or the open-source driver.",
        ),
        (
            !resolved.target.is_musl || !has_new_hash(resolved),
            "users.accounts.password_hash",
            "A system with musl can't check this type of password hash, so nobody could sign in with it. Create one with \"openssl passwd -6\".",
        ),
        (
            !uses_volumes(resolved),
            "disk.partitions",
            "Only partitions can be kept, formatted or deleted so far, not volumes of LVM, RAID or an unlocked disk.",
        ),
        (
            resolved.filesystem != Filesystem::Zfs,
            "disk.filesystem",
            "ZFS can't be installed yet.",
        ),
        (
            // Their console takes its layout from "locale.keyboard_layouts", and has no keymaps.
            !resolved.target.distro.uses_apt() || console_keymap.is_none(),
            "locale.console_keymap",
            "Debian and Ubuntu can't set a console keymap yet. Use \"locale.keyboard_layouts\".",
        ),
        (
            !matches!(manager, Some(NetworkManager::Iwd | NetworkManager::Connman))
                || !resolved.config.privacy.as_ref().is_some_and(|privacy| {
                    privacy.randomize_mac == Some(true) || resolved.tor_level().filters_traffic()
                }),
            "network.manager",
            "Random hardware addresses and Tor for the whole system need NetworkManager or systemd-networkd so far.",
        ),
        (
            // Its Nix is older than what Home Manager's packages need.
            nix.is_none_or(|nix| nix.home_manager != Some(true))
                || resolved.target.distro != DistroName::Debian
                || resolved.target.release != "12",
            "config_management.nix.home_manager",
            "Home Manager can't be set up on Debian 12, because its Nix is too old. Use Debian 13.",
        ),
        (
            tor_apps_start(resolved),
            "privacy.tor_apps",
            "Only apps from packages or Flathub can always use Tor so far, and LibreOffice only on Arch.",
        ),
    ];
    distro_values(resolved)
        .into_iter()
        .chain(loader_values(resolved))
        .chain(snapshot_values(resolved))
        .chain(security_values(resolved))
        .chain(device_values(resolved))
        .chain(encryption_values(resolved))
        .chain(volume_values(resolved))
        .chain(checks)
        .filter(|(is_supported, _, _)| !is_supported)
        .map(|(_, path, message)| not_yet(path, message))
        .collect()
}

/// Finds settings for monitors and touchpads that a desktop doesn't take yet.
fn device_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 2] {
    let config = &resolved.config;
    let devices = config.hardware.as_ref();
    let monitors = devices.and_then(|devices| devices.monitors.as_ref());
    let touchpad = devices.and_then(|devices| devices.touchpad.as_ref());
    let desktop = config.desktop.as_ref();
    let environments = desktop.and_then(|desktop| desktop.environments.as_deref());
    let has = |some: &[DesktopEnvironment]| {
        environments.is_some_and(|all| all.iter().any(|one| some.contains(one)))
    };
    [
        (
            monitors.is_none()
                || !has(&[
                    DesktopEnvironment::Gnome,
                    DesktopEnvironment::Budgie,
                    DesktopEnvironment::Cosmic,
                    DesktopEnvironment::River,
                ]),
            "hardware.monitors",
            "GNOME, Budgie, COSMIC and river can't get their monitors from the config yet. Set them up in the desktop's own settings.",
        ),
        (
            touchpad.is_none() || !has(&[DesktopEnvironment::Cosmic, DesktopEnvironment::River]),
            "hardware.touchpad",
            "COSMIC and river can't get their touchpad settings from the config yet.",
        ),
    ]
}

/// Finds ways to unlock the disk that don't work on this system yet.
fn encryption_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 8] {
    let encryption = resolved.config.encryption.as_ref();
    let methods = encryption.and_then(|encryption| encryption.unlock.as_deref());
    let methods = methods.unwrap_or_default();
    let has = |method| methods.contains(&method);
    let distro = resolved.target.distro;
    let encrypts_boot =
        encryption.is_some_and(|encryption| encryption.encrypted_boot == Some(true));
    let hibernates = encryption.is_some_and(|encryption| encryption.hibernation == Some(true));
    let home = encryption.and_then(|encryption| encryption.home);
    [
        (
            home != Some(HomeEncryption::SystemdHomed),
            "encryption.home",
            "systemd-homed can't be set up during an install, because it only creates users on a running system. Use \"fscrypt\".",
        ),
        (
            home.is_none()
                || matches!(
                    distro,
                    DistroName::Arch | DistroName::Debian | DistroName::Ubuntu
                ),
            "encryption.home",
            "Home folders can only be encrypted on Arch, Debian and Ubuntu so far.",
        ),
        (
            methods.is_empty() || has(UnlockMethod::Passphrase),
            "encryption.unlock",
            "A passphrase has to be one of the ways to unlock the disk so far. Add \"passphrase\".",
        ),
        (
            methods
                .iter()
                .all(|method| *method == UnlockMethod::Passphrase)
                || matches!(distro, DistroName::Arch | DistroName::Fedora),
            "encryption.unlock",
            "Only Arch and Fedora can unlock the disk with something else than a passphrase so far.",
        ),
        (
            !has(UnlockMethod::Tpm2) && !has(UnlockMethod::Fido2) || !resolved.is_image(),
            "encryption.unlock",
            "A disk image can't use a TPM2 chip or a security key, because they belong to 1 computer.",
        ),
        (
            !encrypts_boot || distro == DistroName::Arch && resolved.loader == Bootloader::Grub,
            "encryption.encrypted_boot",
            "Only Arch with GRUB can encrypt /boot so far.",
        ),
        (
            !hibernates
                || matches!(
                    distro,
                    DistroName::Arch | DistroName::Debian | DistroName::Ubuntu | DistroName::Fedora
                ) && resolved.init == Init::Systemd
                    && !resolved.is_image(),
            "encryption.hibernation",
            "Hibernation only works on Arch, Debian, Ubuntu and Fedora with systemd so far, and not in a disk image.",
        ),
        (
            !hibernates || resolved.secure_boot() != Some(SecureBoot::Shim),
            "encryption.hibernation",
            "With \"shim\", Linux refuses to hibernate. Turn off Secure Boot in the firmware settings, and set \"boot.secure_boot\" to \"none\".",
        ),
    ]
}

/// Finds layouts that LVM doesn't work with yet.
fn volume_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 2] {
    let disk = resolved.config.disk.as_ref();
    let has_volumes = disk.is_some_and(|disk| disk.lvm == Some(true));
    let is_simple = disk.is_none_or(|disk| {
        disk.raid.is_none() && disk.kept().is_empty() && disk.scheme != Some(DiskScheme::Manual)
    });
    [
        (
            !has_volumes || is_simple,
            "disk.lvm",
            "LVM doesn't work with \"manual\", RAID or folders to keep yet.",
        ),
        (
            !has_volumes
                || !matches!(
                    resolved.target.distro,
                    DistroName::Alpine | DistroName::Gentoo
                ),
            "disk.lvm",
            "LVM doesn't work on Alpine or Gentoo yet.",
        ),
    ]
}

/// Returns whether the config's own layout has an existing volume, which isn't a partition by itself.
fn uses_volumes(resolved: &Resolved) -> bool {
    let disk = resolved.config.disk.as_ref();
    let partitions = disk.and_then(|disk| disk.partitions.as_ref());
    let mut devices = partitions
        .into_iter()
        .flatten()
        .filter_map(|partition| partition.device.as_ref());
    let disks = resolved.hardware.as_ref().map(|hardware| &hardware.disks);
    let is_volume = |device: &str| {
        let mut known = disks
            .into_iter()
            .flatten()
            .flat_map(|disk| &disk.partitions);
        known.any(|known| known.is_at(device) && !known.inside.is_empty())
    };
    devices.any(|device| is_volume(device.as_str()))
}

/// Returns whether the apps that always use Tor have menu entries or commands to change.
fn tor_apps_start(resolved: &Resolved) -> bool {
    let privacy = resolved.config.privacy.as_ref();
    let mut apps = privacy
        .and_then(|privacy| privacy.tor_apps.as_ref())
        .into_iter()
        .flatten();
    apps.all(|app| {
        // The others' package only installs the parts of it.
        let is_empty = app.as_str() == "libreoffice" && resolved.target.distro != DistroName::Arch;
        let sources = sources(resolved, app.as_str());
        !is_empty
            && !sources.is_empty()
            && sources.iter().all(|source| {
                matches!(
                    source,
                    Source::Package(_) | Source::Aur(_) | Source::Repo { .. } | Source::Flatpak(_)
                )
            })
    })
}

/// Checks the firewall, SSH and access control, like [`distro_values`].
fn security_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 5] {
    let security = resolved.config.security.as_ref();
    let firewall = security.and_then(|security| security.firewall);
    let access_control = security.and_then(|security| security.access_control);
    let ssh = security.and_then(|security| security.ssh.as_ref());
    let has_other_ssh_port = ssh.is_some_and(|ssh| {
        ssh.enable == Some(true) && ssh.port.is_some_and(|port| port.get() != 22)
    });
    [
        (
            // It allows the devices of the computer that runs the installer.
            !(resolved.is_image() && security.is_some_and(|one| one.usbguard == Some(true))),
            "security.usbguard",
            "USBGuard would block the keyboard of a computer that starts from an image.",
        ),
        (
            firewall != Some(Firewall::Ufw)
                || (resolved.init == Init::Systemd && resolved.target.distro != DistroName::Fedora),
            "security.firewall",
            "ufw can only be set up on Arch, Debian, Ubuntu and Gentoo with systemd so far.",
        ),
        (
            match access_control {
                // Debian's and Ubuntu's kernels turn it on, and Arch's needs a kernel parameter.
                Some(AccessControl::Apparmor) => {
                    resolved.target.distro.uses_apt() && resolved.init == Init::Systemd
                }
                Some(AccessControl::Selinux) => resolved.target.distro == DistroName::Fedora,
                Some(AccessControl::None) | None => true,
            },
            "security.access_control",
            "Only AppArmor on Debian and Ubuntu with systemd, and SELinux on Fedora can be set up so far.",
        ),
        (
            firewall != Some(Firewall::Firewalld) || !has_other_ssh_port,
            "security.ssh.port",
            "firewalld can't let in another SSH port yet.",
        ),
        (
            // Its SELinux policy only lets the SSH server use port 22.
            resolved.target.distro != DistroName::Fedora || !has_other_ssh_port,
            "security.ssh.port",
            "Fedora can't use another SSH port yet, because SELinux blocks it. Use port 22.",
        ),
    ]
}

/// Checks how snapshots are taken, like [`distro_values`].
fn snapshot_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 3] {
    let config = &resolved.config;
    let snapshots = config.snapshots.as_ref();
    let has_snapshots = snapshots
        .and_then(|snapshots| snapshots.tool)
        .is_some_and(|tool| tool != SnapshotTool::None);
    let swap = config.disk.as_ref().and_then(|disk| disk.swap.as_ref());
    let swap = swap.and_then(|swap| swap.kind);
    [
        (
            // btrfs can't take a snapshot of a subvolume with a swap file that's in use.
            !has_snapshots
                || resolved.filesystem != Filesystem::Btrfs
                || swap != Some(SwapKind::File),
            "disk.swap",
            "Snapshots on btrfs can't work next to a swap file yet. Use a swap partition or zram.",
        ),
        (
            !has_snapshots || resolved.init == Init::Systemd,
            "snapshots.tool",
            "Snapshots need systemd so far.",
        ),
        (
            snapshots.is_none_or(|snapshots| snapshots.boot_entries != Some(true))
                || (resolved.loader == Bootloader::Grub
                    && resolved.filesystem == Filesystem::Btrfs
                    && snapshots.and_then(|snapshots| snapshots.tool)
                        == Some(SnapshotTool::Snapper)),
            "snapshots.boot_entries",
            "Only GRUB can list snapshots so far, and only Snapper's on btrfs.",
        ),
    ]
}

/// Checks the bootloader, like [`distro_values`].
fn loader_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 13] {
    let distro = resolved.target.distro;
    let is_gentoo = distro == DistroName::Gentoo;
    let signs = resolved.secure_boot() == Some(SecureBoot::Sbctl);
    let disk = resolved.config.disk.as_ref();
    let shares_disk = disk.is_some_and(|disk| disk.scheme == Some(DiskScheme::DualBoot));
    [
        (
            !is_gentoo || resolved.loader != Bootloader::Limine,
            "boot.loader",
            "Limine can't be installed on Gentoo yet. Use GRUB.",
        ),
        (
            !is_gentoo
                || resolved.loader != Bootloader::SystemdBoot
                || resolved.init == Init::Systemd,
            "boot.loader",
            "systemd-boot needs systemd on Gentoo so far. Use GRUB.",
        ),
        (
            !signs || distro == DistroName::Arch && !resolved.is_image(),
            "boot.secure_boot",
            "Your own Secure Boot keys only work on Arch so far, and not in a disk image. Use \"shim\" with Debian, Ubuntu or Fedora.",
        ),
        (
            !signs || !matches!(resolved.loader, Bootloader::Grub | Bootloader::Limine),
            "boot.secure_boot",
            "Your own Secure Boot keys only work with systemd-boot, rEFInd and EFI stub so far.",
        ),
        (
            resolved.loader != Bootloader::EfiStub
                || matches!(distro, DistroName::Arch | DistroName::Alpine),
            "boot.loader",
            "The firmware can only start the kernels of Arch and Alpine by itself so far, because others get a new name with each update. Use GRUB.",
        ),
        (
            resolved.loader != Bootloader::EfiStub || !resolved.is_image(),
            "boot.loader",
            "An image needs a bootloader, because each computer's firmware keeps its own entries. Use GRUB.",
        ),
        (
            // The kernels get a partition of their own there, and the firmware looks on the EFI one.
            resolved.loader != Bootloader::EfiStub || !shares_disk,
            "boot.loader",
            "EFI stub doesn't work next to another system yet, because its EFI partition is too small for kernels. Use GRUB.",
        ),
        (
            resolved.loader != Bootloader::EfiStub || !resolved.is_t2(),
            "boot.loader",
            "A Mac with a T2 chip needs a bootloader, because it can crash when Linux changes its firmware's entries. Use GRUB.",
        ),
        (
            resolved.loader != Bootloader::Refind
                || !matches!(distro, DistroName::Alpine | DistroName::Gentoo),
            "boot.loader",
            "rEFInd can't be installed on Alpine or Gentoo yet. Use GRUB.",
        ),
        (
            resolved.loader != Bootloader::Refind
                || resolved.init == Init::Systemd
                || !resolved.uses_kernel_install(),
            "boot.loader",
            "rEFInd needs systemd on Debian so far. Use GRUB.",
        ),
        (
            // They don't package Limine, and its release has no program that writes it to a disk.
            resolved.loader != Bootloader::Limine
                || resolved.target.firmware == Firmware::Uefi
                || !resolved.uses_kernel_install(),
            "boot.loader",
            "Limine can only be installed on BIOS computers with Arch or Alpine so far. Use GRUB.",
        ),
        (
            // systemd's kernel-install writes its menu.
            resolved.loader != Bootloader::Limine
                || resolved.init == Init::Systemd
                || !resolved.uses_kernel_install(),
            "boot.loader",
            "Limine needs systemd on Debian so far. Use GRUB.",
        ),
        (
            // Their package runs `bootctl install`, which would add the image to the firmware of
            // the computer that builds it, and can crash a T2 chip.
            !((resolved.is_image() || resolved.is_t2())
                && resolved.loader == Bootloader::SystemdBoot
                && resolved.target.distro.uses_apt()),
            "boot.loader",
            "With Debian or Ubuntu, systemd-boot can't be installed on a disk image or a Mac with a T2 chip yet. Use GRUB.",
        ),
    ]
}

/// Checks the init system, and what depends on it or on the distro. Returns whether each value is
/// supported, its field, and what to say when it isn't.
fn distro_values(resolved: &Resolved) -> [(bool, &'static str, &'static str); 5] {
    let distro = resolved.target.distro;
    let swap = resolved
        .config
        .disk
        .as_ref()
        .and_then(|disk| disk.swap.as_ref());
    let has_zram = swap.is_some_and(|swap| swap.kind == Some(SwapKind::Zram));
    let is_debian_without_systemd = distro == DistroName::Debian && resolved.init != Init::Systemd;
    let desktop = resolved.config.desktop.as_ref();
    let environments = desktop.and_then(|desktop| desktop.environments.as_deref());
    let environments = environments.unwrap_or_default();
    let has_known_desktops = environments
        .iter()
        .all(|environment| KNOWN_DESKTOPS.contains(environment));
    let is_gentoo = distro == DistroName::Gentoo;
    [
        (
            distro != DistroName::Alpine || has_known_desktops,
            "desktop.environments",
            "Only KDE, GNOME, Xfce, LXQt, MATE and Sway can be installed on Alpine so far.",
        ),
        (
            !is_gentoo || has_known_desktops,
            "desktop.environments",
            "Only KDE, GNOME, Xfce, LXQt, MATE and Sway can be installed on Gentoo so far.",
        ),
        (
            !is_gentoo
                || environments.is_empty()
                || !(resolved.target.is_musl || resolved.is_hardened()),
            "desktop.environments",
            "Gentoo has no desktop profile for musl or hardened systems.",
        ),
        (
            is_supported_init(distro, resolved.init),
            "init",
            "Only systemd, OpenRC on Alpine, Debian and Gentoo, and runit on Debian can be installed so far.",
        ),
        (
            !(is_debian_without_systemd && has_zram),
            "disk.swap.type",
            "zram needs systemd on Debian so far. Use \"file\" or \"partition\".",
        ),
    ]
}

/// Returns whether an init system can be installed on `distro` so far.
fn is_supported_init(distro: DistroName, init: Init) -> bool {
    match distro {
        DistroName::Alpine => init == Init::Openrc,
        DistroName::Gentoo => matches!(init, Init::Openrc | Init::Systemd),
        DistroName::Debian => matches!(init, Init::Systemd | Init::Openrc | Init::Runit),
        DistroName::Arch | DistroName::Ubuntu | DistroName::Fedora => init == Init::Systemd,
    }
}

/// Returns whether a user has a password hash that musl can't check, because it only knows the
/// older types.
fn has_new_hash(resolved: &Resolved) -> bool {
    let users = resolved.config.users.as_ref();
    let accounts = users.and_then(|users| users.accounts.as_ref());
    accounts
        .into_iter()
        .flatten()
        .filter_map(|account| account.password_hash.as_ref())
        .any(|hash| {
            ["$y$", "$gy$", "$7$"]
                .iter()
                .any(|kind| hash.as_str().starts_with(kind))
        })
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
            "locale.keyboard_layouts",
            "_-",
            locale
                .and_then(|locale| locale.keyboard_layouts.clone())
                .unwrap_or_default(),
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

/// Returns whether `apply` can run a step on `target` so far.
fn is_supported(action: &Action, target: &Target) -> bool {
    match action {
        Action::InstallPackages { manager, .. } => !matches!(manager, Manager::Nix),
        Action::RemovePackages { manager, .. } => !matches!(manager, Manager::Aur | Manager::Nix),
        // Each repo is added with its own distro's tools, and a config may allow any of them.
        Action::AddRepo { repo, .. } => {
            let from_sources = Catalog::get()
                .repo(repo)
                .is_some_and(|repo| !repo.sources(target).is_empty());
            from_sources
                || matches!(
                    (target.distro, repo.as_str()),
                    (_, "flathub")
                        | (DistroName::Arch, "multilib")
                        | (DistroName::Debian | DistroName::Ubuntu, "i386")
                        | (
                            DistroName::Debian,
                            "debian-contrib"
                                | "debian-non-free"
                                | "debian-non-free-firmware"
                                | "debian-backports",
                        )
                        | (DistroName::Fedora, "rpmfusion")
                )
        }
        // LunarVim needs its own installer.
        Action::CloneRepository { url, .. } => !url.ends_with("/LunarVim"),
        Action::Configure { section, .. } => {
            matches!(
                section.as_str(),
                "apple"
                    | "apps.catalog"
                    | "apps.git"
                    | "audio"
                    | "boot"
                    | "config_management"
                    | "desktop"
                    | "disk.swap"
                    | "dual_boot"
                    | "fonts"
                    | "gentoo"
                    | "graphics"
                    | "hardware"
                    | "locale"
                    | "locale.input_method"
                    | "network"
                    | "network.default"
                    | "package_management"
                    | "printing"
                    | "privacy"
                    | "security"
                    | "shell"
                    | "snapshots"
                    | "themes"
            )
        }
        Action::Check
        | Action::CreateImage { .. }
        | Action::FinishImage { .. }
        | Action::Shrink { .. }
        | Action::Partition { .. }
        | Action::Encrypt { .. }
        | Action::CreateVolumes { .. }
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
        | Action::ApplyDotfiles { .. }
        | Action::UpdateSystem
        | Action::PrepareUpgrade { .. }
        | Action::UpgradeSystem { .. }
        | Action::Restart
        | Action::CancelUpgrade
        | Action::BuildKernel { .. }
        | Action::RunInstaller { .. }
        | Action::InstallTool { .. }
        | Action::InstallWithMise { .. }
        | Action::Raid { .. }
        | Action::TakeSnapshot
        | Action::BackUpBoot
        | Action::RestoreSnapshot { .. }
        | Action::RestoreFiles { .. }
        | Action::RemoveOldSettings
        | Action::WriteState
        | Action::Unmount => true,
        Action::InstallRelease { url, .. } => is_known_release(url),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        config::{
            layers::{preset, preset_names},
            system::Firmware,
        },
        exec::testing::{TODAY, dual_boot, plan_for, resolved, windows_computer},
    };

    fn paths(changes: &Value) -> Vec<String> {
        unsupported(&plan_for(changes), &resolved(changes), TODAY)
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
            (
                json!({ "distro": { "name": "alpine" }, "init": "runit" }),
                "init",
            ),
            (
                json!({ "distro": { "name": "alpine" }, "disk": { "lvm": true } }),
                "disk.lvm",
            ),
            (
                json!({ "encryption": { "luks": true, "unlock": ["tpm2"] } }),
                "encryption.unlock",
            ),
            (
                json!({ "encryption": { "luks": true, "home": "systemd-homed" } }),
                "encryption.home",
            ),
            (
                json!({ "distro": { "name": "debian" }, "init": "openrc", "apple": { "fan_control": true } }),
                "apple.fan_control",
            ),
            (
                json!({ "distro": { "name": "alpine" }, "boot": { "splash": true } }),
                "boot.splash",
            ),
            (
                json!({ "distro": { "name": "fedora" }, "boot": { "loader": "efi-stub" } }),
                "boot.loader",
            ),
            (
                json!({
                    "boot": { "loader": "efi-stub" },
                    "disk": { "scheme": "dual-boot" },
                    "dual_boot": { "system": "windows", "linux_size": "100G" },
                }),
                "boot.loader",
            ),
            (
                json!({ "boot": { "loader": "grub", "secure_boot": "sbctl" } }),
                "boot.secure_boot",
            ),
            // Their package writes to the memory of the T2 chip.
            (
                json!({
                    "distro": { "name": "debian" },
                    "boot": { "loader": "systemd-boot" },
                    "kernel": { "source": "t2linux" },
                    "package_management": { "third_party_repos": ["t2linux"] },
                }),
                "boot.loader",
            ),
            (
                json!({ "disk": { "target": "image", "image": { "path": "a.img", "size": "20G" } }, "security": { "usbguard": true } }),
                "security.usbguard",
            ),
            (
                json!({ "distro": { "name": "fedora" }, "security": { "firewall": "ufw" } }),
                "security.firewall",
            ),
            (
                json!({ "security": { "access_control": "apparmor" } }),
                "security.access_control",
            ),
            (
                json!({ "distro": { "name": "alpine" }, "printing": { "cups": true } }),
                "printing.cups",
            ),
            (
                json!({ "distro": { "name": "alpine" }, "config_management": { "nix": { "install": true } } }),
                "config_management.nix",
            ),
            (
                json!({ "network": { "manager": "connman" }, "privacy": { "randomize_mac": true } }),
                "network.manager",
            ),
            (
                json!({ "distro": { "name": "alpine" }, "hardware": { "fingerprint": true } }),
                "hardware.fingerprint",
            ),
            (
                json!({
                    "desktop": { "environments": ["gnome"] },
                    "hardware": { "monitors": [{ "name": "DP-1" }] },
                }),
                "hardware.monitors",
            ),
            (
                json!({ "locale": { "keyboard_layouts": ["us\"\nexec"] } }),
                "locale.keyboard_layouts",
            ),
        ] {
            let found = paths(&changes);
            assert!(
                found.iter().any(|found| found.starts_with(path)),
                "{path}: {found:?}"
            );
        }
    }

    #[test]
    fn a_desktop_is_supported() {
        let desktop = json!({
            "locale": { "keyboard_layouts": ["pt", "us"] },
            "graphics": {
                "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }],
                "hybrid": "offload",
                "lib32": true,
                "video_acceleration": true,
            },
            "audio": { "server": "pipewire", "pro_audio": true },
            "hardware": { "bluetooth": true, "power": "tlp" },
            "desktop": { "environments": ["kde", "hyprland"], "display_manager": "sddm" },
            "shell": { "profile": "modern-zsh", "desktop_shell": "eww" },
            "fonts": { "families": ["noto"], "rendering": { "hinting": "slight" } },
            "themes": { "theme": "catppuccin", "flavor": "mocha" },
            "dotfiles": { "repo": "https://example.com/dots", "user": "ana" },
            "package_management": { "aur_helper": "paru", "flathub": true, "parallel_downloads": 8 },
            "apps": { "catalog": ["lazyvim"], "custom": { "aur": ["yay-bin"], "flatpak": ["org.example.App"] } },
        });
        assert_eq!(paths(&desktop), [""; 0]);
    }

    #[test]
    fn privacy_is_supported_where_systemd_is() {
        let all = |distro: &str| {
            json!({
                "distro": { "name": distro },
                "network": { "manager": "networkmanager" },
                "disk": { "swap": { "type": "partition" } },
                "apps": { "catalog": ["mpv"] },
                "privacy": {
                    "tor": "tor-apps",
                    "tor_apps": ["mpv"],
                    "tor_bridges": { "transport": "obfs4", "lines": ["obfs4 192.0.2.1:443 AB"] },
                    "randomize_mac": true,
                    "randomize_hostname": true,
                    "amnesic": { "home": "session-user", "swap": "random-key", "volatile_journal": true },
                },
            })
        };
        for distro in ["arch", "debian", "ubuntu", "fedora"] {
            assert_eq!(paths(&all(distro)), [""; 0], "{distro}");
        }
        let mut alpine = all("alpine");
        assert_eq!(
            paths(&alpine),
            [
                "privacy.amnesic.home",
                "privacy.amnesic.swap",
                "privacy.amnesic.volatile_journal",
                "privacy.randomize_hostname",
                "privacy.tor_apps",
            ]
        );
        alpine["privacy"] = json!({ "tor": "tor-system", "randomize_mac": true });
        assert_eq!(paths(&alpine), [""; 0]);
        let runit = json!({ "distro": { "name": "debian" }, "init": "runit", "privacy": { "tor": "tor-available" } });
        assert_eq!(paths(&runit), ["privacy.tor"]);
    }

    #[test]
    fn only_apps_with_menu_entries_or_commands_can_use_tor() {
        let config = |app: &str| json!({ "distro": { "name": "debian" }, "apps": { "catalog": [app] }, "privacy": { "tor": "tor-apps", "tor_apps": [app] } });
        assert_eq!(paths(&config("obsidian")), [""; 0]);
        // Debian's package only installs others.
        assert_eq!(paths(&config("libreoffice")), ["privacy.tor_apps"]);
        assert!(paths(&config("claude-code")).contains(&"privacy.tor_apps".to_owned()));
    }

    #[test]
    fn home_manager_needs_a_newer_nix_than_debian_12_has() {
        let config = |release: &str| {
            json!({
                "distro": { "name": "debian", "release": release },
                "config_management": { "nix": { "install": true, "home_manager": true } },
            })
        };
        assert_eq!(paths(&config("12")), ["config_management.nix.home_manager"]);
        assert_eq!(paths(&config("13")), [""; 0]);
    }

    #[test]
    fn every_preset_can_be_installed() {
        for name in preset_names() {
            let mut preset: Value = serde_json::from_str(preset(name).unwrap()).unwrap();
            if preset.get("gentoo").is_some() {
                // Only the user can accept them.
                preset["gentoo"]["accept_licenses"] = json!(["@BINARY-REDISTRIBUTABLE"]);
            }
            assert_eq!(paths(&preset), [""; 0], "{name}");
        }
    }

    #[test]
    fn games_can_be_installed_on_every_distro_with_steam() {
        let games: Value = serde_json::from_str(preset("gaming").unwrap()).unwrap();
        for distro in ["arch", "debian", "ubuntu", "fedora"] {
            let mut config = games.clone();
            config["distro"] = json!({ "name": distro });
            config["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
            if distro != "fedora" {
                config["package_management"] = json!({});
            }
            assert_eq!(paths(&config), [""; 0], "{distro}");
        }
    }

    #[test]
    fn every_app_can_be_installed_where_the_catalog_has_it() {
        // It has an installer of its own.
        const NOWHERE: &str = "lunarvim";
        let mut refused = Vec::new();
        for distro in DistroName::ALL {
            let name = distro.to_string().to_lowercase();
            for (app, entry) in Catalog::get().children("apps.catalog") {
                let is_refused = app == NOWHERE;
                if is_refused || !entry.distros().contains(&distro) {
                    continue;
                }
                let mut config = json!({
                    "distro": { "name": name },
                    "apps": { "catalog": [app] },
                });
                if distro == DistroName::Fedora {
                    config["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
                }
                if distro == DistroName::Gentoo {
                    let mut licenses = entry.licenses.clone();
                    licenses.push("@BINARY-REDISTRIBUTABLE".to_owned());
                    config["gentoo"] = json!({
                        "accept_licenses": licenses,
                        "testing_packages": entry.testing,
                    });
                }
                for problem in unsupported(&plan_for(&config), &resolved(&config), TODAY) {
                    refused.push(format!("{app} on {name}: {}", problem.message));
                }
            }
        }
        assert_eq!(refused, [""; 0]);
    }

    #[test]
    fn every_font_can_be_installed_where_the_catalog_has_it() {
        for distro in DistroName::ALL {
            let name = distro.to_string().to_lowercase();
            let fonts = Catalog::get().children("fonts.families");
            let fonts = fonts.filter(|(_, entry)| entry.distros().contains(&distro));
            let fonts: Vec<_> = fonts.map(|(id, _)| id).collect();
            let config = json!({
                "distro": { "name": name },
                "fonts": { "families": fonts, "monospace": "fira-code-nerd" },
                "gentoo": (distro == DistroName::Gentoo)
                    .then(|| json!({ "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] })),
            });
            assert_eq!(paths(&config), [""; 0], "{name}");
        }
    }

    #[test]
    fn packages_from_elsewhere_are_supported_when_something_installs_them() {
        for manager in ["snap", "homebrew"] {
            let changes = json!({ "apps": { "custom": { manager: ["x"] } } });
            assert_eq!(paths(&changes), [""; 0], "{manager}");
        }
        let changes = json!({ "apps": { "catalog": ["lunarvim"] } });
        assert_ne!(paths(&changes), [""; 0]);
    }

    #[test]
    fn hardening_is_supported_on_every_distro() {
        let security = json!({ "fail2ban": true, "usbguard": true, "hardened_sysctls": true });
        for distro in DistroName::ALL {
            let name = distro.to_string().to_lowercase();
            let mut changes = json!({ "distro": { "name": name }, "security": security });
            if distro == DistroName::Gentoo {
                changes["gentoo"] = json!({ "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] });
            }
            assert_eq!(paths(&changes), [""; 0], "{name}");
        }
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

    #[test]
    fn a_debian_ubuntu_or_fedora_server_is_supported() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let server = json!({
                "distro": { "name": distro },
                "disk": { "filesystem": "btrfs", "swap": { "type": "zram" } },
                "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
                "boot": { "loader": "grub" },
                "locale": { "language": "en_US", "timezone": "UTC", "keyboard_layouts": ["pt"] },
                "network": { "hostname": "web-1", "manager": "systemd-networkd" },
                "security": { "firewall": "nftables", "ssh": { "enable": true } },
                "hardware": { "microcode": true },
                "apps": { "catalog": ["neovim"] },
            });
            assert_eq!(paths(&server), [""; 0], "{distro}");
        }
    }

    #[test]
    fn another_ssh_port_is_refused_where_it_would_be_blocked() {
        let with = |distro: &str, firewall: &str, port: u16| {
            paths(&json!({
                "distro": { "name": distro },
                "security": { "firewall": firewall, "ssh": { "enable": true, "port": port } },
            }))
        };
        for (distro, firewall) in [("fedora", "nftables"), ("arch", "firewalld")] {
            assert_eq!(
                with(distro, firewall, 2222),
                ["security.ssh.port"],
                "{distro}"
            );
            assert_eq!(with(distro, firewall, 22), [""; 0], "{distro}");
        }
        assert_eq!(with("debian", "nftables", 2222), [""; 0]);
    }

    #[test]
    fn an_ended_release_is_refused_even_when_allowed() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let release = match distro {
                "debian" => "11",
                "ubuntu" => "25.10",
                _ => "43",
            };
            let changes = json!({ "distro": {
                "name": distro, "release": release, "allow_unsupported": true,
            } });
            assert_eq!(paths(&changes), ["distro.release"], "{distro}");
        }
        let current = json!({ "distro": { "name": "ubuntu", "release": "26.04" } });
        assert_eq!(paths(&current), [""; 0]);
    }

    #[test]
    fn limine_is_supported_where_its_files_are_known() {
        let with = |distro: &str, firmware: &str| {
            paths(&json!({
                "distro": { "name": distro },
                "boot": { "loader": "limine", "firmware": firmware },
            }))
        };
        for distro in ["arch", "alpine", "debian", "ubuntu", "fedora"] {
            assert_eq!(with(distro, "uefi"), [""; 0], "{distro}");
        }
        for distro in ["arch", "alpine"] {
            assert_eq!(with(distro, "bios"), [""; 0], "{distro}");
        }
        // The release has no program that installs it on a BIOS computer's disk.
        for distro in ["debian", "ubuntu", "fedora"] {
            assert_eq!(with(distro, "bios"), ["boot.loader"], "{distro}");
        }
        // Its menu is written by kernel-install, which is part of systemd.
        let openrc = json!({
            "distro": { "name": "debian" }, "init": "openrc", "boot": { "loader": "limine" },
        });
        assert!(paths(&openrc).contains(&"boot.loader".to_owned()));
    }

    #[test]
    fn windows_can_be_kept_next_to_every_distro() {
        for distro in ["arch", "alpine", "debian", "ubuntu", "fedora"] {
            let hardware = windows_computer(Firmware::Uefi);
            let changes =
                json!({ "distro": { "name": distro }, "dual_boot": { "clock": "local" } });
            let (resolved, plan) = dual_boot(&changes, &hardware);
            let found = unsupported(&plan, &resolved, TODAY);
            assert!(found.is_empty(), "{distro}: {found:#?}");
        }
    }

    #[test]
    fn an_unsupported_bootloader_is_refused_once() {
        let changes = json!({
            "distro": { "name": "debian" },
            "boot": { "loader": "limine", "firmware": "bios" },
        });
        let found = paths(&changes);
        let refusals = found.iter().filter(|path| *path == "boot.loader").count();
        assert_eq!(refusals, 1, "{found:?}");
    }

    #[test]
    fn open_graphics_drivers_are_supported_on_every_distro() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let changes = json!({
                "distro": { "name": distro },
                "graphics": {
                    "gpus": [
                        { "match": "amd", "driver": "mesa" },
                        { "match": "nvidia", "driver": "nouveau" },
                    ],
                    "video_acceleration": true,
                    "compute": ["opencl"],
                },
            });
            assert_eq!(paths(&changes), [""; 0], "{distro}");
        }
    }

    #[test]
    fn debian_ubuntu_and_fedora_get_32_bit_graphics_libraries() {
        for (distro, package) in [
            ("debian", "mesa-vulkan-drivers:i386"),
            ("ubuntu", "mesa-vulkan-drivers:i386"),
            ("fedora", "mesa-vulkan-drivers.i686"),
        ] {
            let changes = json!({
                "distro": { "name": distro },
                "graphics": { "gpus": [{ "match": "amd", "driver": "mesa" }], "lib32": true },
            });
            assert_eq!(paths(&changes), [""; 0], "{distro}");
            let steps = format!("{:?}", plan_for(&changes).steps);
            assert!(steps.contains(package), "{distro}: {steps}");
        }
    }

    fn steps_of(changes: &Value) -> String {
        format!("{:?}", plan_for(changes).steps)
    }

    #[test]
    fn nvidia_drivers_come_from_each_distros_own_sources() {
        let driver = |distro: &str, driver: &str| {
            let mut changes = json!({
                "distro": { "name": distro },
                "graphics": {
                    "gpus": [{ "match": "nvidia", "driver": driver }],
                    "video_acceleration": true,
                    "lib32": true,
                },
            });
            if distro == "fedora" {
                changes["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
            }
            changes
        };
        for (distro, driver_name, wanted) in [
            // Prebuilt for Ubuntu's kernel, so nothing is compiled.
            (
                "ubuntu",
                "nvidia-open",
                "linux-modules-nvidia-580-open-generic",
            ),
            ("ubuntu", "nvidia-open", "libnvidia-gl-580:i386"),
            (
                "ubuntu",
                "nvidia-proprietary",
                "linux-modules-nvidia-580-generic",
            ),
            ("debian", "nvidia-proprietary", "nvidia-kernel-dkms"),
            ("debian", "nvidia-proprietary", "nvidia-driver-libs:i386"),
            ("fedora", "nvidia-open", "akmod-nvidia"),
            ("fedora", "nvidia-open", "xorg-x11-drv-nvidia-libs.i686"),
            ("fedora", "nvidia-proprietary", "akmod-nvidia-580xx"),
        ] {
            let changes = driver(distro, driver_name);
            assert_eq!(paths(&changes), [""; 0], "{distro} {driver_name}");
            let steps = steps_of(&changes);
            assert!(
                steps.contains(wanted),
                "{distro} {driver_name} {wanted}: {steps}"
            );
        }
    }

    #[test]
    fn rpm_fusion_is_added_for_nvidia_on_fedora() {
        let changes = json!({
            "distro": { "name": "fedora" },
            "package_management": { "third_party_repos": ["rpmfusion"] },
            "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] },
        });
        assert!(steps_of(&changes).contains("rpmfusion"));
    }

    #[test]
    fn a_repo_of_another_distro_is_refused_before_anything_changes() {
        let changes = json!({
            "distro": { "name": "debian" },
            "package_management": { "third_party_repos": ["rpmfusion"] },
        });
        let problems = unsupported(&plan_for(&changes), &resolved(&changes), TODAY);
        let messages: Vec<_> = problems.iter().map(|problem| &problem.message).collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("RPM Fusion")),
            "{messages:?}"
        );
    }

    #[test]
    fn gpu_computing_comes_from_each_distros_own_packages() {
        for (distro, gpu, platform, wanted) in [
            ("debian", "amd", "rocm", "libamdhip64-5"),
            ("ubuntu", "amd", "rocm", "libamdhip64-7"),
            ("fedora", "amd", "rocm", "rocm-hip"),
            ("ubuntu", "intel", "oneapi", "libze-intel-gpu1"),
            ("fedora", "intel", "oneapi", "intel-compute-runtime"),
            ("debian", "nvidia", "cuda", "nvidia-cuda-toolkit"),
            ("ubuntu", "nvidia", "cuda", "nvidia-cuda-toolkit"),
        ] {
            let driver = match gpu {
                "nvidia" => "nvidia-proprietary",
                _ => "mesa",
            };
            let changes = json!({
                "distro": { "name": distro },
                "graphics": {
                    "gpus": [{ "match": gpu, "driver": driver }],
                    "compute": [platform],
                },
            });
            assert_eq!(paths(&changes), [""; 0], "{distro} {platform}");
            let steps = steps_of(&changes);
            assert!(steps.contains(wanted), "{distro} {platform}: {steps}");
        }
    }

    #[test]
    fn rocm_on_older_releases_has_no_opencl_of_its_own() {
        for (distro, release) in [("debian", "12"), ("ubuntu", "24.04")] {
            let changes = json!({
                "distro": { "name": distro, "release": release },
                "graphics": {
                    "gpus": [{ "match": "amd", "driver": "mesa" }],
                    "compute": ["rocm"],
                },
            });
            assert_eq!(paths(&changes), [""; 0], "{distro} {release}");
            let steps = steps_of(&changes);
            assert!(
                steps.contains("libamdhip64-5"),
                "{distro} {release}: {steps}"
            );
            assert!(
                !steps.contains("rocm-opencl-icd"),
                "{distro} {release}: {steps}"
            );
        }
    }

    #[test]
    fn cuda_on_fedora_matches_the_drivers_series() {
        for (driver, wanted, other) in [
            (
                "nvidia-open",
                "\"xorg-x11-drv-nvidia-cuda\"",
                "\"xorg-x11-drv-nvidia-580xx-cuda\"",
            ),
            (
                "nvidia-proprietary",
                "\"xorg-x11-drv-nvidia-580xx-cuda\"",
                "\"xorg-x11-drv-nvidia-cuda\"",
            ),
        ] {
            let changes = json!({
                "distro": { "name": "fedora" },
                "package_management": { "third_party_repos": ["rpmfusion"] },
                "graphics": {
                    "gpus": [{ "match": "nvidia", "driver": driver }],
                    "compute": ["cuda"],
                },
            });
            assert_eq!(paths(&changes), [""; 0], "{driver}");
            let steps = steps_of(&changes);
            assert!(steps.contains(wanted), "{driver}: {steps}");
            assert!(!steps.contains(other), "{driver}: {steps}");
        }
    }

    #[test]
    fn the_cuda_runtime_is_only_added_when_cuda_is_wanted() {
        let changes = json!({
            "distro": { "name": "fedora" },
            "package_management": { "third_party_repos": ["rpmfusion"] },
            "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] },
        });
        assert!(!steps_of(&changes).contains("cuda"));
    }

    #[test]
    fn desktops_install_on_debian_ubuntu_and_fedora() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let desktop = json!({
                "distro": { "name": distro },
                "audio": { "server": "pipewire", "pro_audio": true },
                "desktop": { "environments": ["gnome", "sway"], "display_manager": "greetd" },
                "shell": { "profile": "minimal", "desktop_shell": "waybar" },
                "fonts": { "families": ["noto"], "rendering": { "hinting": "slight" } },
                "themes": { "theme": "nord" },
                "dotfiles": { "repo": "https://example.com/dots", "user": "ana", "method": "stow" },
            });
            assert_eq!(paths(&desktop), [""; 0], "{distro}");
        }
    }

    #[test]
    fn systemd_boot_installs_on_debian_ubuntu_and_fedora() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let changes = json!({
                "distro": { "name": distro },
                "boot": { "loader": "systemd-boot", "timeout_seconds": 3 },
            });
            assert_eq!(paths(&changes), [""; 0], "{distro}");
        }
    }

    #[test]
    fn vendor_apps_install_from_their_repos_on_debian_ubuntu_and_fedora() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let mut apps = vec![
                "docker",
                "docker-compose",
                "chrome",
                "brave",
                "vscode",
                "1password",
            ];
            if distro != "fedora" {
                apps.push("signal");
            }
            let changes = json!({ "distro": { "name": distro }, "apps": { "catalog": apps } });
            assert_eq!(paths(&changes), [""; 0], "{distro}");
            let steps = steps_of(&changes);
            assert!(steps.contains("repo: \"docker\""), "{distro}: {steps}");
        }
    }

    #[test]
    fn kernels_from_other_repos_install_on_debian_ubuntu_and_fedora() {
        for (distro, source, repo) in [
            ("debian", "backports", None),
            ("debian", "xanmod", Some("xanmod")),
            ("ubuntu", "liquorix", Some("liquorix")),
            ("fedora", "kernel-vanilla", Some("kernel-vanilla")),
        ] {
            let mut changes = json!({
                "distro": { "name": distro },
                "kernel": { "source": source },
            });
            if let Some(repo) = repo {
                changes["package_management"] = json!({ "third_party_repos": [repo] });
            }
            assert_eq!(paths(&changes), [""; 0], "{distro} {source}");
        }
        let backports = steps_of(&json!({
            "distro": { "name": "debian" },
            "kernel": { "source": "backports" },
        }));
        assert!(
            backports.contains("\"linux-image-amd64/trixie-backports\""),
            "{backports}"
        );
    }

    #[test]
    fn systemd_boot_on_a_debian_or_ubuntu_image_is_refused() {
        let image = |distro: &str| {
            json!({
                "distro": { "name": distro },
                "boot": { "loader": "systemd-boot" },
                "disk": { "target": "image", "image": { "path": "a.raw", "size": "20G" } },
            })
        };
        assert_eq!(paths(&image("debian")), ["boot.loader"]);
        assert_eq!(paths(&image("ubuntu")), ["boot.loader"]);
        assert_eq!(paths(&image("fedora")), [""; 0]);
    }

    #[test]
    fn what_only_works_on_arch_is_refused_elsewhere() {
        for (changes, path) in [
            (
                json!({ "package_management": { "parallel_downloads": 8 } }),
                "package_management.parallel_downloads",
            ),
            (
                json!({ "locale": { "console_keymap": "pt-latin1" } }),
                "locale.console_keymap",
            ),
        ] {
            let mut changes = changes;
            changes["distro"] = json!({ "name": "debian" });
            let found = paths(&changes);
            assert!(
                found.iter().any(|found| found.starts_with(path)),
                "{path}: {found:?}"
            );
        }
    }

    /// Returns the refused fields of an Alpine config with `changes`.
    fn on_alpine(changes: Value) -> Vec<String> {
        let mut changes = changes;
        changes["distro"] = json!({ "name": "alpine" });
        paths(&changes)
    }

    #[test]
    fn an_alpine_server_is_supported() {
        for swap in ["file", "zram", "partition"] {
            let server = json!({
                "disk": { "filesystem": "btrfs", "swap": { "type": swap } },
                "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
                "locale": { "language": "en_US", "timezone": "UTC", "console_keymap": "pt", "keyboard_layouts": ["pt"], "ntp": true },
                "network": { "hostname": "web-1", "manager": "networkmanager", "dns": ["9.9.9.9"] },
                "security": { "firewall": "nftables", "ssh": { "enable": true, "port": 2222 } },
                "users": { "privilege_tool": "doas" },
                "apps": { "catalog": ["neovim", "docker"], "custom": { "apk": ["htop"] } },
            });
            assert_eq!(on_alpine(server), [""; 0], "{swap}");
        }
    }

    /// Returns the refused fields of a Gentoo config with `changes`.
    fn on_gentoo(changes: Value) -> Vec<String> {
        let mut changes = changes;
        changes["distro"] = json!({ "name": "gentoo" });
        // What's refused for other reasons is tested where it's checked.
        changes["gentoo"]["accept_licenses"] = json!(["@BINARY-REDISTRIBUTABLE", "NVIDIA-2025"]);
        paths(&changes)
    }

    #[test]
    fn a_gentoo_server_is_supported() {
        for (init, loader) in [
            ("openrc", "grub"),
            ("systemd", "grub"),
            ("systemd", "systemd-boot"),
        ] {
            for swap in ["file", "zram", "partition"] {
                let server = json!({
                    "init": init,
                    "boot": { "loader": loader },
                    "disk": { "filesystem": "btrfs", "swap": { "type": swap } },
                    "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
                    "locale": { "language": "en_US", "timezone": "UTC", "console_keymap": "pt-latin1", "keyboard_layouts": ["pt"], "ntp": true },
                    "network": { "hostname": "web-1", "manager": "networkmanager", "dns": ["9.9.9.9"] },
                    "security": { "firewall": "nftables", "ssh": { "enable": true, "port": 2222 } },
                    "users": { "privilege_tool": "doas" },
                    "apps": { "catalog": ["neovim", "docker"], "custom": { "portage": ["sys-process/htop"] } },
                    "gentoo": { "use": ["-X"], "jobs": 4 },
                });
                assert_eq!(on_gentoo(server), [""; 0], "{init} {loader} {swap}");
            }
        }
    }

    #[test]
    fn gentoo_can_have_the_same_desktops_as_alpine() {
        for init in ["openrc", "systemd"] {
            for environment in ["kde", "gnome", "xfce", "lxqt", "mate", "sway"] {
                let desktop = json!({
                    "init": init,
                    "network": { "manager": "networkmanager" },
                    "audio": { "server": "pipewire" },
                    "desktop": { "environments": [environment] },
                    "themes": { "theme": "nord" },
                    "apps": { "catalog": ["neovim"] },
                });
                assert_eq!(on_gentoo(desktop), [""; 0], "{init} {environment}");
            }
        }
    }

    #[test]
    fn what_gentoo_cannot_install_yet_is_refused() {
        for (changes, path) in [
            (
                json!({ "desktop": { "environments": ["i3"] } }),
                "desktop.environments",
            ),
            (
                json!({ "gentoo": { "hardened": true }, "desktop": { "environments": ["sway"] } }),
                "desktop.environments",
            ),
            (
                json!({ "system_libs": { "libc": "musl" }, "desktop": { "environments": ["sway"] } }),
                "desktop.environments",
            ),
            (
                json!({
                    "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] },
                    "kernel": { "build": "source", "version": "7.3.11" },
                }),
                "kernel.build",
            ),
            (
                json!({ "gentoo": { "testing": true }, "boot": { "loader": "limine" } }),
                "boot.loader",
            ),
            (
                json!({ "services": { "cloud_init": true } }),
                "services.cloud_init",
            ),
            (
                json!({ "privacy": { "randomize_hostname": true } }),
                "privacy.randomize_hostname",
            ),
            (
                json!({ "init": "systemd", "disk": { "filesystem": "btrfs" }, "snapshots": { "tool": "snapper" } }),
                "snapshots.tool",
            ),
            (
                json!({ "system_libs": { "libc": "musl" }, "users": { "accounts": [{ "name": "ana", "password_hash": "$y$abcdefgh$0123456789012345678901234567890" }] } }),
                "users.accounts.password_hash",
            ),
        ] {
            let found = on_gentoo(changes);
            assert!(
                found.iter().any(|found| found.starts_with(path)),
                "{path}: {found:?}"
            );
        }
    }

    #[test]
    fn a_debian_server_without_systemd_is_supported() {
        for init in ["openrc", "runit"] {
            for swap in ["file", "partition"] {
                let server = json!({
                    "distro": { "name": "debian" },
                    "init": init,
                    "disk": { "filesystem": "btrfs", "swap": { "type": swap } },
                    "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
                    "locale": { "language": "en_US", "timezone": "UTC", "keyboard_layouts": ["pt"], "ntp": true },
                    "network": { "hostname": "web-1", "manager": "networkmanager" },
                    "security": { "firewall": "nftables", "ssh": { "enable": true } },
                    "apps": { "catalog": ["neovim", "docker"] },
                });
                assert_eq!(paths(&server), [""; 0], "{init} {swap}");
            }
        }
    }

    #[test]
    fn what_debian_cannot_install_without_systemd_is_refused() {
        for init in ["openrc", "runit"] {
            for (changes, path) in [
                (
                    json!({ "desktop": { "environments": ["xfce"] } }),
                    "desktop",
                ),
                (json!({ "audio": { "server": "pipewire" } }), "audio"),
                (
                    json!({ "services": { "cloud_init": true } }),
                    "services.cloud_init",
                ),
                (
                    json!({ "disk": { "swap": { "type": "zram" } } }),
                    "disk.swap.type",
                ),
            ] {
                let mut changes = changes;
                changes["distro"] = json!({ "name": "debian" });
                assert!(
                    !paths(&changes).iter().any(|found| found.starts_with(path)),
                    "{path} works with systemd"
                );
                changes["init"] = json!(init);
                let found = paths(&changes);
                assert!(
                    found.iter().any(|found| found.starts_with(path)),
                    "{init} {path}: {found:?}"
                );
            }
        }
    }

    #[test]
    fn alpine_s_own_desktops_are_supported() {
        for environment in ["kde", "gnome", "xfce", "lxqt", "mate", "sway"] {
            let desktop = json!({
                "network": { "manager": "networkmanager" },
                "graphics": { "video_acceleration": true },
                "audio": { "server": "pipewire", "pro_audio": true },
                "desktop": { "environments": [environment] },
                "shell": { "profile": "modern-zsh", "desktop_shell": "waybar" },
                "fonts": { "families": ["noto"], "rendering": { "hinting": "slight" } },
                "themes": { "theme": "nord" },
                "dotfiles": { "repo": "https://example.com/dots", "user": "ana" },
                "package_management": { "flathub": true },
                "apps": { "catalog": ["neovim", "lazyvim"], "custom": { "flatpak": ["org.example.App"] } },
            });
            assert_eq!(on_alpine(desktop), [""; 0], "{environment}");
        }
    }

    #[test]
    fn what_alpine_cannot_install_yet_is_refused() {
        for (changes, path) in [
            (json!({ "init": "runit" }), "init"),
            (json!({ "init": "s6" }), "init"),
            (
                json!({ "desktop": { "environments": ["kde", "i3"] } }),
                "desktop.environments",
            ),
            (
                json!({ "desktop": { "environments": ["cosmic"] } }),
                "desktop.environments",
            ),
            (
                json!({ "services": { "cloud_init": true } }),
                "services.cloud_init",
            ),
        ] {
            let found = on_alpine(changes);
            assert!(
                found.iter().any(|found| found.starts_with(path)),
                "{path}: {found:?}"
            );
        }
    }

    #[test]
    fn a_password_hash_that_alpine_cannot_check_is_refused() {
        let with = |hash: &str| {
            json!({ "users": { "accounts": [
                { "name": "ana", "admin": true, "password_hash": hash, "password": null },
            ] } })
        };
        let text = "abcdefgh$0123456789012345678901234567890";
        for kind in ["y", "gy", "7"] {
            let changes = with(&format!("${kind}${text}"));
            assert_eq!(on_alpine(changes.clone()), ["users.accounts.password_hash"]);
            // The other distros' C library can.
            assert_eq!(paths(&changes), [""; 0], "{kind}");
        }
        for kind in ["6", "5", "2b"] {
            assert_eq!(on_alpine(with(&format!("${kind}${text}"))), [""; 0]);
        }
    }
}
