//! What each change did to a system, for undoing it.

use std::{
    collections::BTreeMap,
    fs::{self, Permissions},
    io,
    ops::Range,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    catalog::CATALOG_VERSION,
    config::Config,
    diagnostic::Diagnostic,
    exec::{
        Failure,
        command::Files,
        files::{self, exists},
        migrate::{self, FORMAT},
        records::CHANGES,
        session::journal::Journal,
        state::{Conditions, Finished, Software, State},
        target::init::is_enabled,
    },
    plan::{self, Action, Applied, Change, Need, PasswordSource, Plan, Recorded, Step},
    resolve::Resolved,
    text::hex,
};

const FILE_NAME: &str = "change.json";

/// One change. The journal next to it has the steps that are done and the files they wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    format: u32,
    /// The catalog that the change was planned with.
    catalog_version: u32,
    pub(super) number: u32,
    started: Timestamp,
    /// The change that this one undoes, together with every later one.
    pub(super) undoes: Option<u32>,
    before: State,
    after: Applied,
    /// What the change does. Kept, because going back can't be planned again halfway.
    steps: Vec<Step>,
    needs: Vec<Need>,
    /// What was installed and turned on right before.
    software: Option<Software>,
    /// The snapshot from right before.
    pub(super) snapshot: Option<u32>,
    /// The snapshot from right after. `None` until the change is finished.
    pub(super) snapshot_after: Option<u32>,
    /// A digest of every package version right after.
    versions: Option<String>,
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
    pub(super) fn is_undo(&self) -> bool {
        self.undoes.is_some()
    }

    /// Returns the numbers of the changes that this one undoes. There are none in other changes.
    pub(super) fn undone(&self) -> Range<u32> {
        self.undoes.unwrap_or(self.number)..self.number
    }

    /// Returns the system before the change.
    pub(super) fn into_before(self) -> State {
        self.before
    }

    /// Returns the system while the change isn't finished.
    pub(super) fn interrupted(&self) -> State {
        self.before.applying(self.after.clone())
    }

    /// Returns every step that makes the system what it is after the change.
    pub(super) fn steps_after(&self) -> &[Step] {
        &self.after.steps
    }

    /// Returns whether the system still takes snapshots after the change.
    pub(super) fn keeps_snapshots(&self) -> bool {
        plan::takes_snapshots(&self.after.config)
    }

    /// Returns the release of the distro that the change upgrades to.
    pub(super) fn new_release(&self) -> Option<String> {
        let next = self.interrupted().release()?.to_owned();
        (!self.had_release(Some(&next))).then_some(next)
    }

    /// Returns whether the distro had this release before the change.
    pub(super) fn had_release(&self, release: Option<&str>) -> bool {
        self.before.release() == release
    }

    /// Plans the change again, for a config that says more than what was saved.
    pub(super) fn change_to(
        &self,
        config: &Config,
        conditions: &Conditions,
    ) -> Result<Change, Vec<Diagnostic>> {
        self.before.change_to(config, conditions)
    }

    /// Plans going back from `now` to before the change, with its snapshot or without.
    pub(super) fn go_back(
        &self,
        now: &State,
        uses_snapshot: bool,
        recorded: &Recorded,
        conditions: &Conditions,
    ) -> Result<Change, Vec<Diagnostic>> {
        let snapshot_of = uses_snapshot.then_some(self.number);
        now.go_back_to(&self.before, snapshot_of, recorded, conditions)
    }

    /// Returns the state once the change is done, with the `files` that are left and the `software`
    /// that's there now. `goal` is the state that an undo went back to.
    pub(super) fn state_after(
        &self,
        files: Files,
        software: Software,
        goal: Option<&State>,
    ) -> State {
        self.before.after(Finished {
            number: self.number,
            undoes: self.undoes,
            applied: self.after.clone(),
            // Going back to before a migration makes it necessary again.
            catalog_version: goal.map_or(self.catalog_version, State::catalog_version),
            files,
            before: self.software.clone(),
            now: software,
        })
    }

    /// Remembers what was there before the change, unless an interrupted run already did. Reading
    /// it takes a while.
    pub(super) fn remember_software(
        &mut self,
        read: impl FnOnce() -> Result<Software, Failure>,
    ) -> Result<(), Failure> {
        if self.software.is_none() {
            self.software = Some(read()?);
        }
        Ok(())
    }

    /// Returns whether a service was on before the change.
    pub(super) fn was_on(&self, service: &str) -> bool {
        let software = self.software.as_ref();
        software.is_some_and(|software| is_enabled(&software.services, service))
    }

    /// Remembers services to turn on again when the change is undone.
    pub(super) fn turns_off(&mut self, services: &[String]) {
        add_new(&mut self.turned_off, services);
    }

    /// Remembers a file that nothing uses anymore, but that someone edited.
    pub(super) fn keeps(&mut self, path: String) {
        add_new(&mut self.kept, &[path]);
    }

    /// Remembers a repo that has nothing for the new release.
    pub(super) fn turns_off_repo(&mut self, repo: &str) {
        add_new(&mut self.turned_off_repos, &[repo.to_owned()]);
    }

    pub(super) fn has_turned_off_repo(&self, repo: &str) -> bool {
        self.turned_off_repos.iter().any(|known| known == repo)
    }

    /// Remembers that packages of another release may be installed from now on.
    pub(super) fn starts_release(&mut self) {
        self.has_new_release = true;
    }

    /// Takes a snapshot of the system before the change. `take` gets its description and the snapshot
    /// that it belongs to.
    pub(super) fn snapshot_before(
        &mut self,
        take: impl FnOnce(&str, Option<u32>) -> Result<u32, Failure>,
    ) -> Result<(), Failure> {
        let description = format!("Before tuxsculpt change {}", self.number);
        self.snapshot = Some(take(&description, None)?);
        Ok(())
    }

    /// Takes the snapshot from right after, unless there's none from before or it was taken already.
    /// `take` is as in [`Self::snapshot_before`].
    pub(super) fn snapshot_after(
        &mut self,
        take: impl FnOnce(&str, Option<u32>) -> Result<u32, Failure>,
    ) -> Result<(), Failure> {
        if self.snapshot.is_none() || self.snapshot_after.is_some() {
            return Ok(());
        }
        let description = format!("After tuxsculpt change {}", self.number);
        self.snapshot_after = Some(take(&description, self.snapshot)?);
        Ok(())
    }

    /// Remembers which versions the packages have right after the change.
    pub(super) fn leaves_versions(&mut self, versions: &str) {
        self.versions = Some(hex(&Sha256::digest(versions)));
    }

    /// Returns whether the packages still have the versions from right after the change.
    pub(super) fn left_versions(&self, versions: &str) -> bool {
        self.versions.as_ref() == Some(&hex(&Sha256::digest(versions)))
    }

    /// Returns whether the change updates every package.
    pub(super) fn updates_packages(&self) -> bool {
        let mut steps = self.steps.iter();
        steps.any(|step| step.action == Action::UpdateSystem)
    }

    /// Returns whether there's a copy of `/boot` from before the change.
    pub(super) fn is_backed_up(&self, journal: &Journal) -> bool {
        let mut steps = self.steps.iter();
        steps.any(|step| step.action == Action::BackUpBoot && journal.is_done(&step.id))
    }

    /// Returns whether what's left of the change sets a password from its hash, which isn't saved.
    pub(super) fn needs_password_hash(&self, journal: &Journal) -> bool {
        let mut left = self.steps.iter().filter(|step| !journal.is_done(&step.id));
        left.any(|step| {
            matches!(
                step.action,
                Action::CreateUser {
                    password: PasswordSource::Hash,
                    ..
                }
            )
        })
    }

    /// Returns the change again, for continuing it.
    pub(super) fn to_change(&self, plan_id: &str, resolved: Resolved) -> Change {
        let plan = Plan::recorded(plan_id, &self.steps, &self.needs);
        Change {
            complete: Plan {
                steps: self.after.steps.clone(),
                ..plan.clone()
            },
            plan,
            applied: self.after.clone(),
            resolved,
        }
    }

    /// Returns whether the change creates an SSH key if there is none.
    pub(super) fn may_create_ssh_key(&self) -> bool {
        // Undoing never asks for a passphrase.
        self.undoes.is_none() && plan::may_create_ssh_key(self.before.config(), &self.after.config)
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
        files::write_private(&Self::folder(root, self.number).join(FILE_NAME), &text)
    }
}

/// Adds what isn't in a list yet, because an interrupted run may have added it.
fn add_new(list: &mut Vec<String>, items: &[String]) {
    for item in items {
        if !list.contains(item) {
            list.push(item.clone());
        }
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
        numbers.extend(number.filter(|number| *number > state.last_change()));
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
