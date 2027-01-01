//! Graphics drivers.

use crate::{
    config::{hardware::HybridGraphics, system::DistroName},
    exec::{
        Failure, succeeded,
        target::{chroot::Chroot, environment},
    },
    resolve::{GraphicsDriver, Resolved},
};

/// The parts of NVIDIA's driver that have to be loaded before the desktop starts.
const NVIDIA_MODULES: &str = "MODULES+=(nvidia nvidia_modeset nvidia_uvm nvidia_drm)\n";
const MODULE_SETTINGS: &str = "/etc/modprobe.d/tuxsculpt-graphics.conf";
const INITRAMFS_SETTINGS: &str = "/etc/mkinitcpio.conf.d/tuxsculpt-graphics.conf";
const DRACUT_SETTINGS: &str = "/etc/dracut.conf.d/20-tuxsculpt-graphics.conf";
/// What NVIDIA's driver needs, and what would break or slow down a system without it.
pub(in crate::exec) const NVIDIA_FILES: [&str; 3] =
    [MODULE_SETTINGS, INITRAMFS_SETTINGS, DRACUT_SETTINGS];
const NO_NVIDIA_MODULES: &str = "# Written by tuxsculpt.\nblacklist nouveau\nblacklist nova_core\nblacklist nvidia\nblacklist nvidia_drm\nblacklist nvidia_modeset\nblacklist nvidia_uvm\n";
/// The card itself, and its parts for sound, USB and USB-C.
const NO_NVIDIA_CARD: &str = "# Written by tuxsculpt.\n\
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", ATTR{class}==\"0x03[0-9]*\", ATTR{power/control}=\"auto\", ATTR{remove}=\"1\"\n\
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", ATTR{class}==\"0x040300\", ATTR{power/control}=\"auto\", ATTR{remove}=\"1\"\n\
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", ATTR{class}==\"0x0c0330\", ATTR{power/control}=\"auto\", ATTR{remove}=\"1\"\n\
ACTION==\"add\", SUBSYSTEM==\"pci\", ATTR{vendor}==\"0x10de\", ATTR{class}==\"0x0c8000\", ATTR{power/control}=\"auto\", ATTR{remove}=\"1\"\n";
/// Debian names its modules after the driver series it packages, and loads them under this name.
const DEBIAN_MODULE: &str = "nvidia-current";

/// Sets up the drivers, after their packages are installed. Mesa needs nothing.
pub(in crate::exec) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let drivers = &resolved.graphics;
    let options = resolved.config.graphics.as_ref();
    match options.and_then(|options| options.hybrid) {
        Some(HybridGraphics::Integrated) => return turn_off_nvidia(chroot, resolved),
        Some(HybridGraphics::Dedicated) => prefer_nvidia(chroot, resolved)?,
        // Its packages have the program that starts an app on the other card.
        Some(HybridGraphics::Offload) | None => {}
    }
    if !drivers.iter().any(GraphicsDriver::is_nvidia) {
        return Ok(());
    }
    // Validation refuses Nouveau beside NVIDIA's driver, so Nouveau is always blocked here.
    match resolved.target.distro {
        DistroName::Arch => configure_arch(chroot),
        DistroName::Debian => configure_debian(chroot),
        DistroName::Ubuntu => configure_ubuntu(chroot),
        DistroName::Fedora => configure_fedora(chroot, resolved),
        DistroName::Gentoo => configure_gentoo(chroot, resolved),
        // Refused before the first step.
        DistroName::Alpine => Ok(()),
    }
}

/// Removes NVIDIA's card while the computer starts, so that it doesn't use power.
fn turn_off_nvidia(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    chroot.write(
        "/etc/modprobe.d/tuxsculpt-integrated.conf",
        "0644",
        NO_NVIDIA_MODULES,
    )?;
    chroot.write(
        "/etc/udev/rules.d/50-tuxsculpt-integrated.rules",
        "0644",
        NO_NVIDIA_CARD,
    )?;
    let distro = resolved.target.distro;
    match distro {
        DistroName::Arch => chroot.run("mkinitcpio", ["--allpresets"]).map(|_| ()),
        DistroName::Debian | DistroName::Ubuntu => update_initramfs(chroot),
        // Its initramfs only loads what the disk needs.
        DistroName::Alpine => Ok(()),
        DistroName::Fedora | DistroName::Gentoo => {
            rebuild_with_dracut(chroot, resolved, &kernel_versions(chroot, distro)?)
        }
    }
}

