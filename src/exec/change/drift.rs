//! What changed on a system since `tuxsculpt` last did something: compares its state with what's there.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::Serialize;

use crate::exec::{
    files::digest,
    state::{Differences, Software, State},
    target::{desktop::theme, packages::repos},
};

/// What changed outside `tuxsculpt`.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Drift {
    pub(crate) packages: Differences,
    pub(crate) services: Differences,
    /// The files that `tuxsculpt` wrote and that were edited or removed.
    pub(crate) files: Vec<String>,
}

impl Drift {
    /// Compares what `state` expects in `root` with what was `found` there.
    pub(super) fn of(state: &State, root: &Path, found: &Software) -> Self {
        let (packages, services) = state.drift_of(found);
        Self {
            packages,
            services,
            files: edited_files(state, root).into_keys().collect(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.packages.is_empty() && self.services.is_empty() && self.files.is_empty()
    }
}

/// Returns the files that were edited or removed since, with the steps that wrote each one.
pub(super) fn edited_files(state: &State, root: &Path) -> BTreeMap<String, Vec<String>> {
    let is_edited = |path: &str, written: &str| {
        let now = digest(&root.join(path.trim_start_matches('/')));
        match now {
            Some(now) => now != written,
            None => !theme::removes_itself(path),
        }
    };
    let edited = state
        .written()
        .filter(|(path, file)| is_edited(path, &file.digest));
    let edited = edited.map(|(path, file)| (path.to_owned(), file.steps.iter().cloned().collect()));
    edited.collect()
}

/// Returns the repos that were added to the system in `root` and are still on. The config may not
/// have them anymore.
pub(super) fn repos_in_use(state: &State, root: &Path) -> BTreeSet<String> {
    let repos = state.written().filter_map(|(path, file)| {
        let id = repos::id_in(path)?;
        let is_ours = file.steps.contains(&format!("repo.{id}"));
        let text = fs::read_to_string(root.join(path.trim_start_matches('/'))).ok()?;
        (is_ours && repos::is_on(&text)).then(|| id.to_owned())
    });
    repos.collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::{
        command::{Files, Written},
        session::journal::Layout,
        state::with_digests,
        testing::{plan_for, resolved},
    };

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
        let changes = json!({});
        let state = State::new(
            &plan_for(&changes),
            &resolved(&changes),
            Layout::default(),
            files,
            Software::default(),
        );
        let edited = edited_files(&state, root.path());
        assert_eq!(
            edited.into_keys().collect::<Vec<_>>(),
            ["/edited", "/removed"]
        );
    }
}
