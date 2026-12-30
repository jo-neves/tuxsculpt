//! What each change did to a system, for undoing it.

use std::{
    collections::BTreeMap,
    fs::{self, Permissions},
    io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{
    catalog::CATALOG_VERSION,
    exec::{
        journal::Journal,
        private_file,
        records::CHANGES,
        state::{Software, State},
        tracked::exists,
    },
    migrate::{self, FORMAT},
    plan::{self, Applied, Change, Need, Step},
};

const FILE_NAME: &str = "change.json";

/// One change. The journal next to it has the steps that are done and the files they wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    format: u32,
    /// The catalog that the change was planned with.
    pub(super) catalog_version: u32,
    pub(super) number: u32,
    pub(super) started: Timestamp,
    /// The change that this one undoes, together with every later one.
    pub(super) undoes: Option<u32>,
    pub(super) before: State,
    pub(super) after: Applied,
    /// What the change does. Kept, because going back can't be planned again halfway.
    pub(super) steps: Vec<Step>,
    pub(super) needs: Vec<Need>,
    /// What was installed and turned on right before.
    pub(super) software: Option<Software>,
    /// The snapshot from right before.
    pub(super) snapshot: Option<u32>,
    /// The snapshot from right after. `None` until the change is finished.
    pub(super) snapshot_after: Option<u32>,
    /// A digest of every package version right after.
    pub(super) versions: Option<String>,
    /// The services that were on and that the change turned off.
    pub(super) turned_off: Vec<String>,
    /// Settings that nothing uses anymore, and that stay because someone edited them.
    pub(super) kept: Vec<String>,
    /// The repos that an upgrade turned off, because they have nothing for the new release.
    #[serde(default)]
    pub(super) turned_off_repos: Vec<String>,
    /// Whether it may have installed packages of another release.
    #[serde(default)]
    pub(super) has_new_release: bool,
}

/// What to put back: a copy of each file, or `None` for a file that wasn't there.
pub(super) type Originals = BTreeMap<String, Option<PathBuf>>;

impl Record {
    /// Returns whether the change creates an SSH key if there is none.
    pub(super) fn may_create_ssh_key(&self) -> bool {
        // Undoing never asks for a passphrase.
        self.undoes.is_none()
            && plan::may_create_ssh_key(&self.before.applied.config, &self.after.config)
    }

    pub(super) fn new(number: u32, undoes: Option<u32>, before: State, change: &Change) -> Self {
        Self {
            format: FORMAT,
            catalog_version: CATALOG_VERSION,
            number,
            started: Timestamp::now(),
            undoes,
            before,
            after: change.applied.clone(),
            steps: change.plan.steps.clone(),
            needs: change.plan.needs.clone(),
            software: None,
            snapshot: None,
            snapshot_after: None,
            versions: None,
            turned_off: Vec::new(),
            kept: Vec::new(),
            turned_off_repos: Vec::new(),
            has_new_release: false,
        }
    }

    /// Returns the folder with all changes of the system in `root`.
    pub(super) fn all(root: &Path) -> PathBuf {
        root.join(CHANGES)
    }

    /// Returns where the change `number` of the system in `root` is.
    pub(super) fn folder(root: &Path, number: u32) -> PathBuf {
        root.join(CHANGES).join(number.to_string())
    }

    pub(super) fn read(root: &Path, number: u32) -> io::Result<Self> {
        let text = fs::read_to_string(Self::folder(root, number).join(FILE_NAME))?;
        let mut record = serde_json::from_str(&text)?;
        migrate::update(&mut record);
        Ok(serde_json::from_value(record)?)
    }

    /// Creates the folder. Replaces one of a change that never started.
    pub(super) fn create(&self, root: &Path) -> io::Result<()> {
        let folder = Self::folder(root, self.number);
        if folder.exists() {
            fs::remove_dir_all(&folder)?;
        }
        fs::create_dir_all(&folder)?;
        // It has copies of files that not everyone may read.
        fs::set_permissions(root.join(CHANGES), Permissions::from_mode(0o700))?;
        self.save(root)
    }

    pub(super) fn save(&self, root: &Path) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        private_file::write(&Self::folder(root, self.number).join(FILE_NAME), &text)
    }
}

/// Finds a change that didn't finish: its number is higher than the ones of all finished changes.
pub(super) fn unfinished(root: &Path, state: &State) -> io::Result<Option<(Record, Journal)>> {
    let entries = match fs::read_dir(root.join(CHANGES)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut numbers = Vec::new();
    for entry in entries {
        let number = entry?.file_name().to_string_lossy().parse::<u32>().ok();
        numbers.extend(number.filter(|number| *number > state.last_change));
    }
    numbers.sort_unstable();
    for number in numbers.into_iter().rev() {
        // Without a journal, it never started. The one it was going to undo may still be unfinished.
        if let Some(journal) = Journal::read(&Record::folder(root, number))? {
            return Ok(Some((Record::read(root, number)?, journal)));
        }
    }
    Ok(None)
}

/// Returns the files as they were before the changes in `numbers`, which are in order. Files that
/// didn't exist and don't exist now are left out.
pub(super) fn originals(root: &Path, numbers: &[u32]) -> io::Result<Originals> {
    let mut originals = Originals::new();
    for number in numbers {
        let folder = Record::folder(root, *number);
        let journal = Journal::read(&folder)?
            .ok_or_else(|| io::Error::other(format!("{} has no journal", folder.display())))?;
        for (path, file) in journal.files {
            let relative = path.trim_start_matches('/');
            let copy = (!file.is_new).then(|| folder.join("files").join(relative));
            let is_there = copy.is_some() || exists(&root.join(relative));
            if is_there {
                originals.entry(path).or_insert(copy);
            }
        }
    }
    Ok(originals)
}
