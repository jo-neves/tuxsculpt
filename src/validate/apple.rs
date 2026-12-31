//! What Macs need.

use super::Checker;
use crate::{
    catalog::is_below,
    config::{
        Config,
        hardware::{Apple, AudioServer},
        system::DistroName,
    },
    detect::Hardware,
    diagnostic::Diagnostic,
    plan::{is_fixed, options},
    resolve::keeps_macos,
};

/// What Asahi's installer sets up, with the only value that fits it. Without a value, any does.
const ASAHI_VALUES: [(&str, Option<&str>); 13] = [
    ("distro.name", None),
    ("distro.release", None),
    ("disk.target", None),
    ("disk.scheme", Some("dual-boot")),
    ("disk.filesystem", Some("btrfs")),
    ("dual_boot.system", Some("macos")),
    ("dual_boot.linux_size", None),
    ("init", Some("systemd")),
    ("boot.loader", Some("grub")),
    ("boot.firmware", Some("uefi")),
    // The config in "tuxsculpt status" has every default.
    ("boot.secure_boot", Some("none")),
    ("disk.table", Some("gpt")),
    ("kernel.build", Some("precompiled")),
];
/// Options that could change later on other computers, but not on Asahi's system.
const SET_BY_ASAHI: [&str; 10] = [
    "apple.broadcom_wifi",
    "apple.facetime_camera",
    "apple.fan_control",
    "apple.wifi_firmware",
    "boot",
    "distro.mirrors",
    "graphics.gpus",
    "kernel",
    "privacy.amnesic.swap",
    "snapshots",
];
/// The newest generation that Asahi Linux starts on, and the newest one that it recommends.
const NEWEST_GENERATION: u8 = 3;
const NEWEST_STABLE_GENERATION: u8 = 2;

/// Returns whether Asahi's installer decides this option, so there's nothing to choose. Its graphics
/// drivers are the only ones for these Macs.
pub(crate) fn is_set_by_asahi(path: &str) -> bool {
    match ASAHI_VALUES.iter().find(|(name, _)| *name == path) {
        Some((_, only)) => only.is_some(),
        None => is_fixed(path) || is_below(path, &SET_BY_ASAHI) || path.starts_with("graphics."),
    }
}

