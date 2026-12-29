//! What the PCI devices of a computer say about it.

use super::{Gpu, GpuVendor};

/// PCI class of every display controller.
const DISPLAY_CLASS: &str = "03";
/// PCI ID of the controller in Apple's T2 chip.
const APPLE_T2: (&str, &str) = ("106b", "1801");
/// Broadcom's PCI ID.
const BROADCOM: &str = "14e4";
/// Broadcom's Wi-Fi chips in Macs that no driver in Linux works with, or only one that needs
/// firmware that distros can't ship.
const CLOSED_WIFI: [&str; 4] = ["4328", "432b", "4331", "43a0"];
/// The `FaceTime` HD camera, which isn't connected over USB like the older ones.
const FACETIME_CAMERA: &str = "1570";

/// A PCI device. Everything is in lowercase hexadecimal, without `0x`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PciDevice {
    /// Starts with 2 digits for the kind of device.
    pub(super) class: String,
    pub(super) vendor: String,
    pub(super) device: String,
}

/// Returns the graphics cards.
pub(super) fn gpus(devices: &[PciDevice]) -> Vec<Gpu> {
    devices
        .iter()
        .filter(|pci| pci.class.starts_with(DISPLAY_CLASS))
        .map(|pci| Gpu {
            vendor: match pci.vendor.as_str() {
                "1002" => GpuVendor::Amd,
                "8086" => GpuVendor::Intel,
                "10de" => GpuVendor::Nvidia,
                _ => GpuVendor::Other,
            },
            pci_id: format!("{}:{}", pci.vendor, pci.device),
        })
        .collect()
}

pub(super) fn has_apple_t2(devices: &[PciDevice]) -> bool {
    devices
        .iter()
        .any(|pci| (pci.vendor.as_str(), pci.device.as_str()) == APPLE_T2)
}

/// Returns whether the Wi-Fi only works with Broadcom's own driver.
pub(super) fn has_closed_wifi(devices: &[PciDevice]) -> bool {
    devices
        .iter()
        .any(|pci| pci.vendor == BROADCOM && CLOSED_WIFI.contains(&pci.device.as_str()))
}

pub(super) fn has_facetime_camera(devices: &[PciDevice]) -> bool {
    devices
        .iter()
        .any(|pci| pci.vendor == BROADCOM && pci.device == FACETIME_CAMERA)
}
