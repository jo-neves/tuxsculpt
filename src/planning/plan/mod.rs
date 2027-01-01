//! Turns a config into the ordered steps that install it. Planning changes nothing and needs no
//! root access.

mod action;
mod change;
mod layout;
mod packages;
mod review;
mod steps;
mod upgrades;

use std::collections::BTreeMap;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    catalog::CATALOG_VERSION, config::Config, detect::Hardware, diagnostic::Diagnostic,
    resolve::resolve, validate::validate,
};

pub use self::action::{Action, Manager, PartitionChange, PasswordSource, Phase, PlannedPartition};
pub use self::change::{
    Applied, Change, Recorded, change, installed_by_asahi, restore, undo, upgrade,
};
#[cfg(target_os = "linux")]
pub(crate) use self::change::{
    COMPILED_KERNEL, GIT_STEP, is_named, may_create_ssh_key, takes_snapshots, uses_timeshift,
};
pub(crate) use self::change::{USE_UPGRADE, changed_options};
pub(crate) use self::layout::KERNELS;
pub use self::review::{
    AffectedDisk, AffectedPartition, CodeKind, Need, NeedKind, PartitionFate, RunsCode,
};

/// What a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Installing a system.
    Install,
    /// Changing the system that's running.
    Manage,
}

/// Everything an install or a change would do.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    /// Whether it installs a system or changes this one.
    pub mode: Mode,
    /// Identifies exactly this plan. It changes when the config, the catalog, the disks or the
    /// steps do.
    pub plan_id: String,
    /// Version of the package catalog.
    pub catalog_version: u32,
    /// Whether existing data is erased, or may be when the disk isn't known.
    pub erases_data: bool,
    /// The disks it changes, with what's on them now. Empty when they aren't in this computer.
    pub disks: Vec<AffectedDisk>,
    /// What to do, in order. Empty when a system already is what the config asks for.
    pub steps: Vec<Step>,
    /// Code from outside the distro that it runs or installs.
    pub runs_code: Vec<RunsCode>,
    /// What to give `tuxsculpt` before it can start.
    pub needs: Vec<Need>,
    /// Things to know that don't stop the install.
    pub warnings: Vec<Diagnostic>,
}

#[cfg(target_os = "linux")]
impl Plan {
    /// Returns a plan for an installed system from what was recorded. It isn't shown to anyone, so it
    /// doesn't say again what the first one warned about.
    pub(crate) fn recorded(plan_id: &str, steps: &[Step], needs: &[Need]) -> Self {
        Self {
            mode: Mode::Manage,
            plan_id: plan_id.to_owned(),
            catalog_version: CATALOG_VERSION,
            erases_data: false,
            disks: Vec::new(),
            steps: steps.to_vec(),
            runs_code: Vec::new(),
            needs: needs.to_vec(),
            warnings: Vec::new(),
        }
    }
}

/// One thing to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// A stable name, such as `disk.partition`.
    pub id: String,
    /// When it runs.
    pub phase: Phase,
    /// What it does, for people.
    pub description: String,
    /// Whether it erases existing data.
    pub destroys_data: bool,
    /// What it does, for programs.
    pub action: Action,
}

impl Step {
    /// Returns a step that keeps existing data.
    fn new(phase: Phase, id: &str, description: String, action: Action) -> Self {
        Self {
            id: id.to_owned(),
            phase,
            description,
            destroys_data: false,
            action,
        }
    }
}

/// Plans an install. Hardware only counts when the config's target disk is in it. For a Mac with
/// Apple's own processor, it's what follows after Asahi's installer.
///
/// # Errors
///
/// Returns every problem found, including warnings, when at least one is an error.
pub fn plan(
    config: &Config,
    hardware: Option<&Hardware>,
    today: Date,
) -> Result<Plan, Vec<Diagnostic>> {
    let found = validate(config, hardware, today);
    tracing::debug!(problems = found.len(), "Checked the config");
    let resolved = resolve(config, hardware);
    let (false, Some(resolved)) = (found.iter().any(Diagnostic::is_error), resolved) else {
        return Err(found);
    };
    if let Some(hardware) = hardware.filter(|_| resolved.is_apple_silicon())
        && let Some(installed) = installed_by_asahi(config, hardware)
    {
        let edited = BTreeMap::new();
        return change(&installed, config, Some(hardware), &edited, today)
            .map(|change| change.plan);
    }
    let disks = review::affected_disks(&resolved);
    let erases_data = review::erases_data(&resolved, &disks);
    let steps = steps::steps(&resolved, erases_data);
    let runs_code = review::runs_code(&resolved);
    let needs = review::needs(&resolved, erases_data, &runs_code);
    let plan_id = plan_id(&resolved.config, &disks, &steps);
    tracing::debug!(
        plan_id,
        steps = steps.len(),
        erases_data,
        "Planned the install"
    );
    Ok(Plan {
        mode: Mode::Install,
        plan_id,
        catalog_version: CATALOG_VERSION,
        erases_data,
        disks,
        steps,
        runs_code,
        needs,
        warnings: found,
    })
}

/// Hashes what the user reviews, so a plan can be applied later only if nothing changed.
fn plan_id(config: &Config, disks: &[AffectedDisk], steps: &[Step]) -> String {
    let mut disks = disks.to_vec();
    for partition in disks.iter_mut().flat_map(|disk| &mut disk.partitions) {
        // It changes all the time in a system that runs.
        partition.used_bytes = None;
    }
    let reviewed = json!({
        "tool_version": env!("CARGO_PKG_VERSION"),
        "catalog_version": CATALOG_VERSION,
        "config": config,
        "disks": disks,
        "steps": steps,
    });
    crate::text::hex(&Sha256::digest(reviewed.to_string()))
}