/// Makes every app draw with NVIDIA's card. The other one still shows the picture, because most
/// laptops connect their screen to it.
fn prefer_nvidia(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let variables: &[(&str, &str)] = if resolved.graphics.iter().any(GraphicsDriver::is_nvidia) {
        &[
            ("__NV_PRIME_RENDER_OFFLOAD", "1"),
            ("__GLX_VENDOR_LIBRARY_NAME", "nvidia"),
            ("__VK_LAYER_NV_optimus", "NVIDIA_only"),
        ]
    } else {
        &[("DRI_PRIME", "1")]
    };
    environment::set(chroot, resolved.init, "graphics", variables)
}

/// Blocks Nouveau, which would take the card first, and turns on modesetting.
const MODULE_SETTINGS_TEXT: &str =
    "# Written by tuxsculpt.\nblacklist nouveau\noptions nvidia_drm modeset=1\n";

/// Blocks Nouveau, loads NVIDIA's modules from the initramfs and checks that they were built.
fn configure_arch(chroot: Chroot) -> Result<(), Failure> {
    chroot.write(MODULE_SETTINGS, "0644", MODULE_SETTINGS_TEXT)?;
    chroot.write(INITRAMFS_SETTINGS, "0644", NVIDIA_MODULES)?;
    check_modules(
        chroot,
        &kernel_versions(chroot, DistroName::Arch)?,
        "nvidia",
    )?;
    // The bootloader step built it before the driver was there.
    chroot.run("mkinitcpio", ["--allpresets"]).map(|_| ())
}

/// Ubuntu's packages block Nouveau and turn on modesetting themselves, and its prebuilt modules
/// are in place when the packages are.
fn configure_ubuntu(chroot: Chroot) -> Result<(), Failure> {
    check_modules(chroot, &boot_kernels(chroot)?, "nvidia")?;
    update_initramfs(chroot)
}

/// Debian's open module doesn't compile on its kernel, so this is always the closed one, which
/// DKMS compiles when the package is installed.
fn configure_debian(chroot: Chroot) -> Result<(), Failure> {
    // Its modules are loaded through `modprobe -i`, which reads the options of their own names.
    let settings = "# Written by tuxsculpt.\noptions nvidia-current-drm modeset=1\n";
    chroot.write(MODULE_SETTINGS, "0644", settings)?;
    check_modules(chroot, &boot_kernels(chroot)?, DEBIAN_MODULE)?;
    update_initramfs(chroot)
}

/// RPM Fusion's package compiles the module with `akmods`, which only does so at the next start
/// unless it's told to. Waiting for that would leave the first start without a driver.
fn configure_fedora(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let versions = kernel_versions(chroot, DistroName::Fedora)?;
    compile_for_fedora(chroot, &versions)?;
    use_nvidia(chroot, resolved, &versions)
}

/// Portage compiles the modules with the package, and again for each new kernel.
fn configure_gentoo(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let versions = kernel_versions(chroot, DistroName::Gentoo)?;
    use_nvidia(chroot, resolved, &versions)
}

/// Loads NVIDIA's modules instead of Nouveau on a distro with dracut.
fn use_nvidia(chroot: Chroot, resolved: &Resolved, versions: &[String]) -> Result<(), Failure> {
    chroot.write(MODULE_SETTINGS, "0644", MODULE_SETTINGS_TEXT)?;
    // NVIDIA's modules stay out of the initramfs, as RPM Fusion wants: they're compiled again after
    // each update, and a copy in the initramfs would be older than the driver's libraries.
    chroot.write(DRACUT_SETTINGS, "0644", "omit_drivers+=\" nouveau \"\n")?;
    check_modules(chroot, versions, "nvidia")?;
    rebuild_with_dracut(chroot, resolved, versions)
}

fn rebuild_with_dracut(
    chroot: Chroot,
    resolved: &Resolved,
    versions: &[String],
) -> Result<(), Failure> {
    if !resolved.uses_kernel_install() {
        return chroot
            .run("dracut", ["--force", "--regenerate-all"])
            .map(|_| ());
    }
    // systemd-boot starts the copy on the EFI partition, which dracut alone wouldn't replace.
    for version in versions {
        let kernel = format!("/usr/lib/modules/{version}/vmlinuz");
        chroot.run("kernel-install", ["add", version, &kernel])?;
    }
    Ok(())
}

/// Rebuilds the initramfs of every kernel on Debian and Ubuntu, so it has the new settings.
fn update_initramfs(chroot: Chroot) -> Result<(), Failure> {
    chroot
        .run("update-initramfs", ["-u", "-k", "all"])
        .map(|_| ())
}

/// Compiles the modules of `akmods`' packages for every kernel now, instead of at the next start.
pub(in crate::exec::target) fn compile_for_fedora(
    chroot: Chroot,
    versions: &[String],
) -> Result<(), Failure> {
    for version in versions {
        // Stopping it would leave a module package half installed.
        let command = Chroot::command("akmods", ["--force", "--kernels", version]).must_finish();
        chroot.runner.run(&command)?;
    }
    Ok(())
}

