//! What `tuxsculpt` knows about a system it set up. Changes start from it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    command::{Files, Written},
    files::{self, copy, digest},
    migrate::{self, FORMAT},
    needs_root,
    session::journal::Layout,
};
use crate::{
    catalog::CATALOG_VERSION,
    config::Config,
    detect::Hardware,
    diagnostic::Diagnostic,
    plan::{self, Applied, Change, Plan, Recorded, Step},
    resolve::Resolved,
};

/// Where it's kept on the system. Only root can read it.
pub(super) const STATE_FILE: &str = "/var/lib/tuxsculpt/state.json";
/// Where older states are kept when a newer `tuxsculpt` replaces them.
pub(super) const BACKUPS: &str = "var/lib/tuxsculpt/backups";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct State {
    format: u32,
    /// The `tuxsculpt` that wrote it.
    pub(super) version: String,
    /// The catalog that the packages and settings come from.
    catalog_version: u32,
    /// Whether an older `tuxsculpt` wrote the file in another format.
    #[serde(skip)]
    has_old_format: bool,
    pub(super) installed: Timestamp,
    /// When the last change finished.
    pub(super) changed: Option<Timestamp>,
    #[serde(flatten)]
    applied: Applied,
    /// The partitions it's on. Empty when an older `tuxsculpt` wrote the file.
    #[serde(default)]
    layout: Layout,
    files: Files,
    software: Software,
    /// The changes that can be undone, oldest first.
    pub(super) changes: Vec<u32>,
    /// The highest number that a finished change has.
    last_change: u32,
}

/// What was installed and turned on, to notice what changes outside `tuxsculpt`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Software {
    /// The packages that were asked for by name.
    pub(super) packages: BTreeSet<String>,
    /// The services that start with the computer.
    pub(super) services: BTreeSet<String>,
}

impl Software {
    /// Returns what's expected after a change that turned `before` into `after`. What had changed
    /// outside `tuxsculpt` until then still counts as that.
    pub(super) fn after_change(&self, before: &Self, after: &Self) -> Self {
        let merge =
            |known: &BTreeSet<String>, before: &BTreeSet<String>, after: &BTreeSet<String>| {
                let is_ours = |name: &&String| known.contains(*name) || !before.contains(*name);
                let missing = known.difference(before);
                after
                    .iter()
                    .filter(is_ours)
                    .chain(missing)
                    .cloned()
                    .collect()
            };
        Self {
            packages: merge(&self.packages, &before.packages, &after.packages),
            services: merge(&self.services, &before.services, &after.services),
        }
    }
}

/// A change that's done, and what it left.
pub(super) struct Finished {
    pub(super) number: u32,
    /// The change that it undid, together with every later one.
    pub(super) undoes: Option<u32>,
    pub(super) applied: Applied,
    pub(super) catalog_version: u32,
    pub(super) files: Files,
    /// What was installed and turned on right before. `None` when the change didn't look.
    pub(super) before: Option<Software>,
    pub(super) now: Software,
}

/// What a change is planned with, besides a state and what it should become.
pub(super) struct Conditions<'a> {
    pub(super) hardware: Option<&'a Hardware>,
    /// The files that were edited since, with the steps that wrote each one.
    pub(super) edited: &'a BTreeMap<String, Vec<String>>,
    pub(super) today: Date,
}

type Planned<T> = Result<T, Vec<Diagnostic>>;

/// How 2 lists of names differ.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Differences {
    pub(crate) added: Vec<String>,
    pub(crate) removed: Vec<String>,
}

