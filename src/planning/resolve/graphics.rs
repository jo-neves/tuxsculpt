//! Chooses a driver for each GPU.

use crate::{
    config::{
        Config,
        hardware::{Gpu as GpuConfig, GpuDriver, GraphicsPolicy, HybridGraphics},
        system::DistroName,
    },
    detect::{Gpu, GpuVendor, Hardware},
};

/// The NVIDIA driver series that `current` means on distros that package several. It supports every
/// card from GTX 900 to RTX 50.
pub const CURRENT_NVIDIA_BRANCH: &str = "580";

/// The driver for a GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsDriver {
    /// The GPU. `None` when the config names one that wasn't detected.
    pub gpu: Option<Gpu>,
    /// The driver.
    pub driver: GpuDriver,
    /// The driver series.
    pub branch: String,
    /// The config field that chose it.
    pub field: String,
}

impl GraphicsDriver {
    /// Returns whether this is one of NVIDIA's own drivers.
    #[must_use]
    pub fn is_nvidia(&self) -> bool {
        matches!(
            self.driver,
            GpuDriver::NvidiaOpen | GpuDriver::NvidiaProprietary
        )
    }
}

/// Which of NVIDIA's own drivers support a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaGeneration {
    /// GTX 700 and older. No current driver supports it.
    Legacy,
    /// GTX 900 to Volta. Needs the proprietary kernel module.
    MaxwellToVolta,
    /// GTX 16, RTX 20, RTX 30 and RTX 40. Works with both kernel modules.
    TuringToAda,
    /// RTX 50 and newer. Needs the open kernel module.
    BlackwellOrNewer,
}

impl NvidiaGeneration {
    /// Reads the generation from a PCI ID such as `10de:2684`. NVIDIA numbers its cards in order.
    #[must_use]
    pub fn from_pci_id(pci_id: &str) -> Option<Self> {
        let device = u16::from_str_radix(pci_id.strip_prefix("10de:")?, 16).ok()?;
        Some(match device {
            0..0x1340 => Self::Legacy,
            0x1340..0x1e00 => Self::MaxwellToVolta,
            0x1e00..0x2b00 => Self::TuringToAda,
            0x2b00.. => Self::BlackwellOrNewer,
        })
    }

    /// Returns whether the distro's NVIDIA driver is older than the card. Debian 13 ships driver
    /// 550, which is older than RTX 50.
    #[must_use]
    pub fn is_too_new_for(self, distro: DistroName) -> bool {
        distro == DistroName::Debian && self == Self::BlackwellOrNewer
    }
}

pub(super) fn drivers(
    config: &Config,
    distro: DistroName,
    hardware: Option<&Hardware>,
) -> Vec<GraphicsDriver> {
    let Some(graphics) = &config.graphics else {
        return Vec::new();
    };
    let chosen = graphics.gpus.as_deref().unwrap_or_default();
    let Some(hardware) = hardware else {
        return chosen
            .iter()
            .enumerate()
            .map(|(index, choice)| from_config(index, choice, None))
            .collect();
    };
    let policy = graphics.policy.unwrap_or(GraphicsPolicy::Auto);
    let is_used = |gpu: &&Gpu| {
        graphics.hybrid != Some(HybridGraphics::Integrated)
            || gpu.vendor != GpuVendor::Nvidia
            // Validation says that the config asks for both.
            || choice_for(gpu, chosen).is_some()
    };
    let detected = hardware.gpus.iter().filter(is_used).map(|gpu| {
        choice_for(gpu, chosen).map_or_else(
            || GraphicsDriver {
                gpu: Some(gpu.clone()),
                driver: from_policy(gpu, policy, distro, config),
                branch: CURRENT_NVIDIA_BRANCH.to_owned(),
                field: "graphics.policy".to_owned(),
            },
            |(index, choice)| from_config(index, choice, Some(gpu.clone())),
        )
    });
    detected.collect()
}

