//! Graphics drivers.

use super::Checker;
use crate::{
    config::{
        hardware::{ComputePlatform, GpuDriver, Graphics, GraphicsPolicy, HybridGraphics},
        system::DistroName,
    },
    detect::{Gpu, GpuVendor, Hardware},
    diagnostic::Diagnostic,
    resolve::{CURRENT_NVIDIA_BRANCH, GraphicsDriver, NvidiaGeneration},
};

impl Checker<'_> {
    pub(super) fn graphics(&mut self) {
        let Some(graphics) = &self.config.graphics else {
            return;
        };
        self.gpu_choices(graphics);
        for driver in &self.resolved.graphics {
            self.driver(driver);
        }
        self.nouveau_beside_nvidia();
        self.hybrid(graphics);
        if graphics.policy == Some(GraphicsPolicy::OpenSource) {
            self.open_source_only(graphics);
        }
        self.compute(graphics);
        if self.resolved.hardware.is_none() && graphics.gpus.is_none() {
            self.report(
                Diagnostic::warning(
                    "graphics_not_detected",
                    "graphics",
                    "The plan has no graphics drivers, because the target computer's graphics card isn't known.".to_owned(),
                )
                .fix("Run tuxsculpt on that computer, or choose a driver in \"graphics.gpus\"."),
            );
        }
    }

    /// Checks that a laptop's card can be turned off, or used for everything.
    fn hybrid(&mut self, graphics: &Graphics) {
        const PATH: &str = "graphics.hybrid";
        let is_for_nvidia =
            |driver: &GraphicsDriver| driver.is_nvidia() || driver.driver == GpuDriver::Nouveau;
        let has_nvidia = self.resolved.graphics.iter().any(is_for_nvidia);
        let is_known = self.resolved.hardware.is_some() || graphics.gpus.is_some();
        match graphics.hybrid {
            Some(HybridGraphics::Integrated) if has_nvidia => self.report(
                Diagnostic::error(
                    "conflict",
                    PATH,
                    "The config turns off the NVIDIA card, and also installs its driver.".to_owned(),
                )
                .fix("Remove the NVIDIA card from \"graphics.gpus\", or set this to \"offload\"."),
            ),
            Some(HybridGraphics::Integrated) if self.has_only_nvidia() => self.report(
                Diagnostic::error(
                    "gpu_not_found",
                    PATH,
                    "This computer only has an NVIDIA card, so turning it off would leave no picture.".to_owned(),
                )
                .fix("Remove this option."),
            ),
            Some(HybridGraphics::Dedicated) if is_known && !has_nvidia => self.report(
                Diagnostic::error(
                    "gpu_not_found",
                    PATH,
                    "There's no NVIDIA card to use for every app.".to_owned(),
                )
                .fix("Remove this option, or choose the card's driver in \"graphics.gpus\"."),
            ),
            _ => {}
        }
    }

    fn has_only_nvidia(&self) -> bool {
        let hardware = self.resolved.hardware.as_ref();
        hardware.is_some_and(|hardware| {
            !hardware.gpus.is_empty()
                && hardware
                    .gpus
                    .iter()
                    .all(|gpu| gpu.vendor == GpuVendor::Nvidia)
        })
    }

    /// Checks that each choice matches a card, and that no card is chosen twice.
    fn gpu_choices(&mut self, graphics: &Graphics) {
        let choices = graphics.gpus.as_deref().unwrap_or_default();
        for (index, choice) in choices.iter().enumerate() {
            let path = format!("graphics.gpus[{index}].match");
            let name = choice.matches.as_str();
            if choices[..index]
                .iter()
                .any(|other| other.matches == choice.matches)
            {
                self.report(
                    Diagnostic::error(
                        "duplicate_gpu",
                        &path,
                        format!("2 drivers are set for \"{name}\"."),
                    )
                    .fix("Keep one of them."),
                );
            }
            if let Some(hardware) = &self.resolved.hardware
                && !hardware.gpus.iter().any(|gpu| matches(gpu, name))
            {
                self.report(
                    Diagnostic::error(
                        "gpu_not_found",
                        &path,
                        format!("This computer has no \"{name}\" graphics card."),
                    )
                    .fix(found_cards(hardware)),
                );
            }
        }
    }

    fn driver(&mut self, driver: &GraphicsDriver) {
        // Only Ubuntu packages more than the current series.
        if driver.is_nvidia()
            && driver.branch != CURRENT_NVIDIA_BRANCH
            && self.distro != DistroName::Ubuntu
        {
            self.report(
                Diagnostic::error(
                    "branch_unavailable",
                    &driver.field.replace(".driver", ".branch"),
                    format!(
                        "{} doesn't package NVIDIA driver {}.",
                        self.distro, driver.branch
                    ),
                )
                .fix("Use \"current\"."),
            );
        }
        let Some(gpu) = &driver.gpu else {
            return;
        };
        if let Some(instead) = self.better_driver(gpu, driver.driver) {
            self.report(
                Diagnostic::error(
                    "driver_does_not_support_gpu",
                    &driver.field,
                    format!(
                        "The chosen driver doesn't support the graphics card {}.",
                        gpu.pci_id
                    ),
                )
                .fix(format!(
                    "Set the driver to \"{instead}\" for this card in \"graphics.gpus\"."
                )),
            );
        }
    }

    /// NVIDIA's driver and Nouveau both claim every NVIDIA card, and Debian's and Ubuntu's NVIDIA
    /// packages block Nouveau, so a card set to Nouveau beside one with NVIDIA's driver may get no
    /// driver.
    fn nouveau_beside_nvidia(&mut self) {
        if !self.resolved.graphics.iter().any(GraphicsDriver::is_nvidia) {
            return;
        }
        let problems: Vec<_> = self
            .resolved
            .graphics
            .iter()
            .filter(|driver| driver.driver == GpuDriver::Nouveau)
            .map(|driver| {
                Diagnostic::error(
                    "nouveau_beside_nvidia",
                    &driver.field,
                    "NVIDIA's driver would take this card from Nouveau, or block Nouveau, so it could end up with no driver.".to_owned(),
                )
                .fix("Use NVIDIA's driver for every NVIDIA card, or \"nouveau\" for every one.")
            })
            .collect();
        for problem in problems {
            self.report(problem);
        }
    }

    /// Returns the driver to use instead, when `driver` doesn't support the GPU.
    fn better_driver(&self, gpu: &Gpu, driver: GpuDriver) -> Option<&'static str> {
        if driver == GpuDriver::None {
            return None;
        }
        if gpu.vendor != GpuVendor::Nvidia {
            return (driver != GpuDriver::Mesa).then_some("mesa");
        }
        let generation = NvidiaGeneration::from_pci_id(&gpu.pci_id)?;
        let is_too_new = generation.is_too_new_for(self.distro);
        match (driver, generation) {
            (GpuDriver::Mesa, _)
            | (GpuDriver::NvidiaOpen | GpuDriver::NvidiaProprietary, NvidiaGeneration::Legacy) => {
                Some("nouveau")
            }
            (GpuDriver::NvidiaOpen | GpuDriver::NvidiaProprietary, _) if is_too_new => {
                Some("nouveau")
            }
            (GpuDriver::NvidiaOpen, NvidiaGeneration::MaxwellToVolta) => Some("nvidia-proprietary"),
            (GpuDriver::NvidiaProprietary, NvidiaGeneration::BlackwellOrNewer) => {
                Some("nvidia-open")
            }
            _ => None,
        }
    }

    fn open_source_only(&mut self, graphics: &Graphics) {
        if graphics
            .compute
            .iter()
            .flatten()
            .any(|&platform| platform == ComputePlatform::Cuda)
        {
            self.report(
                Diagnostic::error(
                    "not_open_source",
                    "graphics.compute",
                    "CUDA needs NVIDIA's own driver, and the policy only allows open-source ones."
                        .to_owned(),
                )
                .fix("Remove \"cuda\", or set \"policy\" to \"proprietary\"."),
            );
        }
        for driver in &self.resolved.graphics {
            if driver.is_nvidia() {
                self.report(
                    Diagnostic::error(
                        "not_open_source",
                        &driver.field,
                        "This driver has proprietary parts, and the policy only allows open-source ones.".to_owned(),
                    )
                    .fix("Use \"nouveau\", or set \"policy\" to \"auto\"."),
                );
            }
        }
    }

    /// Checks that each GPU computing platform has the card it needs. Without the computer, the
    /// drivers in `graphics.gpus` still show whether CUDA has NVIDIA's own driver: on Fedora,
    /// CUDA only comes with that driver, so without it nothing would be installed.
    fn compute(&mut self, graphics: &Graphics) {
        let hardware = self.resolved.hardware.as_ref();
        let are_drivers_known = hardware.is_some() || graphics.gpus.is_some();
        let is_open_source = graphics.policy == Some(GraphicsPolicy::OpenSource);
        let has_vendor = |vendor| {
            hardware.is_none_or(|hardware| hardware.gpus.iter().any(|gpu| gpu.vendor == vendor))
        };
        for platform in graphics.compute.iter().flatten() {
            let (is_supported, needs) = match platform {
                // `open_source_only` already explains why CUDA can't be used.
                ComputePlatform::Cuda => (
                    is_open_source
                        || !are_drivers_known
                        || self.resolved.graphics.iter().any(GraphicsDriver::is_nvidia),
                    "CUDA needs an NVIDIA card with NVIDIA's own driver.",
                ),
                ComputePlatform::Rocm => (has_vendor(GpuVendor::Amd), "ROCm needs an AMD card."),
                ComputePlatform::Oneapi => {
                    (has_vendor(GpuVendor::Intel), "oneAPI needs an Intel card.")
                }
                ComputePlatform::Opencl => (true, ""),
            };
            if is_supported {
                continue;
            }
            let fix = hardware.map_or_else(
                || {
                    "Remove it from the list, or choose NVIDIA's own driver in \"graphics.gpus\"."
                        .to_owned()
                },
                |hardware| format!("Remove it from the list. {}", found_cards(hardware)),
            );
            self.report(
                Diagnostic::error("compute_needs_gpu", "graphics.compute", needs.to_owned())
                    .fix(fix),
            );
        }
    }
}

fn matches(gpu: &Gpu, name: &str) -> bool {
    gpu.pci_id == name
        || match gpu.vendor {
            GpuVendor::Amd => name == "amd",
            GpuVendor::Intel => name == "intel",
            GpuVendor::Nvidia => name == "nvidia",
            GpuVendor::Other => false,
        }
}

fn found_cards(hardware: &Hardware) -> String {
    if hardware.gpus.is_empty() {
        return "This computer has no graphics card.".to_owned();
    }
    let ids: Vec<_> = hardware
        .gpus
        .iter()
        .map(|gpu| gpu.pci_id.as_str())
        .collect();
    format!("This computer has {}.", ids.join(", "))
}
