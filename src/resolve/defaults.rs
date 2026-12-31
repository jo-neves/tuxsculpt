//! What a config gets when it leaves something out.

use super::{CURRENT_NVIDIA_BRANCH, apple};
use crate::{
    catalog::{Catalog, Target},
    config::{
        Config,
        desktop::{Desktop, DesktopEnvironment, DisplayManager, DotfilesMethod},
        hardware::{GraphicsPolicy, NetworkManager},
        security::{Firewall, PrivilegeTool, TorLevel, Users},
        software::{GameLauncher, Gaming},
        storage::{
            Disk, DiskScheme, DualBoot, Filesystem, OtherSystem, PartitionTable, RaidBackend,
        },
        system::{Bootloader, DistroName, Firmware, Init, KernelBuild},
    },
    detect::Hardware,
};

pub(super) struct Defaults {
    pub(super) config: Config,
    pub(super) release: String,
    pub(super) init: Init,
    pub(super) loader: Bootloader,
    pub(super) firmware: Firmware,
    pub(super) filesystem: Filesystem,
}

pub(super) fn fill_in(
    config: &Config,
    distro: DistroName,
    hardware: Option<&Hardware>,
) -> Defaults {
    let mut config = config.clone();
    apple::keep_macos(&mut config, hardware);

    let release = config
        .distro
        .as_mut()
        .and_then(|distro_config| {
            // A later layer can empty the list, which means the distro's own mirrors.
            distro_config.mirrors.take_if(|mirrors| mirrors.is_empty());
            let default = || {
                Catalog::get()
                    .releases(distro)
                    .map(|releases| releases.default.clone())
            };
            distro_config.release = distro_config.release.take().or_else(default);
            distro_config.release.clone()
        })
        .unwrap_or_default();

    let init = *config.init.get_or_insert(match distro {
        DistroName::Alpine | DistroName::Gentoo => Init::Openrc,
        DistroName::Arch | DistroName::Debian | DistroName::Ubuntu | DistroName::Fedora => {
            Init::Systemd
        }
    });

    if distro == DistroName::Gentoo && init == Init::Systemd {
        // It's a part of systemd, and nothing else would connect.
        let network = config.network.get_or_insert_default();
        network
            .manager
            .get_or_insert(NetworkManager::SystemdNetworkd);
    }

    let boot = config.boot.get_or_insert_default();
    let loader = *boot.loader.get_or_insert(Bootloader::Grub);
    let firmware = *boot
        .firmware
        .get_or_insert(hardware.map_or(Firmware::Uefi, |hardware| hardware.firmware));

    let kernel = config.kernel.get_or_insert_default();
    kernel.build.get_or_insert(KernelBuild::Precompiled);

    if apple::is_apple_silicon(hardware) {
        // It's what Asahi's installer uses.
        if let Some(disk) = &mut config.disk {
            disk.filesystem.get_or_insert(Filesystem::Btrfs);
        }
        // Without this, the change would remove it, and most of these Macs only have Wi-Fi.
        let network = config.network.get_or_insert_default();
        network
            .manager
            .get_or_insert(NetworkManager::Networkmanager);
    }
    let dual_boot = config.dual_boot.as_ref();
    let filesystem = config.disk.as_mut().map_or(Filesystem::Ext4, |disk| {
        fill_in_disk(disk, dual_boot, firmware)
    });

    if let Some(hardware) = hardware {
        let target = Target {
            distro,
            release: release.clone(),
            // Nothing that Macs need depends on these 2.
            nvidia_branch: CURRENT_NVIDIA_BRANCH.to_owned(),
            x86_level: None,
            firmware,
            is_apple_silicon: hardware.is_apple_silicon(),
            init,
            is_musl: super::is_musl(&config, distro),
        };
        apple::fill_in(&mut config, &target, init, hardware);
    }
    if let Some(desktop) = &mut config.desktop {
        fill_in_desktop(desktop);
    }
    fill_in_graphics(&mut config);
    if let Some(users) = &mut config.users {
        fill_in_users(users);
    }
    if let Some(dotfiles) = &mut config.dotfiles {
        dotfiles.method.get_or_insert(DotfilesMethod::Auto);
        if dotfiles.replace_builtin == Some(true)
            && let Some(shell) = &mut config.shell
        {
            shell.profile = None;
        }
    }

    let level = config.privacy.as_ref().and_then(|privacy| privacy.tor);
    if level.is_some_and(TorLevel::filters_traffic) {
        // The rules that send traffic through Tor are part of the firewall.
        let security = config.security.get_or_insert_default();
        security.firewall.get_or_insert(Firewall::Nftables);
    }

    Defaults {
        config,
        release,
        init,
        loader,
        firmware,
        filesystem,
    }
}