/// Returns the config's choice for a GPU. An exact PCI ID wins over a vendor name.
fn choice_for<'a>(gpu: &Gpu, choices: &'a [GpuConfig]) -> Option<(usize, &'a GpuConfig)> {
    let find = |name: &str| {
        choices
            .iter()
            .enumerate()
            .find(|(_, choice)| choice.matches.as_str() == name)
    };
    find(&gpu.pci_id).or_else(|| find(vendor_name(gpu.vendor)?))
}

fn vendor_name(vendor: GpuVendor) -> Option<&'static str> {
    match vendor {
        GpuVendor::Amd => Some("amd"),
        GpuVendor::Intel => Some("intel"),
        GpuVendor::Nvidia => Some("nvidia"),
        GpuVendor::Other => None,
    }
}

fn from_config(index: usize, choice: &GpuConfig, gpu: Option<Gpu>) -> GraphicsDriver {
    let branch = choice
        .branch
        .as_deref()
        .filter(|&branch| branch != "current")
        .unwrap_or(CURRENT_NVIDIA_BRANCH);
    GraphicsDriver {
        gpu,
        driver: choice.driver,
        branch: branch.to_owned(),
        field: format!("graphics.gpus[{index}].driver"),
    }
}

fn from_policy(
    gpu: &Gpu,
    policy: GraphicsPolicy,
    distro: DistroName,
    config: &Config,
) -> GpuDriver {
    if gpu.vendor != GpuVendor::Nvidia {
        return GpuDriver::Mesa;
    }
    let can_use_nvidia = match distro {
        DistroName::Alpine => false,
        DistroName::Gentoo => !super::is_musl(config, distro),
        DistroName::Fedora => config.allows_repo("rpmfusion"),
        DistroName::Arch | DistroName::Debian | DistroName::Ubuntu => true,
    };
    let generation = NvidiaGeneration::from_pci_id(&gpu.pci_id);
    let use_nvidia = match policy {
        GraphicsPolicy::OpenSource => false,
        GraphicsPolicy::Auto => {
            can_use_nvidia && !generation.is_some_and(|card| card.is_too_new_for(distro))
        }
        // Validation explains it when the distro can't.
        GraphicsPolicy::Proprietary => true,
    };
    if !use_nvidia {
        return GpuDriver::Nouveau;
    }
    match generation {
        // Debian's open module doesn't compile on its kernel, so its closed one is used instead.
        Some(NvidiaGeneration::TuringToAda) if distro == DistroName::Debian => {
            GpuDriver::NvidiaProprietary
        }
        Some(NvidiaGeneration::TuringToAda | NvidiaGeneration::BlackwellOrNewer) => {
            GpuDriver::NvidiaOpen
        }
        Some(NvidiaGeneration::MaxwellToVolta) => GpuDriver::NvidiaProprietary,
        Some(NvidiaGeneration::Legacy) | None => GpuDriver::Nouveau,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nvidia(pci_id: &str) -> Gpu {
        Gpu {
            vendor: GpuVendor::Nvidia,
            pci_id: pci_id.to_owned(),
        }
    }

    fn choice(distro: DistroName, pci_id: &str, policy: GraphicsPolicy) -> GpuDriver {
        let config: Config = serde_json::from_str("{}").unwrap();
        from_policy(&nvidia(pci_id), policy, distro, &config)
    }

    #[test]
    fn debian_uses_the_closed_module_because_its_open_one_does_not_compile() {
        // 10de:2684 is an RTX 4090, which works with both modules elsewhere.
        for policy in [GraphicsPolicy::Auto, GraphicsPolicy::Proprietary] {
            assert_eq!(
                choice(DistroName::Debian, "10de:2684", policy),
                GpuDriver::NvidiaProprietary,
                "{policy:?}"
            );
        }
        assert_eq!(
            choice(DistroName::Ubuntu, "10de:2684", GraphicsPolicy::Auto),
            GpuDriver::NvidiaOpen
        );
    }
}
