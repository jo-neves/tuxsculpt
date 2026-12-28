//! Which systems start while Secure Boot is on.

use super::GraphicsDriver;
use crate::{
    config::{
        Config,
        system::{Bootloader, DistroName, Firmware, KernelBuild, SecureBoot},
    },
    detect::Hardware,
};

/// The kernels that a distro signs itself, by their source.
const SIGNED_KERNELS: [&str; 2] = ["official", "backports"];

/// Returns what the config gets when it doesn't mention Secure Boot: the distro's signed files on a
/// computer where it's on, as long as everything that has to start is signed.
pub(super) fn default(
    config: &Config,
    (distro, loader, firmware): (DistroName, Bootloader, Firmware),
    graphics: &[GraphicsDriver],
    hardware: Option<&Hardware>,
) -> Option<SecureBoot> {
    let is_on = hardware.is_some_and(|hardware| hardware.secure_boot == Some(true));
    let starts = is_on
        && distro.has_signed_files()
        && loader == Bootloader::Grub
        && firmware == Firmware::Uefi
        && unsigned(config, distro, graphics).is_none();
    starts.then_some(SecureBoot::Shim)
}

/// A part of the system that Secure Boot would block, because the distro didn't sign it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unsigned {
    /// The config field it comes from.
    pub(crate) field: String,
    /// What it is, to start a sentence with.
    pub(crate) name: &'static str,
}

/// Returns the first part of the system that the distro didn't sign.
pub(super) fn unsigned(
    config: &Config,
    distro: DistroName,
    graphics: &[GraphicsDriver],
) -> Option<Unsigned> {
    let kernel = config.kernel.as_ref();
    if kernel.is_some_and(|kernel| kernel.build == Some(KernelBuild::Source)) {
        return Some(Unsigned {
            field: "kernel.build".to_owned(),
            name: "A kernel you compile",
        });
    }
    let source = kernel.and_then(|kernel| kernel.source.as_ref());
    if source.is_some_and(|source| !SIGNED_KERNELS.contains(&source.as_str())) {
        return Some(Unsigned {
            field: "kernel.source".to_owned(),
            name: "This kernel",
        });
    }
    let hardware = config.hardware.as_ref();
    if hardware.is_some_and(|hardware| hardware.surface == Some(true)) {
        return Some(Unsigned {
            field: "hardware.surface".to_owned(),
            name: "The Surface kernel",
        });
    }
    // Only Ubuntu signs NVIDIA's modules. The others compile them on the computer.
    let nvidia = graphics.iter().find(|driver| driver.is_nvidia());
    let nvidia = nvidia.filter(|_| distro != DistroName::Ubuntu)?;
    Some(Unsigned {
        field: nvidia.field.clone(),
        name: "NVIDIA's driver",
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::resolve::{Resolved, resolve};

    /// Resolves a config for a computer with Secure Boot on or off.
    fn resolved(distro: &str, changes: &Value, is_on: bool) -> Resolved {
        let mut config = json!({
            "distro": { "name": distro },
            "disk": { "target": "/dev/disk/by-id/x" },
        });
        json_patch::merge(&mut config, changes);
        let config: Config = serde_json::from_value(config).unwrap();
        let hardware: Hardware = serde_json::from_value(json!({
            "cpu": { "architecture": "x86_64", "threads": 4 },
            "firmware": "uefi",
            "secure_boot": is_on,
            "tpm2": false,
            "apple_t2": false,
            "gpus": [{ "vendor": "nvidia", "pci_id": "10de:2684", "name": null }],
            "disks": [{
                "path": "/dev/sda",
                "ids": ["/dev/disk/by-id/x"],
                "size_bytes": 200_u64 << 30,
                "removable": false,
                "partitions": [],
            }],
        }))
        .unwrap();
        resolve(&config, Some(&hardware)).unwrap()
    }

    fn chosen(distro: &str, changes: &Value, is_on: bool) -> Option<SecureBoot> {
        resolved(distro, changes, is_on)
            .config
            .boot
            .unwrap()
            .secure_boot
    }

    #[test]
    fn the_distros_signed_files_are_used_where_secure_boot_is_on() {
        for distro in ["debian", "ubuntu", "fedora"] {
            assert_eq!(
                chosen(distro, &json!({}), true),
                Some(SecureBoot::Shim),
                "{distro}"
            );
            assert_eq!(chosen(distro, &json!({}), false), None, "{distro}");
        }
        for distro in ["arch", "alpine"] {
            assert_eq!(chosen(distro, &json!({}), true), None, "{distro}");
        }
        assert!(resolved("debian", &json!({}), true).has("boot.secure_boot.shim"));
    }

    #[test]
    fn an_explicit_choice_stays() {
        let none = json!({ "boot": { "secure_boot": "none" } });
        assert_eq!(chosen("debian", &none, true), Some(SecureBoot::None));
    }

    #[test]
    fn nothing_is_chosen_for_a_system_with_unsigned_parts() {
        for changes in [
            json!({ "boot": { "loader": "systemd-boot" } }),
            json!({ "boot": { "firmware": "bios" } }),
            json!({ "kernel": { "source": "xanmod" } }),
            json!({ "hardware": { "surface": true } }),
            json!({ "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-proprietary" }] } }),
        ] {
            assert_eq!(chosen("debian", &changes, true), None, "{changes}");
        }
        let nvidia =
            json!({ "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] } });
        assert_eq!(chosen("ubuntu", &nvidia, true), Some(SecureBoot::Shim));
        let backports = json!({ "kernel": { "source": "backports" } });
        assert_eq!(chosen("debian", &backports, true), Some(SecureBoot::Shim));
    }
}