/// Returns the root filesystem.
fn fill_in_disk(disk: &mut Disk, dual_boot: Option<&DualBoot>, firmware: Firmware) -> Filesystem {
    disk.scheme.get_or_insert(if dual_boot.is_some() {
        DiskScheme::DualBoot
    } else if disk.partitions.is_some() {
        DiskScheme::Manual
    } else {
        DiskScheme::Auto
    });
    // On BIOS computers, Windows only starts from MBR disks.
    let shares_mbr = firmware == Firmware::Bios
        && disk.scheme == Some(DiskScheme::DualBoot)
        && dual_boot.is_some_and(|dual_boot| dual_boot.system == Some(OtherSystem::Windows));
    disk.table.get_or_insert(if shares_mbr {
        PartitionTable::Mbr
    } else {
        PartitionTable::Gpt
    });
    if let Some(raid) = &mut disk.raid {
        raid.backend.get_or_insert(RaidBackend::Mdadm);
    }
    let is_manual = disk.scheme == Some(DiskScheme::Manual);
    let manual_root = disk
        .partitions
        .iter()
        .flatten()
        .find(|partition| {
            partition
                .mount
                .as_ref()
                .is_some_and(|mount| mount.as_str() == "/")
        })
        .and_then(|partition| partition.filesystem);
    // A preset may set the other one.
    if is_manual && manual_root.is_some() {
        disk.filesystem = manual_root;
    }
    *disk.filesystem.get_or_insert(Filesystem::Ext4)
}

/// Chooses the sign-in screen that fits the first desktop. Without one, nothing would start it.
fn fill_in_desktop(desktop: &mut Desktop) {
    let first = desktop
        .environments
        .as_ref()
        .and_then(|environments| environments.first());
    let Some(first) = first else {
        return;
    };
    desktop.display_manager.get_or_insert(match first {
        DesktopEnvironment::Kde | DesktopEnvironment::Lxqt => DisplayManager::Sddm,
        DesktopEnvironment::Gnome => DisplayManager::Gdm,
        DesktopEnvironment::Cosmic
        | DesktopEnvironment::Hyprland
        | DesktopEnvironment::Sway
        | DesktopEnvironment::Niri
        | DesktopEnvironment::River => DisplayManager::Greetd,
        DesktopEnvironment::Xfce
        | DesktopEnvironment::Cinnamon
        | DesktopEnvironment::Mate
        | DesktopEnvironment::Budgie
        | DesktopEnvironment::I3
        | DesktopEnvironment::Bspwm => DisplayManager::Lightdm,
    });
}

fn fill_in_graphics(config: &mut Config) {
    let has_desktop = config
        .desktop
        .as_ref()
        .and_then(|desktop| desktop.environments.as_ref())
        .is_some_and(|environments| !environments.is_empty());
    let needs_lib32 = has_steam_app(config) || config.gaming.as_ref().is_some_and(needs_lib32);
    if config.graphics.is_none() && !has_desktop && !needs_lib32 {
        return;
    }
    let graphics = config.graphics.get_or_insert_default();
    graphics.policy.get_or_insert(GraphicsPolicy::Auto);
    if needs_lib32 {
        graphics.lib32 = Some(true);
    }
}

/// Returns whether Steam is one of the apps, which is the same as choosing it in `gaming`.
fn has_steam_app(config: &Config) -> bool {
    let apps = config.apps.as_ref().and_then(|apps| apps.catalog.as_ref());
    apps.into_iter()
        .flatten()
        .any(|app| app.as_str() == "steam")
}

/// Steam and Wine run 32-bit programs.
fn needs_lib32(gaming: &Gaming) -> bool {
    gaming.wine == Some(true)
        || gaming
            .launchers
            .iter()
            .flatten()
            .any(|launcher| *launcher == GameLauncher::Steam)
}

fn fill_in_users(users: &mut Users) {
    let has_admin = users
        .accounts
        .iter()
        .flatten()
        .any(|account| account.admin == Some(true));
    if has_admin {
        users.privilege_tool.get_or_insert(PrivilegeTool::Sudo);
    }
}

pub(super) fn allows_repo(config: &Config, id: &str) -> bool {
    config
        .package_management
        .as_ref()
        .and_then(|packages| packages.third_party_repos.as_ref())
        .is_some_and(|repos| repos.iter().any(|repo| repo.as_str() == id))
}
