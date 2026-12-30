//! What `tuxsculpt` knows about a system it set up. Changes start from it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    command::Files,
    journal::Layout,
    needs_root, private_file,
    target::{repos, theme},
    tracked::{copy, digest},
};
use crate::{
    catalog::CATALOG_VERSION,
    diagnostic::Diagnostic,
    migrate::{self, FORMAT},
    plan::{Applied, Plan},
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
    pub(super) catalog_version: u32,
    /// Whether an older `tuxsculpt` wrote the file in another format.
    #[serde(skip)]
    has_old_format: bool,
    pub(super) installed: Timestamp,
    /// When the last change finished.
    pub(super) changed: Option<Timestamp>,
    #[serde(flatten)]
    pub(super) applied: Applied,
    /// The partitions it's on. Empty when an older `tuxsculpt` wrote the file.
    #[serde(default)]
    pub(super) layout: Layout,
    pub(super) files: Files,
    pub(super) software: Software,
    /// The changes that can be undone, oldest first.
    pub(super) changes: Vec<u32>,
    /// The highest number that a finished change has.
    pub(super) last_change: u32,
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
        private_file::write(&root.join(STATE_FILE.trim_start_matches('/')), &text)
    }

    /// Returns the repos that were added to the system in `root` and are still on. The config may not
    /// have them anymore.
    pub(super) fn repos_in_use(&self, root: &Path) -> BTreeSet<String> {
        let repos = self.files.iter().filter_map(|(path, file)| {
            let id = repos::id_in(path)?;
            let is_ours = file.steps.contains(&format!("repo.{id}"));
            let text = fs::read_to_string(root.join(path.trim_start_matches('/'))).ok()?;
            (is_ours && repos::is_on(&text)).then(|| id.to_owned())
        });
        repos.collect()
    }

    /// Returns the files that were edited or removed since, with the steps that wrote each one.
    pub(super) fn edited_files(&self, root: &Path) -> BTreeMap<String, Vec<String>> {
        let is_edited = |path: &str, written: &str| {
            let now = digest(&root.join(path.trim_start_matches('/')));
            match now {
                Some(now) => now != written,
                None => !theme::removes_itself(path),
            }
        };
        let edited = self
            .files
            .iter()
            .filter(|(path, file)| is_edited(path, &file.digest));
        let edited =
            edited.map(|(path, file)| (path.clone(), file.steps.iter().cloned().collect()));
        edited.collect()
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
    use crate::exec::{
        command::Written,
        testing::{plan_for, resolved},
    };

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
    fn edited_and_removed_files_are_noticed() {
        let root = tempfile::tempdir().unwrap();
        let written = Written {
            steps: BTreeSet::from(["a".to_owned()]),
            is_new: true,
            digest: String::new(),
        };
        let once = "/home/ana/.local/share/tuxsculpt-theme.sh";
        let files: Files = ["/same", "/edited", "/removed", "/temporary", once]
            .map(|path| (path.to_owned(), written.clone()))
            .into();
        fs::create_dir_all(root.path().join("home/ana/.local/share")).unwrap();
        for name in ["same", "edited", "removed", &once[1..]] {
            fs::write(root.path().join(name), "1").unwrap();
        }
        let files = with_digests(files, |path| root.path().join(&path[1..]));
        assert!(!files.contains_key("/temporary"));
        fs::write(root.path().join("edited"), "2").unwrap();
        for name in ["removed", &once[1..]] {
            fs::remove_file(root.path().join(name)).unwrap();
        }
        let edited = state(files).edited_files(root.path());
        assert_eq!(
            edited.into_keys().collect::<Vec<_>>(),
            ["/edited", "/removed"]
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
