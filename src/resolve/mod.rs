//! Turns a config into concrete choices: defaults filled in, catalog entries looked up, and a
//! driver for each GPU. Validation and planning both start from this.

mod defaults;
mod graphics;
mod selection;

use crate::{
    catalog::Target,
    config::{
        Config,
        storage::Filesystem,
        system::{Bootloader, Init},
    },
    detect::Hardware,
};

pub use self::graphics::{CURRENT_NVIDIA_BRANCH, GraphicsDriver, NvidiaGeneration};
pub use self::selection::Selection;

/// A config with every choice made.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// The config with defaults filled in.
    pub config: Config,
    /// The computer it's installed on. `None` for disk images, and when the target disk isn't in
    /// this computer, because the config is then for another one.
    pub hardware: Option<Hardware>,
    /// The distro and release.
    pub target: Target,
    /// The init system.
    pub init: Init,
    /// The bootloader.
    pub loader: Bootloader,
    /// The root filesystem.
    pub filesystem: Filesystem,
    /// Everything to install from the catalog, including what other choices need.
    pub selections: Vec<Selection>,
    /// The driver for each GPU.
    pub graphics: Vec<GraphicsDriver>,
}

impl Resolved {
    /// Returns whether the target is a disk image instead of a disk.
    #[must_use]
    pub fn is_image(&self) -> bool {
        is_image(&self.config)
    }

    /// Returns whether a catalog entry was chosen.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.selections.iter().any(|selection| selection.key == key)
    }

    /// Returns whether a version manager installs this language, instead of the distro's packages.
    #[must_use]
    pub fn uses_version_manager(&self, selection: &Selection) -> bool {
        selection::uses_version_manager(&self.config, selection)
    }

    /// Returns whether the config allows a community repo.
    #[must_use]
    pub fn allows_repo(&self, id: &str) -> bool {
        defaults::allows_repo(&self.config, id)
    }
}

/// Makes every choice a config leaves open. Returns `None` when it doesn't name a distro, because
/// everything depends on that.
#[must_use]
pub fn resolve(config: &Config, hardware: Option<&Hardware>) -> Option<Resolved> {
    let distro = config.distro.as_ref()?.name?;
    let hardware = hardware
        .filter(|hardware| is_for(config, hardware))
        .cloned();
    let defaults = defaults::fill_in(config, distro, hardware.as_ref());
    let graphics = graphics::drivers(&defaults.config, distro, hardware.as_ref());
    let target = Target {
        distro,
        release: defaults.release,
        nvidia_branch: graphics
            .iter()
            .find(|driver| driver.is_nvidia())
            .map_or(CURRENT_NVIDIA_BRANCH, |driver| driver.branch.as_str())
            .to_owned(),
        firmware: defaults.firmware,
    };
    Some(Resolved {
        selections: selection::select(&defaults.config, distro, &graphics, hardware.as_ref()),
        config: defaults.config,
        hardware,
        target,
        init: defaults.init,
        loader: defaults.loader,
        filesystem: defaults.filesystem,
        graphics,
    })
}

fn is_image(config: &Config) -> bool {
    target_disk(config) == Some("image")
}

fn target_disk(config: &Config) -> Option<&str> {
    Some(config.disk.as_ref()?.target.as_ref()?.as_str())
}

/// Returns whether the config's target disk is in this computer.
fn is_for(config: &Config, hardware: &Hardware) -> bool {
    target_disk(config).is_some_and(|path| hardware.disk(path).is_some())
}
