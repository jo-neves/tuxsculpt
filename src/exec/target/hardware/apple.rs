//! Macs: what starts the ones with a T2 chip, and the settings of their keys and Wi-Fi.

use super::graphics::{compile_for_fedora, has_module, kernel_versions};
use crate::{
    config::{hardware::FnKeys, system::DistroName},
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

/// The drivers behind the T2 chip's USB controller, which the keyboard and trackpad are connected to.
const T2_DRIVERS: [&str; 3] = ["t2bce_dma", "t2bce_core", "t2bce_vhci"];
const DEBIAN_MODULES: &str = "/etc/initramfs-tools/modules";
/// The initramfs has a copy, because the keyboard's driver is in it.
pub(in crate::exec) const KEYS_FILE: &str = "/etc/modprobe.d/tuxsculpt-apple.conf";
/// The catalog has its name too, and the step for services turns it on.
const FIRMWARE_SERVICE: &str = "/etc/systemd/system/tuxsculpt-apple-firmware.service";

/// Returns the kernel parameters that a T2 chip needs.
pub(in crate::exec::target) fn parameters(resolved: &Resolved) -> Vec<String> {
    if !resolved.is_t2() {
        return Vec::new();
    }
    // The chip needs the first 2 to reach the memory, and doesn't wake up without the last one.
    ["intel_iommu=on", "iommu=pt", "pm_async=off"]
        .map(str::to_owned)
        .to_vec()
}

/// Makes the initramfs load the drivers of a T2 chip. Without them, nobody could type the passphrase
/// of an encrypted disk.
pub(in crate::exec::target) fn prepare_start(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    if !resolved.is_t2() {
        return Ok(());
    }
    let lines = format!("{}\n", T2_DRIVERS.join("\n"));
    let names = T2_DRIVERS.join(" ");
    match resolved.target.distro {
        DistroName::Arch => {
            let path = "/etc/mkinitcpio.conf.d/tuxsculpt-apple.conf";
            chroot.write(path, "0644", format!("MODULES+=({names})\n"))?;
            // Since version 2.11, wpa_supplicant can't connect when the chip does a part of the work.
            // Arch is the only one that ships it as it is.
            let options = "# Written by tuxsculpt.\noptions brcmfmac feature_disable=0x82000\n";
            chroot.write("/etc/modprobe.d/tuxsculpt-t2.conf", "0644", options)?;
        }
        DistroName::Fedora => {
            let path = "/etc/dracut.conf.d/20-tuxsculpt-apple.conf";
            chroot.write(path, "0644", format!("force_drivers+=\" {names} \"\n"))?;
        }
        DistroName::Debian | DistroName::Ubuntu => {
            let listed = chroot.run("cat", ["--", DEBIAN_MODULES])?;
            chroot.write(DEBIAN_MODULES, "0644", with_drivers(&listed))?;
        }
        // Validation refuses it.
        DistroName::Alpine | DistroName::Gentoo => return Ok(()),
    }
    chroot.write("/etc/modules-load.d/tuxsculpt-apple.conf", "0644", lines)?;
    // The chip is also a network card, with this address on every Mac. NetworkManager would keep
    // trying to connect through it.
    let network = "[main]\nno-auto-default=ac:de:48:00:11:22\n";
    let path = "/etc/NetworkManager/conf.d/10-tuxsculpt-apple.conf";
    chroot.write(path, "0644", network)
}

/// Returns Debian's list of modules with the drivers that aren't in it yet.
fn with_drivers(listed: &str) -> String {
    let mut text = listed.trim_end().to_owned();
    let is_listed = |driver: &str| listed.lines().any(|line| line.trim() == driver);
    for driver in T2_DRIVERS.into_iter().filter(|driver| !is_listed(driver)) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(driver);
    }
    text.push('\n');
    text
}

/// Sets up the keys and Wi-Fi.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    let Some(apple) = &resolved.config.apple else {
        return Ok(());
    };
    if let Some(keys) = apple.fn_keys {
        // The Touch Bar numbers them the other way around.
        let (keyboard, touch_bar) = match keys {
            FnKeys::Media => (1, 2),
            FnKeys::Function => (2, 1),
        };
        let options = format!(
            "# Written by tuxsculpt.\noptions hid_apple fnmode={keyboard}\noptions hid_appletb_kbd mode={touch_bar}\n"
        );
        chroot.write(KEYS_FILE, "0644", options)?;
        // No other step builds it there.
        if resolved.is_apple_silicon() {
            update_asahi_initramfs(chroot)?;
        }
    }
    if apple.broadcom_wifi == Some(true) {
        check_broadcom_driver(chroot, resolved)?;
    }
    if apple.wifi_firmware == Some(true) {
        copy_firmware_at_start(chroot, resolved)?;
    }
    Ok(())
}

