//! Monitors, mobile broadband and USB devices.

use std::collections::BTreeSet;

use super::Checker;
use crate::{
    config::{
        desktop::DesktopEnvironment,
        hardware::{Monitor, NetworkManager},
    },
    diagnostic::Diagnostic,
};

/// The desktops that only run on Xorg, which has no scale or refresh rate for 1 monitor.
const ON_XORG: [DesktopEnvironment; 6] = [
    DesktopEnvironment::Xfce,
    DesktopEnvironment::Lxqt,
    DesktopEnvironment::Cinnamon,
    DesktopEnvironment::Mate,
    DesktopEnvironment::Bspwm,
    DesktopEnvironment::I3,
];

/// Returns whether a name can be the one of a connector, such as `HDMI-A-1`.
fn is_connector(name: &str) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    name.starts_with(|first: char| first.is_ascii_alphabetic()) && name.bytes().all(is_allowed)
}

impl Checker<'_> {
    pub(super) fn devices(&mut self) {
        let security = self.config.security.as_ref();
        if security.is_some_and(|security| security.usbguard == Some(true)) {
            self.report(
                Diagnostic::warning(
                    "blocks_usb_devices",
                    "security.usbguard",
                    "Only the USB devices that are plugged in now will work, also keyboards."
                        .to_owned(),
                )
                .fix("Plug in everything you use before you install. Later, \"usbguard allow-device\" allows more."),
            );
        }
        let Some(hardware) = &self.config.hardware else {
            return;
        };
        self.monitors(hardware.monitors.as_deref().unwrap_or_default());
        let manager = self
            .config
            .network
            .as_ref()
            .and_then(|network| network.manager);
        if hardware.mobile_broadband == Some(true)
            && manager != Some(NetworkManager::Networkmanager)
        {
            self.report(
                Diagnostic::error(
                    "needs_network_manager",
                    "hardware.mobile_broadband",
                    "Mobile broadband only connects through NetworkManager.".to_owned(),
                )
                .fix("Set \"network.manager\" to \"networkmanager\", or remove this option."),
            );
        }
    }

    fn monitors(&mut self, monitors: &[Monitor]) {
        const PATH: &str = "hardware.monitors";
        let mut names = BTreeSet::new();
        for (index, monitor) in monitors.iter().enumerate() {
            let path = format!("{PATH}[{index}]");
            if !is_connector(&monitor.name) {
                let message = format!(
                    "\"{}\" can't be the name of a monitor's connector.",
                    monitor.name
                );
                self.report(
                    Diagnostic::error("invalid_name", &format!("{path}.name"), message)
                        .fix("Use a name like \"DP-1\". Run \"ls /sys/class/drm\" to list them."),
                );
            } else if !names.insert(&monitor.name) {
                let message = format!("{} is set up twice.", monitor.name);
                self.report(
                    Diagnostic::error("duplicate_name", &format!("{path}.name"), message)
                        .fix("Keep one of them."),
                );
            }
            self.require(
                monitor.refresh_hz.is_none() || monitor.resolution.is_some(),
                &format!("{path}.resolution"),
                "A refresh rate needs a resolution.",
                "Set the resolution too, like \"2560x1440\".",
            );
        }
        if monitors
            .iter()
            .filter(|monitor| monitor.primary == Some(true))
            .count()
            > 1
        {
            self.report(
                Diagnostic::error(
                    "conflict",
                    PATH,
                    "Only 1 monitor can be the main one.".to_owned(),
                )
                .fix("Set \"primary\" for one of them."),
            );
        }
        let has_more = monitors
            .iter()
            .any(|monitor| monitor.refresh_hz.is_some() || monitor.scale.is_some());
        let desktop = self.config.desktop.as_ref();
        let environments = desktop.and_then(|desktop| desktop.environments.as_deref());
        let is_on_xorg = environments
            .unwrap_or_default()
            .iter()
            .any(|one| ON_XORG.contains(one));
        if has_more && is_on_xorg {
            self.report(
                Diagnostic::warning(
                    "monitor_option_unused",
                    PATH,
                    "Desktops on Xorg choose the refresh rate and the scale themselves.".to_owned(),
                )
                .fix("Change them in the desktop's own settings."),
            );
        }
    }
}