/// Returns the versions of the installed kernels.
pub(in crate::exec::target) fn kernel_versions(
    chroot: Chroot,
    distro: DistroName,
) -> Result<Vec<String>, Failure> {
    let marker = match distro {
        DistroName::Debian | DistroName::Ubuntu => return boot_kernels(chroot),
        DistroName::Arch => "pkgbase",
        DistroName::Fedora | DistroName::Alpine | DistroName::Gentoo => "vmlinuz",
    };
    let folders = chroot.run("find", find_kernels(marker))?;
    Ok(folder_versions(&folders))
}

/// The arguments that find the folder of each kernel's modules, by a file that only kernels have.
fn find_kernels(marker: &str) -> [&str; 9] {
    [
        "/usr/lib/modules",
        "-mindepth",
        "2",
        "-maxdepth",
        "2",
        "-name",
        marker,
        "-printf",
        "%h\\n",
    ]
}

/// Returns the versions of the kernels in the folders `find` printed.
fn folder_versions(folders: &str) -> Vec<String> {
    let versions = folders
        .lines()
        .filter_map(|folder| folder.rsplit('/').next());
    versions.map(str::to_owned).collect()
}

/// Returns the versions of the kernels in `/boot`, where Debian and Ubuntu keep them.
pub(in crate::exec) fn boot_kernels(chroot: Chroot) -> Result<Vec<String>, Failure> {
    let args = [
        "/boot",
        "-maxdepth",
        "1",
        "-name",
        "vmlinuz-*",
        "-printf",
        "%f\\n",
    ];
    let files = chroot.run("find", args)?;
    let versions = files
        .lines()
        .filter_map(|file| file.strip_prefix("vmlinuz-"));
    Ok(versions.map(str::to_owned).collect())
}

/// Checks that every installed kernel has the driver. DKMS only prints a warning when it can't compile
/// it, and the system would start to a black screen.
/// No kernel found means nothing was checked, so it's a failure too.
fn check_modules(chroot: Chroot, versions: &[String], module: &str) -> Result<(), Failure> {
    if versions.is_empty() {
        return Err(Failure::problem(
            "kernel_not_found",
            "No kernel was found in the new system, so NVIDIA's driver couldn't be checked."
                .to_owned(),
        ));
    }
    for version in versions {
        if !has_module(chroot, version, module)? {
            return Err(Failure::in_config(
                "driver_not_built",
                format!(
                    "NVIDIA's driver wasn't installed for Linux {version}. Set the driver to \"nouveau\" in \"graphics.gpus\", or choose another kernel."
                ),
            ));
        }
    }
    Ok(())
}