/// Builds the initramfs of a Mac with Apple's own processor again, with the current settings.
pub(in crate::exec) fn update_asahi_initramfs(chroot: Chroot) -> Result<(), Failure> {
    chroot
        .run("dracut", ["--force", "--regenerate-all"])
        .map(|_| ())
}

/// Checks that Broadcom's driver was compiled for every kernel. DKMS only prints a warning when it
/// can't, and Fedora would wait for the next start.
fn check_broadcom_driver(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let versions = kernel_versions(chroot, resolved.target.distro)?;
    if resolved.target.distro == DistroName::Fedora {
        compile_for_fedora(chroot, &versions)?;
    }
    for version in &versions {
        if !has_module(chroot, version, "wl")? {
            return Err(Failure::in_config(
                "driver_not_built",
                format!(
                    "Broadcom's Wi-Fi driver couldn't be compiled for Linux {version}. Set \"apple.broadcom_wifi\" to false, or choose another kernel."
                ),
            ));
        }
    }
    Ok(())
}

/// Copies the Wi-Fi firmware out of macOS at the first start. The kernel that's running now may not
/// be able to read Apple's filesystem, but the new system's can.
fn copy_firmware_at_start(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let command = match resolved.target.distro {
        // Its package has a service for it.
        DistroName::Fedora => return Ok(()),
        DistroName::Arch => "/usr/bin/apple-bcm-firmware-fetcher",
        _ => "/usr/bin/get-apple-firmware -i get_from_macos",
    };
    // Tries again at the next start when it fails, because it's only done once it worked.
    let unit = format!(
        "# Written by tuxsculpt.\n\
         [Unit]\n\
         Description=Copy the Wi-Fi and Bluetooth firmware from macOS\n\
         ConditionPathExists=!/var/lib/tuxsculpt/apple-firmware-copied\n\n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={command}\n\
         ExecStartPost=/usr/bin/touch /var/lib/tuxsculpt/apple-firmware-copied\n\n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    );
    chroot.write(FIRMWARE_SERVICE, "0644", unit)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        exec::testing::{Recorder, apple_silicon, config, resolved},
        resolve::resolve,
    };

    fn t2(distro: &str, apple: &Value) -> Resolved {
        resolved(&json!({
            "distro": { "name": distro },
            "kernel": { "source": "t2linux" },
            "apple": apple,
        }))
    }

    #[test]
    fn only_a_t2_chip_needs_parameters() {
        assert_eq!(parameters(&resolved(&json!({}))), [""; 0]);
        assert_eq!(
            parameters(&t2("arch", &json!({}))),
            ["intel_iommu=on", "iommu=pt", "pm_async=off"]
        );
    }

    #[test]
    fn the_keyboard_works_before_the_disk_is_unlocked() {
        for (distro, file, text) in [
            (
                "arch",
                "/etc/mkinitcpio.conf.d/tuxsculpt-apple.conf",
                "MODULES+=(t2bce_dma t2bce_core t2bce_vhci)\n",
            ),
            (
                "fedora",
                "/etc/dracut.conf.d/20-tuxsculpt-apple.conf",
                "force_drivers+=\" t2bce_dma t2bce_core t2bce_vhci \"\n",
            ),
            (
                "debian",
                "/etc/initramfs-tools/modules",
                "t2bce_dma\nt2bce_core\nt2bce_vhci\n",
            ),
        ] {
            let runner = Recorder::default();
            prepare_start(Chroot { runner: &runner }, &t2(distro, &json!({}))).unwrap();
            let written = runner.find(&format!("/dev/stdin {file}"));
            assert!(written.has_input(text), "{distro}");
            assert!(
                runner
                    .find("/etc/modules-load.d/tuxsculpt-apple.conf")
                    .has_input("t2bce_dma\nt2bce_core\nt2bce_vhci\n")
            );
            // NetworkManager would keep trying to connect through the chip itself.
            assert!(
                runner
                    .find("/etc/NetworkManager/conf.d/10-tuxsculpt-apple.conf")
                    .has_input("[main]\nno-auto-default=ac:de:48:00:11:22\n")
            );
        }
        let runner = Recorder::default();
        prepare_start(Chroot { runner: &runner }, &resolved(&json!({}))).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn lines_of_the_debian_module_list_are_kept_and_added_once() {
        let file = "# Modules\nraid1\nt2bce_dma\n";
        let runner = Recorder::default().answer("cat -- /etc/initramfs-tools/modules", file);
        prepare_start(Chroot { runner: &runner }, &t2("debian", &json!({}))).unwrap();
        let written = runner.find("/dev/stdin /etc/initramfs-tools/modules");
        assert!(written.has_input("# Modules\nraid1\nt2bce_dma\nt2bce_core\nt2bce_vhci\n"));
    }

    #[test]
    fn arch_s_wifi_does_not_use_what_wpa_supplicant_broke() {
        let runner = Recorder::default();
        prepare_start(Chroot { runner: &runner }, &t2("arch", &json!({}))).unwrap();
        let settings = runner.find("/etc/modprobe.d/tuxsculpt-t2.conf");
        assert!(settings.has_input("options brcmfmac feature_disable=0x82000\n"));
        let runner = Recorder::default();
        prepare_start(Chroot { runner: &runner }, &t2("fedora", &json!({}))).unwrap();
        assert!(!runner.lines().concat().contains("modprobe.d"));
    }

    #[test]
    fn the_function_keys_do_what_was_chosen() {
        for (keys, keyboard, touch_bar) in [("media", 1, 2), ("function", 2, 1)] {
            let runner = Recorder::default();
            let resolved = resolved(&json!({ "apple": { "fn_keys": keys } }));
            configure(Chroot { runner: &runner }, &resolved).unwrap();
            let settings = runner.find("/etc/modprobe.d/tuxsculpt-apple.conf");
            assert!(settings.has_input(&format!(
                "options hid_apple fnmode={keyboard}\noptions hid_appletb_kbd mode={touch_bar}\n"
            )));
        }
    }

    #[test]
    fn the_keys_of_apple_silicon_are_set_from_the_start() {
        let runner = Recorder::default();
        let changes = json!({ "distro": { "name": "fedora" }, "apple": { "fn_keys": "function" } });
        let resolved = resolve(&config(&changes), Some(&apple_silicon())).unwrap();
        configure(Chroot { runner: &runner }, &resolved).unwrap();
        let lines = runner.lines();
        assert!(lines[0].contains("/etc/modprobe.d/tuxsculpt-apple.conf"));
        assert!(lines[1].ends_with("dracut --force --regenerate-all"));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn the_first_start_copies_the_wifi_firmware() {
        let options = json!({ "wifi_firmware": true });
        for (distro, command) in [
            ("arch", "ExecStart=/usr/bin/apple-bcm-firmware-fetcher\n"),
            (
                "ubuntu",
                "ExecStart=/usr/bin/get-apple-firmware -i get_from_macos\n",
            ),
        ] {
            let runner = Recorder::default();
            configure(Chroot { runner: &runner }, &t2(distro, &options)).unwrap();
            let unit = runner.find("/etc/systemd/system/tuxsculpt-apple-firmware.service");
            assert!(unit.has_input(command), "{distro}");
        }
        // Fedora's package has its own.
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &t2("fedora", &options)).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn fedora_compiles_broadcom_s_driver_during_the_install() {
        let runner = Recorder::default().answer(
            "find /usr/lib/modules",
            "/usr/lib/modules/7.3.10-300.fc45.x86_64\n",
        );
        let options = json!({ "distro": { "name": "fedora" }, "apple": { "broadcom_wifi": true } });
        let resolved = resolved(&options);
        configure(Chroot { runner: &runner }, &resolved).unwrap();
        runner.find("akmods --force --kernels 7.3.10-300.fc45.x86_64");
        runner.find("modinfo -k 7.3.10-300.fc45.x86_64 --field filename wl");

        let runner = Recorder::default()
            .answer("find /usr/lib/modules", "/usr/lib/modules/7.3\n")
            .fail("modinfo");
        let failure = configure(Chroot { runner: &runner }, &resolved).unwrap_err();
        assert!(format!("{failure:?}").contains("driver_not_built"));
    }
}
