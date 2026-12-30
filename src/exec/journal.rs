//! Remembers which steps are done, so that an interrupted install can continue.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use super::{Failure, command::Files, private_file};
use crate::{
    catalog::CATALOG_VERSION,
    config::Config,
    detect::Hardware,
    migrate::{self, FORMAT},
    plan::{Action, Plan},
};

pub(super) const FILE_NAME: &str = "journal.json";

/// The partitions that were created. Names like `/dev/sda1` can change, but these IDs can't.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Layout {
    /// Partition UUID by the partition's name in the plan. Combined disks add a number to the name,
    /// from the second one on.
    pub(super) partitions: BTreeMap<String, String>,
}

impl Layout {
    /// Adds the partition called `name` on the disk with this position in an array, from 0.
    pub(super) fn add(&mut self, name: &str, disk: usize, id: &str) {
        self.partitions.insert(copy_name(name, disk), id.to_owned());
    }

    /// Returns the IDs of the partitions called `name`, 1 for each disk.
    pub(super) fn copies(&self, name: &str) -> impl Iterator<Item = &str> {
        (0..).map_while(move |disk| Some(self.partitions.get(&copy_name(name, disk))?.as_str()))
    }
}

fn copy_name(name: &str, disk: usize) -> String {
    if disk == 0 {
        return name.to_owned();
    }
    format!("{name}#{}", disk + 1)
}

/// What an install did so far, and everything needed to make the same plan again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Journal {
    format: u32,
    catalog_version: u32,
    pub(super) version: String,
    pub(super) plan_id: String,
    /// The day of the plan. Some checks depend on it.
    pub(super) date: Date,
    /// Without password hashes.
    pub(super) config: Config,
    /// Whether the config had password hashes, so that the plan can't be made without them.
    pub(super) had_hashes: bool,
    /// The computer before anything was changed.
    pub(super) hardware: Option<Hardware>,
    layout: Layout,
    /// The IDs of the finished steps.
    pub(super) done: Vec<String>,
    /// The files that those steps wrote.
    #[serde(default)]
    pub(super) files: Files,
    #[serde(skip)]
    folders: Vec<PathBuf>,
}

impl Journal {
    pub(super) fn new(
        plan_id: &str,
        date: Date,
        config: &Config,
        hardware: Option<Hardware>,
    ) -> Self {
        let kept = config.without_password_hashes();
        Self {
            format: FORMAT,
            catalog_version: CATALOG_VERSION,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            plan_id: plan_id.to_owned(),
            date,
            had_hashes: kept != *config,
            config: kept,
            hardware,
            layout: Layout::default(),
            done: Vec::new(),
            files: Files::new(),
            folders: Vec::new(),
        }
    }

    /// Reads the journal in `folder`. Returns `None` when there isn't one.
    pub(super) fn read(folder: &Path) -> io::Result<Option<Self>> {
        match fs::read_to_string(folder.join(FILE_NAME)) {
            Ok(text) => {
                let mut journal = serde_json::from_str(&text)?;
                migrate::update(&mut journal);
                Ok(Some(serde_json::from_value(journal)?))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Keeps the journal in `folder` too, from now on.
    pub(super) fn add_folder(&mut self, folder: &Path) -> io::Result<()> {
        self.folders.push(folder.to_owned());
        self.save()
    }

    pub(super) fn remove_folder(&mut self, folder: &Path) {
        self.folders.retain(|kept| kept != folder);
    }

    /// Remembers the partitions that were created. They're saved with the step that did it.
    pub(super) fn set_layout(&mut self, layout: &Layout) {
        self.layout.clone_from(layout);
    }

    /// Returns whether these are the partitions that were created.
    pub(super) fn has_layout(&self, layout: &Layout) -> bool {
        self.layout == *layout
    }

    /// Returns whether the new system uses the partition with this ID.
    pub(super) fn has_partition(&self, id: &str) -> bool {
        self.layout
            .partitions
            .values()
            .any(|partition| partition == id)
    }

    pub(super) fn is_done(&self, step: &str) -> bool {
        self.done.iter().any(|done| done == step)
    }

    /// Formats and mounts again when the base system wasn't finished. A part of it can't be
    /// repaired, and nothing else is on these filesystems yet.
    pub(super) fn restart_base_system(&mut self, plan: &Plan) {
        let mut steps = plan.steps.iter();
        let is_unfinished = steps
            .any(|step| matches!(step.action, Action::Bootstrap { .. }) && !self.is_done(&step.id));
        if !is_unfinished {
            return;
        }
        for step in &plan.steps {
            if matches!(step.action, Action::Format { .. } | Action::Mount) {
                self.done.retain(|done| *done != step.id);
            }
        }
    }

    /// Makes steps run again.
    pub(super) fn forget(&mut self, is_forgotten: impl Fn(&str) -> bool) {
        self.done.retain(|step| !is_forgotten(step));
    }

    pub(super) fn finish(&mut self, step: &str) -> io::Result<()> {
        self.done.push(step.to_owned());
        self.save()
    }

    pub(super) fn save(&self) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        self.folders
            .iter()
            .try_for_each(|folder| private_file::write(&folder.join(FILE_NAME), &text))
    }
}

/// Without the journal, the install couldn't be continued.
pub(super) fn not_saved(error: &io::Error) -> Failure {
    Failure::problem(
        "journal_not_saved",
        format!("Couldn't save what's done so far: {error}."),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::resolved;

    #[test]
    fn survives_a_round_trip_without_hashes() {
        let hash = "$6$abcdefgh$0123456789012345678901234567890";
        let accounts = json!([{ "name": "ana", "password_hash": hash }]);
        let config = resolved(&json!({ "users": { "accounts": accounts } })).config;
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(Journal::read(folder.path()).unwrap(), None);
        let mut journal = Journal::new("abc", jiff::civil::date(2026, 12, 18), &config, None);
        journal.add_folder(folder.path()).unwrap();
        journal.finish("disk.partition").unwrap();
        let read = Journal::read(folder.path()).unwrap().unwrap();
        assert!(read.is_done("disk.partition") && !read.is_done("disk.format"));
        assert_eq!(read.plan_id, "abc");
        assert!(read.had_hashes);
        let text = fs::read_to_string(folder.path().join(FILE_NAME)).unwrap();
        assert!(!text.contains(hash));
    }

    #[test]
    fn a_removed_folder_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let config = resolved(&json!({})).config;
        let mut journal = Journal::new("abc", jiff::civil::date(2026, 12, 18), &config, None);
        journal.add_folder(folder.path()).unwrap();
        journal.remove_folder(folder.path());
        journal.finish("disk.unmount").unwrap();
        let read = Journal::read(folder.path()).unwrap().unwrap();
        assert_eq!(read.done, [""; 0]);
    }
}