impl Differences {
    fn between(expected: &BTreeSet<String>, found: &BTreeSet<String>) -> Self {
        Self {
            added: found.difference(expected).cloned().collect(),
            removed: expected.difference(found).cloned().collect(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

impl State {
    /// Describes a system that was just installed.
    pub(super) fn new(
        plan: &Plan,
        resolved: &Resolved,
        layout: Layout,
        files: Files,
        software: Software,
    ) -> Self {
        Self {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            catalog_version: CATALOG_VERSION,
            has_old_format: false,
            installed: Timestamp::now(),
            changed: None,
            applied: Applied::new(plan, &resolved.config),
            layout,
            files,
            software,
            changes: Vec::new(),
            last_change: 0,
        }
    }

    /// Describes a system that Asahi's installer set up. Its `software` isn't known yet.
    pub(super) fn from_asahi(applied: Applied) -> Self {
        Self {
            format: FORMAT,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            catalog_version: CATALOG_VERSION,
            has_old_format: false,
            installed: Timestamp::now(),
            changed: None,
            applied,
            layout: Layout::default(),
            files: Files::new(),
            software: Software::default(),
            changes: Vec::new(),
            last_change: 0,
        }
    }

    /// Reads the state of the system in `root`. Returns `None` when `tuxsculpt` didn't set it up.
    pub(super) fn read(root: &Path) -> Result<Option<Self>, Diagnostic> {
        #[derive(Deserialize)]
        struct Header {
            format: u32,
            catalog_version: u32,
            version: String,
        }
        let path = root.join(STATE_FILE.trim_start_matches('/'));
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(needs_root(
                    "Reading how this computer was set up needs root access.",
                ));
            }
            Err(error) => return Err(unreadable(&error.to_string())),
        };
        let mut saved: Value =
            serde_json::from_str(&text).map_err(|error| unreadable(&error.to_string()))?;
        let header = Header::deserialize(&saved).map_err(|error| unreadable(&error.to_string()))?;
        if header.format > FORMAT || header.catalog_version > CATALOG_VERSION {
            let message = format!(
                "This system was set up with tuxsculpt {}, which is newer than this one.",
                header.version
            );
            let fix = format!("Use tuxsculpt {} or newer.", header.version);
            return Err(Diagnostic::general("newer_state", message).fix(fix));
        }
        migrate::update(&mut saved);
        let state = Self::deserialize(saved).map_err(|error| unreadable(&error.to_string()))?;
        Ok(Some(Self {
            has_old_format: header.format < FORMAT,
            ..state
        }))
    }

    /// Returns whether an older `tuxsculpt` set the system up in a way that has to change first.
    pub(super) fn is_outdated(&self) -> bool {
        self.has_old_format || self.catalog_version < CATALOG_VERSION
    }

    /// Copies the file of the system in `root`, before a newer format or catalog replaces it.
    pub(super) fn back_up(&self, root: &Path) -> io::Result<()> {
        let name = format!("state.{}.json", self.version);
        let file = root.join(STATE_FILE.trim_start_matches('/'));
        copy(&file, &root.join(BACKUPS).join(name))
    }

    /// Saves the state on the system in `root`.
    pub(super) fn save(&mut self, root: &Path) -> io::Result<()> {
        env!("CARGO_PKG_VERSION").clone_into(&mut self.version);
        self.has_old_format = false;
        let text = serde_json::to_string_pretty(self)?;
        files::write_private(&root.join(STATE_FILE.trim_start_matches('/')), &text)
    }

    /// Returns the state after a change. `self` is the one from before it.
    pub(super) fn after(&self, change: Finished) -> Self {
        let mut changes = self.changes.clone();
        match change.undoes {
            Some(first) => changes.retain(|other| *other < first),
            None => changes.push(change.number),
        }
        Self {
            catalog_version: change.catalog_version,
            changed: Some(Timestamp::now()),
            applied: change.applied,
            files: change.files,
            software: change.before.map_or_else(
                || self.software.clone(),
                |before| self.software.after_change(&before, &change.now),
            ),
            changes,
            last_change: change.number,
            ..self.clone()
        }
    }

    /// Returns the state after a migration to this version that had nothing to change.
    pub(super) fn migrated(&self, applied: Applied) -> Self {
        Self {
            catalog_version: CATALOG_VERSION,
            ..self.applying(applied)
        }
    }

    /// Returns the state while a change to `applied` isn't finished.
    pub(super) fn applying(&self, applied: Applied) -> Self {
        Self {
            applied,
            ..self.clone()
        }
    }

    /// Plans the change to a config.
    pub(super) fn change_to(&self, config: &Config, now: &Conditions) -> Planned<Change> {
        plan::change(&self.applied, config, now.hardware, now.edited, now.today)
    }

    /// Plans the upgrade to a release of the distro, or to the newest one. `repos` are the ones from
    /// outside the distro that are still on. `None` when there's nothing to upgrade.
    pub(super) fn upgrade_to(
        &self,
        release: Option<&str>,
        repos: &BTreeSet<String>,
        now: &Conditions,
    ) -> Planned<Option<Change>> {
        let (hardware, edited) = (now.hardware, now.edited);
        plan::upgrade(&self.applied, release, hardware, edited, now.today, repos)
    }

    /// Plans compiling the kernel again, as `version` or as the one it has now. `None` when it wasn't
    /// compiled from source.
    pub(super) fn compile_kernel(
        &self,
        version: Option<&str>,
        now: &Conditions,
    ) -> Option<Planned<Change>> {
        let before = self.applying(self.applied.without_compiled_kernel()?);
        let mut config = self.config().clone();
        if let (Some(kernel), Some(version)) = (&mut config.kernel, version) {
            kernel.version = Some(version.to_owned());
        }
        Some(before.change_to(&config, now))
    }

    /// Plans going back to `goal`, with the snapshot from before the change `snapshot_of` or without
    /// one.
    pub(super) fn go_back_to(
        &self,
        goal: &Self,
        snapshot_of: Option<u32>,
        recorded: &Recorded,
        now: &Conditions,
    ) -> Planned<Change> {
        let (from, goal) = (&self.applied, &goal.applied);
        let (hardware, edited, today) = (now.hardware, now.edited, now.today);
        match snapshot_of {
            Some(number) => plan::restore(from, goal, number, hardware, recorded, edited, today),
            None => plan::undo(from, goal, hardware, recorded, edited, today),
        }
    }

    /// Returns the plan that made the system what it is.
    pub(super) fn to_plan(&self) -> Plan {
        Plan::recorded(&self.applied.plan_id, &self.applied.steps, &[])
    }

    /// Returns what differs from what should be installed and turned on.
    pub(super) fn drift_of(&self, found: &Software) -> (Differences, Differences) {
        let expected = &self.software;
        (
            Differences::between(&expected.packages, &found.packages),
            Differences::between(&expected.services, &found.services),
        )
    }

    /// Returns the state of a system with this software.
    pub(super) fn with_software(self, software: Software) -> Self {
        Self { software, ..self }
    }

    /// Returns the config that was applied last.
    pub(super) fn config(&self) -> &Config {
        &self.applied.config
    }

    /// Returns every step that makes the system what it is.
    pub(super) fn steps(&self) -> &[Step] {
        &self.applied.steps
    }

    /// Returns the release of the distro.
    pub(super) fn release(&self) -> Option<&str> {
        self.config().distro.as_ref()?.release.as_deref()
    }

    /// Returns the partitions the system is on.
    pub(super) fn layout(&self) -> Layout {
        self.layout.clone()
    }

    /// Returns the catalog that the packages and settings come from.
    pub(super) fn catalog_version(&self) -> u32 {
        self.catalog_version
    }

    /// Returns the highest number that a finished change has.
    pub(super) fn last_change(&self) -> u32 {
        self.last_change
    }

    /// Returns the files that `tuxsculpt` wrote, by their paths.
    pub(super) fn written(&self) -> impl Iterator<Item = (&str, &Written)> {
        self.files.iter().map(|(path, file)| (path.as_str(), file))
    }

    /// Returns what's known about a file, if `tuxsculpt` wrote it.
    pub(super) fn file(&self, path: &str) -> Option<&Written> {
        self.files.get(path)
    }

    /// Returns the files after a change that wrote `written` and gave up `unused`. A file that was
    /// there already stays new or not, as it was the first time.
    pub(super) fn files_after(&self, unused: &[String], written: Files) -> Files {
        let mut files = self.files.clone();
        for path in unused {
            files.remove(path);
        }
        for (path, file) in written {
            let is_new = files.get(&path).map_or(file.is_new, |old| old.is_new);
            files.insert(path, Written { is_new, ..file });
        }
        files
    }
}

/// Returns `files` with a digest of what each one holds now. Leaves out the ones that are gone, such
/// as the temporary files of an install.
pub(super) fn with_digests(files: Files, path: impl Fn(&str) -> PathBuf) -> Files {
    let files = files.into_iter().filter_map(|(name, mut file)| {
        file.digest = digest(&path(&name))?;
        Some((name, file))
    });
    files.filter(|(name, _)| name != STATE_FILE).collect()
}

fn unreadable(reason: &str) -> Diagnostic {
    let message =
        format!("Couldn't read {STATE_FILE}, which says how this computer was set up: {reason}.");
    Diagnostic::general("invalid_state", message)
        .fix("Restore the file from a backup. To manage this computer without tuxsculpt, run \"tuxsculpt forget\".")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{plan_for, resolved};

    fn state(files: Files) -> State {
        let changes = json!({});
        State::new(
            &plan_for(&changes),
            &resolved(&changes),
            Layout::default(),
            files,
            Software::default(),
        )
    }

    fn root_with(text: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("var/lib/tuxsculpt")).unwrap();
        fs::write(root.path().join(&STATE_FILE[1..]), text).unwrap();
        root
    }

    #[test]
    fn a_saved_state_is_read_back() {
        let root = root_with("");
        let mut state = state(Files::new());
        state.save(root.path()).unwrap();
        assert_eq!(State::read(root.path()).unwrap(), Some(state));
        assert_eq!(State::read(Path::new("/does/not/exist")).unwrap(), None);
    }

    #[test]
    fn a_state_that_cannot_be_used_says_why() {
        let newer =
            root_with(r#"{ "format": 99, "catalog_version": 1, "version": "9.1.0", "other": 1 }"#);
        let problem = State::read(newer.path()).unwrap_err();
        assert_eq!(problem.code, "newer_state");
        assert!(problem.fix.unwrap().contains("9.1.0"));
        for text in ["", "{", r#"{ "format": 1, "version": "1.0.0" }"#] {
            let problem = State::read(root_with(text).path()).unwrap_err();
            assert_eq!(problem.code, "invalid_state", "{text}");
        }
    }

    #[test]
    fn a_state_from_another_catalog_is_older_or_newer() {
        let root = root_with("");
        state(Files::new()).save(root.path()).unwrap();
        let path = root.path().join(&STATE_FILE[1..]);
        let mut saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let read = |saved: &Value| {
            fs::write(&path, saved.to_string()).unwrap();
            State::read(root.path())
        };
        assert!(!read(&saved).unwrap().unwrap().is_outdated());
        saved["catalog_version"] = json!(CATALOG_VERSION - 1);
        assert!(read(&saved).unwrap().unwrap().is_outdated());
        saved["catalog_version"] = json!(CATALOG_VERSION + 1);
        assert_eq!(read(&saved).unwrap_err().code, "newer_state");
    }

    #[test]
    fn an_undo_takes_the_changes_after_it_along() {
        let after = |state: &State, number, undoes| {
            state.after(Finished {
                number,
                undoes,
                applied: state.applied.clone(),
                catalog_version: 1,
                files: Files::new(),
                before: None,
                now: Software::default(),
            })
        };
        let state = after(&after(&state(Files::new()), 1, None), 2, None);
        assert_eq!(
            (state.changes.as_slice(), state.last_change()),
            (&[1, 2][..], 2)
        );
        let undone = after(&state, 3, Some(1));
        assert_eq!(
            (undone.changes.as_slice(), undone.last_change()),
            (&[][..], 3)
        );
        assert_eq!(undone.installed, state.installed);
    }

    #[test]
    fn a_file_that_was_there_before_stays_someone_else_s() {
        let written = |is_new| Written {
            steps: BTreeSet::new(),
            is_new,
            digest: String::new(),
        };
        let file = |path: &str, is_new| (path.to_owned(), written(is_new));
        let state = state(Files::from([file("/theirs", false), file("/old", true)]));
        let now = Files::from([file("/theirs", true), file("/ours", true)]);
        assert_eq!(
            state.files_after(&["/old".to_owned()], now),
            Files::from([file("/theirs", false), file("/ours", true)])
        );
    }

    #[test]
    fn what_someone_else_installed_or_removed_still_counts_after_a_change() {
        let software = |packages: Value| -> Software {
            serde_json::from_value(json!({ "packages": packages, "services": [] })).unwrap()
        };
        let known = software(json!(["vlc", "sudo", "git"]));
        // Someone installed htop and removed git. The change replaces vlc with mpv.
        let before = software(json!(["vlc", "sudo", "htop"]));
        let after = software(json!(["mpv", "sudo", "htop"]));
        let expected = software(json!(["mpv", "sudo", "git"]));
        assert_eq!(known.after_change(&before, &after), expected);
    }
}
