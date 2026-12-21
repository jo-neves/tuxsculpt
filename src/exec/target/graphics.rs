//! Graphics drivers.

use super::system::Chroot;
use crate::{
    config::hardware::GpuDriver,
    exec::Failure,
    resolve::{GraphicsDriver, Resolved},
};

/// The parts of NVIDIA's driver that have to be loaded before the desktop starts.
const NVIDIA_MODULES: &str = "MODULES+=(nvidia nvidia_modeset nvidia_uvm nvidia_drm)\n";
const MODULE_SETTINGS: &str = "/etc/modprobe.d/tuxsculpt-graphics.conf";
const INITRAMFS_SETTINGS: &str = "/etc/mkinitcpio.conf.d/tuxsculpt-graphics.conf";

/// Sets up the drivers, after their packages are installed. Mesa needs nothing.
pub(in crate::exec) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let drivers = &resolved.graphics;
    if !drivers.iter().any(GraphicsDriver::is_nvidia) {
        return Ok(());
    }
    let uses_nouveau = drivers
        .iter()
        .any(|driver| driver.driver == GpuDriver::Nouveau);
    // Nouveau would take the card first.
    let block = if uses_nouveau {
        ""
    } else {
        "blacklist nouveau\n"
    };
    let settings = format!("# Written by tuxsculpt.\n{block}options nvidia_drm modeset=1\n");
    chroot.write(MODULE_SETTINGS, "0644", settings)?;
    chroot.write(INITRAMFS_SETTINGS, "0644", NVIDIA_MODULES)?;
    check_modules(chroot)?;
    // The bootloader step built it before the driver was there.
    chroot.run("mkinitcpio", ["--allpresets"]).map(|_| ())
}

/// Checks that every installed kernel has the driver. DKMS only prints a warning when it can't compile
/// it, and the system would start to a black screen.
fn check_modules(chroot: Chroot) -> Result<(), Failure> {
    let kernels = chroot.run(
        "find",
        [
            "/usr/lib/modules",
            "-mindepth",
            "2",
            "-maxdepth",
            "2",
            "-name",
            "pkgbase",
            "-printf",
            "%h\\n",
        ],
    )?;
    let versions = kernels
        .lines()
        .filter_map(|folder| folder.rsplit('/').next());
    for version in versions {
        let args = ["-k", version, "--field", "filename", "nvidia"];
        chroot.run("modinfo", args).map_err(|failure| match failure {
            Failure::Cancelled => failure,
            Failure::Problem(_) => Failure::in_config(
                "driver_not_built",
                format!("NVIDIA's driver wasn't installed for Linux {version}. Set the driver to \"nouveau\" in \"graphics.gpus\", or choose another kernel."),
            ),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    const KERNELS: &str = "/usr/lib/modules/6.18.1-arch1-1\n/usr/lib/modules/6.12.60-1-lts\n";

    fn with_drivers(drivers: &[&str]) -> Resolved {
        let gpus: Vec<Value> = drivers
            .iter()
            .zip(["nvidia", "10de:1b80"])
            .map(|(driver, card)| json!({ "match": card, "driver": driver }))
            .collect();
        resolved(&json!({ "graphics": { "gpus": gpus } }))
    }

    #[test]
    fn mesa_needs_no_setup() {
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &with_drivers(&["mesa"])).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn nvidia_is_loaded_early_and_replaces_nouveau() {
        let runner = Recorder::default().answer("find /usr/lib/modules", KERNELS);
        configure(Chroot { runner: &runner }, &with_drivers(&["nvidia-open"])).unwrap();
        let settings = runner.find(MODULE_SETTINGS);
        assert!(settings.has_input("blacklist nouveau\n"));
        assert!(settings.has_input("options nvidia_drm modeset=1\n"));
        assert!(runner.find(INITRAMFS_SETTINGS).has_input("nvidia_drm"));
        // Both kernels are checked, and the initramfs is built with the new settings.
        runner.find("modinfo -k 6.18.1-arch1-1 --field filename nvidia");
        runner.find("modinfo -k 6.12.60-1-lts --field filename nvidia");
        let last = runner.lines().pop().unwrap();
        assert!(last.ends_with("mkinitcpio --allpresets"), "{last}");
    }

    #[test]
    fn nouveau_is_not_blocked_when_another_card_uses_it() {
        let runner = Recorder::default();
        let resolved = with_drivers(&["nvidia-open", "nouveau"]);
        configure(Chroot { runner: &runner }, &resolved).unwrap();
        assert!(!runner.find(MODULE_SETTINGS).has_input("blacklist"));
    }

    #[test]
    fn a_missing_driver_stops_the_install() {
        let runner = Recorder::default()
            .answer("find /usr/lib/modules", KERNELS)
            .fail("modinfo -k 6.12.60-1-lts");
        let result = configure(Chroot { runner: &runner }, &with_drivers(&["nvidia-open"]));
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "driver_not_built");
        assert!(
            problem.message.contains("6.12.60-1-lts"),
            "{}",
            problem.message
        );
        assert!(!runner.lines().concat().contains("mkinitcpio --allpresets"));
    }
}