/// Returns whether the kernel `version` has a module.
pub(in crate::exec::target) fn has_module(
    chroot: Chroot,
    version: &str,
    module: &str,
) -> Result<bool, Failure> {
    let args = ["-k", version, "--field", "filename", module];
    succeeded(chroot.run("modinfo", args))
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

    fn on(distro: &str, driver: &str) -> Resolved {
        let mut changes = json!({
            "distro": { "name": distro },
            "graphics": { "gpus": [{ "match": "nvidia", "driver": driver }] },
        });
        if distro == "fedora" {
            changes["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
        }
        resolved(&changes)
    }

    #[test]
    fn a_laptop_can_use_only_one_of_its_cards() {
        let runner = Recorder::default();
        let integrated = resolved(&json!({ "graphics": { "hybrid": "integrated" } }));
        configure(Chroot { runner: &runner }, &integrated).unwrap();
        assert!(
            runner
                .find("50-tuxsculpt-integrated.rules")
                .has_input("ATTR{remove}=\"1\"")
        );
        assert!(
            runner
                .find("tuxsculpt-integrated.conf")
                .has_input("blacklist nouveau\n")
        );
        runner.find("mkinitcpio --allpresets");

        let runner = Recorder::default();
        let gpus = json!([{ "match": "nvidia", "driver": "nouveau" }]);
        let dedicated = resolved(&json!({ "graphics": { "hybrid": "dedicated", "gpus": gpus } }));
        configure(Chroot { runner: &runner }, &dedicated).unwrap();
        assert!(runner.find("profile.d").has_input("export DRI_PRIME='1'"));
    }

    const BOOT: &str = "vmlinuz-7.0.0-48-generic\nvmlinuz-7.0.0-40-generic\n";

    #[test]
    fn ubuntu_checks_the_prebuilt_module_and_rebuilds_the_initramfs() {
        let runner = Recorder::default().answer("find /boot", BOOT);
        configure(Chroot { runner: &runner }, &on("ubuntu", "nvidia-open")).unwrap();
        runner.find("modinfo -k 7.0.0-48-generic --field filename nvidia");
        runner.find("modinfo -k 7.0.0-40-generic --field filename nvidia");
        let last = runner.lines().pop().unwrap();
        assert!(last.ends_with("update-initramfs -u -k all"), "{last}");
        // Ubuntu's packages already block Nouveau and turn on modesetting.
        assert!(!runner.lines().concat().contains(MODULE_SETTINGS));
    }

    #[test]
    fn debian_checks_the_module_under_debians_name_and_turns_on_modesetting() {
        let runner = Recorder::default().answer("find /boot", BOOT);
        configure(
            Chroot { runner: &runner },
            &on("debian", "nvidia-proprietary"),
        )
        .unwrap();
        runner.find("modinfo -k 7.0.0-48-generic --field filename nvidia-current");
        let settings = runner.find(MODULE_SETTINGS);
        assert!(settings.has_input("options nvidia-current-drm modeset=1\n"));
        runner.find("update-initramfs -u -k all");
    }

    #[test]
    fn fedora_compiles_the_module_for_every_kernel_before_checking_it() {
        let kernels = "/usr/lib/modules/7.3.9-300.fc45.x86_64\n";
        let runner = Recorder::default().answer("find /usr/lib/modules", kernels);
        configure(Chroot { runner: &runner }, &on("fedora", "nvidia-open")).unwrap();
        let lines = runner.lines();
        let at = |part: &str| lines.iter().position(|line| line.contains(part)).unwrap();
        let build = at("akmods --force --kernels 7.3.9-300.fc45.x86_64");
        let check = at("modinfo -k 7.3.9-300.fc45.x86_64 --field filename nvidia");
        assert!(build < check);
        assert!(
            runner
                .find(MODULE_SETTINGS)
                .has_input("blacklist nouveau\n")
        );
        let initramfs = runner.find("dracut.conf.d");
        assert!(initramfs.has_input("omit_drivers+=\" nouveau \"\n"));
        assert!(!initramfs.has_input("force_drivers"));
        let last = lines.last().unwrap();
        assert!(last.ends_with("dracut --force --regenerate-all"), "{last}");
    }

    #[test]
    fn fedora_with_systemd_boot_rebuilds_the_initramfs_on_the_efi_partition() {
        let kernels = "/usr/lib/modules/7.3.9-300.fc45.x86_64\n";
        let runner = Recorder::default().answer("find /usr/lib/modules", kernels);
        let resolved = resolved(&json!({
            "distro": { "name": "fedora" },
            "boot": { "loader": "systemd-boot" },
            "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] },
            "package_management": { "third_party_repos": ["rpmfusion"] },
        }));
        configure(Chroot { runner: &runner }, &resolved).unwrap();
        let last = runner.lines().pop().unwrap();
        assert!(
            last.ends_with(
                "kernel-install add 7.3.9-300.fc45.x86_64 /usr/lib/modules/7.3.9-300.fc45.x86_64/vmlinuz"
            ),
            "{last}"
        );
        assert!(!runner.lines().concat().contains("dracut --force"));
    }

    #[test]
    fn a_module_that_fails_to_compile_stops_the_install_on_fedora() {
        let kernels = "/usr/lib/modules/7.3.9-300.fc45.x86_64\n";
        let runner = Recorder::default()
            .answer("find /usr/lib/modules", kernels)
            .fail("modinfo");
        let result = configure(Chroot { runner: &runner }, &on("fedora", "nvidia-open"));
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "driver_not_built");
        assert!(!runner.lines().concat().contains("dracut --force"));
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
    fn gentoo_loads_nvidia_after_checking_the_module_that_portage_compiled() {
        let runner = Recorder::default().answer("find", "/usr/lib/modules/7.3.9-gentoo\n");
        configure(Chroot { runner: &runner }, &on("gentoo", "nvidia-open")).unwrap();
        let lines = runner.lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text));
        let check = at("modinfo").expect("the module is checked");
        assert!(
            check < at("dracut --force").expect("the initramfs is built again"),
            "{lines:#?}"
        );
        assert!(at("akmods").is_none());
    }

    #[test]
    fn no_kernel_found_stops_the_install_on_every_distro() {
        for distro in ["arch", "debian", "ubuntu", "fedora", "gentoo"] {
            let driver = if distro == "debian" {
                "nvidia-proprietary"
            } else {
                "nvidia-open"
            };
            let runner = Recorder::default();
            let result = configure(Chroot { runner: &runner }, &on(distro, driver));
            let Err(Failure::Problem(problem)) = result else {
                panic!("{distro}: it worked");
            };
            assert_eq!(problem.code, "kernel_not_found", "{distro}");
            let lines = runner.lines().concat();
            for rebuild in [
                "update-initramfs",
                "dracut --force",
                "mkinitcpio --allpresets",
            ] {
                assert!(!lines.contains(rebuild), "{distro}: {rebuild}");
            }
        }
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
