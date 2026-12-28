//! What Macs need: the kernel of the ones with a T2 chip, their drivers, and a place next to macOS.

use super::defaults::allows_repo;
use crate::{
    catalog::{Availability, Catalog, Source, Target},
    config::{
        Config,
        storage::{DiskScheme, DualBoot, OtherSystem},
        system::{Init, KernelBuild},
        text::CatalogId,
    },
    detect::Hardware,
};

/// The source of the kernels for Macs with a T2 chip.
pub(crate) const T2_KERNEL: &str = "t2linux";

/// Returns whether the config is for a Mac with a T2 chip. Only its own kernel works there, so
/// choosing that says it also when the computer isn't known.
pub(crate) fn is_t2(config: &Config) -> bool {
    let kernel = config.kernel.as_ref();
    let source = kernel.and_then(|kernel| kernel.source.as_ref());
    source.is_some_and(|source| source.as_str() == T2_KERNEL)
}

/// Returns whether the computer is a Mac with Apple's own processor.
pub(super) fn is_apple_silicon(hardware: Option<&Hardware>) -> bool {
    hardware.is_some_and(Hardware::is_apple_silicon)
}

/// Keeps macOS when the config doesn't say what to do with the disk it's on.
pub(super) fn keep_macos(config: &mut Config, hardware: Option<&Hardware>) {
    let Some(disk) = &config.disk else {
        return;
    };
    let is_open = config.dual_boot.is_none()
        && disk.scheme.is_none()
        && disk.partitions.is_none()
        && disk.raid.is_none();
    let target = disk.target.as_ref();
    let has_macos = hardware
        .filter(|hardware| hardware.is_mac())
        .and_then(|hardware| hardware.disk(target?.as_str()))
        .is_some_and(|disk| disk.macos().is_some());
    if is_open && has_macos {
        config.dual_boot = Some(DualBoot {
            system: Some(OtherSystem::Macos),
            ..DualBoot::default()
        });
    }
}

/// Chooses the drivers that this Mac needs. Only what comes from the distro, or from a repo that the
/// config allows: anything else is for the user to agree to.
pub(super) fn fill_in(config: &mut Config, target: &Target, init: Init, hardware: &Hardware) {
    if !hardware.is_mac() || hardware.is_apple_silicon() {
        return;
    }
    if hardware.apple_t2 {
        let kernel = config.kernel.get_or_insert_default();
        let is_precompiled = kernel.build != Some(KernelBuild::Source);
        if is_precompiled && is_available("kernel.t2linux.default", target) {
            let t2 = || CatalogId::try_from(T2_KERNEL.to_owned()).ok();
            kernel.source = kernel.source.take().or_else(t2);
        }
    }
    let is_t2 = is_t2(config);
    let is_offered =
        |key: &str| is_available(key, target) && comes_from_allowed(config, key, target);
    let wifi = hardware.broadcom_wifi && is_offered("apple.broadcom_wifi");
    // These are systemd services.
    let has_systemd = init == Init::Systemd;
    let fan_control = if is_t2 {
        "apple.t2.fan_control"
    } else {
        "apple.fan_control"
    };
    let fans = has_systemd && is_t2 == hardware.apple_t2 && is_offered(fan_control);
    let firmware =
        has_systemd && is_t2 && keeps_macos(config, hardware) && is_offered("apple.wifi_firmware");
    if !(wifi || fans || firmware) {
        return;
    }
    let apple = config.apple.get_or_insert_default();
    for (is_needed, option) in [
        (wifi, &mut apple.broadcom_wifi),
        (fans, &mut apple.fan_control),
        (firmware, &mut apple.wifi_firmware),
    ] {
        if is_needed {
            option.get_or_insert(true);
        }
    }
}

/// Returns whether macOS is still on one of the disks after the install.
pub(crate) fn keeps_macos(config: &Config, hardware: &Hardware) -> bool {
    let disk = config.disk.as_ref();
    let target = disk.and_then(|disk| disk.target.as_ref());
    let is_erased = disk.is_some_and(|disk| disk.scheme == Some(DiskScheme::Auto));
    let mut with_macos = hardware.disks.iter().filter(|disk| disk.macos().is_some());
    let erased = target.and_then(|target| hardware.disk(target.as_str()));
    with_macos.any(|disk| !is_erased || erased != Some(disk))
}

fn is_available(key: &str, target: &Target) -> bool {
    let entry = Catalog::get().entry(key);
    entry.is_some_and(|entry| matches!(entry.availability(target), Availability::Available(_)))
}

/// Returns whether nothing it installs needs the user's consent: no package from the AUR, and no
/// community repo that the config doesn't allow.
fn comes_from_allowed(config: &Config, key: &str, target: &Target) -> bool {
    let availability = Catalog::get()
        .entry(key)
        .map(|entry| entry.availability(target));
    let Some(Availability::Available(sources)) = availability else {
        return false;
    };
    sources.iter().all(|source| match source {
        Source::Repo { repo, .. } => {
            let found = Catalog::get().repo(repo);
            found.is_some_and(|found| !found.needs_consent()) || allows_repo(config, repo)
        }
        Source::Aur(_) => false,
        _ => true,
    })
}