impl Checker<'_> {
    /// Checks a Mac with Apple's own processor. `chosen` is the config without its defaults.
    pub(super) fn apple_silicon(&mut self, chosen: &Config) {
        if !self.resolved.is_apple_silicon() {
            return;
        }
        self.apple_chip();
        self.speakers();
        for (path, value) in options(chosen) {
            let fits = ASAHI_VALUES.iter().find(|(name, _)| *name == path);
            let is_set_up = match fits {
                Some((_, only)) => only.is_some_and(|only| value != only),
                None => is_fixed(&path) || is_below(&path, &SET_BY_ASAHI),
            };
            // Off is how Asahi leaves them.
            if !is_set_up || value == false {
                continue;
            }
            let problem = Diagnostic::error(
                "set_by_asahi",
                &path,
                "On Macs with Apple's own processor, Asahi's installer sets this up, so it can't be chosen.".to_owned(),
            );
            let fix = match fits {
                Some((_, Some(only))) => format!("Remove it, or set it to \"{only}\"."),
                _ => "Remove it.".to_owned(),
            };
            self.report(problem.fix(fix));
        }
    }

    fn speakers(&mut self) {
        let audio = self.config.audio.as_ref();
        if audio.and_then(|audio| audio.server) != Some(AudioServer::Pulseaudio) {
            return;
        }
        self.report(
            Diagnostic::warning(
                "no_speakers",
                "audio.server",
                "The speakers of this Mac only work with PipeWire. Headphones work with both."
                    .to_owned(),
            )
            .fix("Set it to \"pipewire\"."),
        );
    }

    fn apple_chip(&mut self) {
        const PATH: &str = "apple.experimental";
        let hardware = self.resolved.hardware.as_ref();
        let chip = hardware.and_then(Hardware::apple_chip);
        let newest = chip.filter(|chip| chip.generation <= NEWEST_GENERATION);
        let Some(chip) =
            newest.filter(|chip| chip.generation <= NEWEST_STABLE_GENERATION || !chip.is_ultra)
        else {
            self.report(
                Diagnostic::general(
                    "unsupported_computer",
                    "Linux doesn't run on this Mac's processor yet.".to_owned(),
                )
                .fix("Use a Mac with an M1, M2, or M3 that isn't an M3 Ultra. For news, see https://asahilinux.org."),
            );
            return;
        };
        if chip.generation <= NEWEST_STABLE_GENERATION {
            return;
        }
        let message = "Linux on Macs with an M3 is experimental. Graphics aren't accelerated, so desktops are slow and use more battery.";
        let options = self.config.apple.as_ref();
        let is_agreed = options.is_some_and(|options| options.experimental == Some(true));
        self.report(if is_agreed {
            Diagnostic::warning("experimental_mac", PATH, message.to_owned())
        } else {
            Diagnostic::error("experimental_mac", PATH, message.to_owned())
                .fix("If that's OK, set it to true.")
        });
    }

    pub(super) fn apple(&mut self) {
        if self.resolved.is_apple_silicon() {
            return;
        }
        let options = self.config.apple.as_ref();
        self.broadcom_wifi(options);
        self.wifi_firmware(options);
    }

    fn broadcom_wifi(&mut self, options: Option<&Apple>) {
        const PATH: &str = "apple.broadcom_wifi";
        let chosen = options.and_then(|options| options.broadcom_wifi);
        let needs_it = self
            .resolved
            .hardware
            .as_ref()
            .is_some_and(|hardware| hardware.is_mac() && hardware.broadcom_wifi);
        if chosen == Some(true) && self.resolved.is_t2() {
            self.report(
                Diagnostic::error(
                    "wrong_wifi_driver",
                    PATH,
                    "Broadcom's own driver doesn't work with the Wi-Fi of Macs with a T2 chip, and stops the driver that does.".to_owned(),
                )
                .fix("Remove it. \"apple.wifi_firmware\" sets up Wi-Fi on these Macs."),
            );
        }
        if chosen.is_some() || !needs_it {
            return;
        }
        // It's filled in when nothing is in the way.
        let fix = if matches!(self.distro, DistroName::Alpine | DistroName::Gentoo) {
            "Use a wired connection or a USB Wi-Fi adapter, or another distro."
        } else {
            "Add \"rpmfusion\" to \"package_management.third_party_repos\" to install it, or set this to false to go without."
        };
        self.report(
            Diagnostic::warning(
                "no_wifi_driver",
                PATH,
                "This Mac's Wi-Fi only works with Broadcom's own driver, which won't be installed."
                    .to_owned(),
            )
            .fix(fix),
        );
    }

    fn wifi_firmware(&mut self, options: Option<&Apple>) {
        const PATH: &str = "apple.wifi_firmware";
        let chosen = options.and_then(|options| options.wifi_firmware);
        if chosen == Some(true) && !self.resolved.is_t2() {
            self.report(
                Diagnostic::error(
                    "needs_t2",
                    PATH,
                    "Only Macs with a T2 chip copy their Wi-Fi firmware from macOS.".to_owned(),
                )
                .fix("Remove it."),
            );
        }
        let Some(hardware) = &self.resolved.hardware else {
            return;
        };
        let is_lost = hardware.apple_t2 && !keeps_macos(self.config, hardware);
        if chosen == Some(false) || !is_lost {
            return;
        }
        self.report(
            Diagnostic::warning(
                "no_wifi_firmware",
                PATH,
                "Wi-Fi and Bluetooth on this Mac need firmware from macOS, which won't be on the disk."
                    .to_owned(),
            )
            .fix("Keep macOS, or save the firmware before you install: https://wiki.t2linux.org/guides/wifi-bluetooth/. Set this to false to go without."),
        );
    }
}
