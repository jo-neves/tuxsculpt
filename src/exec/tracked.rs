//! Runs commands for a system, and remembers which of its files they wrote.

use std::{
    cell::RefCell,
    fs::{self, File, Permissions},
    io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, chown, lchown, symlink},
    path::{Path, PathBuf},
    time::Duration,
};

use sha2::{Digest, Sha256};

use super::{
    Failure, TARGET,
    command::{Cmd, Files, Runner, Written},
};
use crate::{config::text::AbsolutePath, text::hex};

/// Runs commands for the system that's being installed, or for the one that's running.
pub(super) struct Tracked<'a> {
    runner: &'a dyn Runner,
    /// The system's root folder on this computer.
    root: PathBuf,
    /// Where files are copied before they're replaced.
    backup: Option<PathBuf>,
    step: RefCell<String>,
    files: RefCell<Files>,
    /// The folders that are kept from the system before this one.
    kept: &'a [AbsolutePath],
}

impl<'a> Tracked<'a> {
    /// Tracks the system that's mounted at [`TARGET`]. `files` were already written, and `kept` are
    /// the folders from the system before it.
    pub(super) fn new_system(
        runner: &'a dyn Runner,
        files: Files,
        kept: &'a [AbsolutePath],
    ) -> Self {
        Self {
            runner,
            root: PathBuf::from(TARGET),
            backup: None,
            step: RefCell::default(),
            files: RefCell::new(files),
            kept,
        }
    }

    /// Tracks the running system, whose root folder is `root`. Files are copied to `backup` before
    /// they're replaced.
    pub(super) fn this_system(
        runner: &'a dyn Runner,
        root: &Path,
        backup: PathBuf,
        files: Files,
    ) -> Self {
        Self {
            runner,
            root: root.to_owned(),
            backup: Some(backup),
            step: RefCell::default(),
            files: RefCell::new(files),
            kept: &[],
        }
    }

    /// Says which step the next files belong to.
    pub(super) fn start(&self, step: &str) {
        step.clone_into(&mut self.step.borrow_mut());
    }

    /// Returns where a file of the system is on this computer.
    pub(super) fn path(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    /// Remembers a file that's about to be written or removed, and copies it if there's a place.
    pub(super) fn keep(&self, path: &str) -> io::Result<()> {
        let mut files = self.files.borrow_mut();
        if !files.contains_key(path) {
            let is_new = self.back_up(path)?;
            let written = Written {
                is_new,
                ..Written::default()
            };
            files.insert(path.to_owned(), written);
        }
        if let Some(written) = files.get_mut(path) {
            written.steps.insert(self.step.borrow().clone());
        }
        Ok(())
    }
}

impl Tracked<'_> {
    /// Copies a file, or notes that there was none. Returns whether it's new. What an earlier run left
    /// comes first: that run may have written the file and lost power before it was in the journal.
    fn back_up(&self, path: &str) -> io::Result<bool> {
        let original = self.path(path);
        let is_new = !exists(&original);
        let Some(backup) = &self.backup else {
            return Ok(is_new);
        };
        let copied = backup.join(path.trim_start_matches('/'));
        let mut absent = copied.as_os_str().to_owned();
        absent.push(".tuxsculpt-absent");
        let absent = PathBuf::from(absent);
        if exists(&copied) || exists(&absent) {
            return Ok(!exists(&copied));
        }
        if !is_new {
            copy(&original, &copied)?;
            return Ok(false);
        }
        if let Some(folder) = absent.parent() {
            fs::create_dir_all(folder)?;
        }
        File::create(&absent)?.sync_all()?;
        Ok(true)
    }
}

impl Runner for Tracked<'_> {
    fn run(&self, command: &Cmd) -> Result<String, Failure> {
        if let Some(path) = command.writes() {
            self.keep(path).map_err(|error| {
                let message = format!("Couldn't keep a copy of {path}: {error}.");
                Failure::problem("file_not_kept", message)
            })?;
        }
        if self.backup.is_none() {
            return self.runner.run(command);
        }
        self.runner.run(&command.on_this_system())
    }

    fn wait(&self, delay: Duration) -> Result<(), Failure> {
        self.runner.wait(delay)
    }

    fn files(&self) -> Files {
        self.files.borrow().clone()
    }

    fn is_kept(&self, path: &str) -> bool {
        let is_inside = |folder: &AbsolutePath| Path::new(path).starts_with(folder.as_str());
        if !self.kept.iter().any(is_inside) || self.files.borrow().contains_key(path) {
            return false;
        }
        let file = self.path(path);
        if !exists(&file) {
            return false;
        }
        // A new user's folder starts with copies of the distro's own files, which are nobody's work.
        let inside = path
            .strip_prefix("/home/")
            .and_then(|path| path.split_once('/'));
        let original =
            inside.and_then(|(_, path)| digest(&self.path(&format!("/etc/skel/{path}"))));
        original.is_none() || original != digest(&file)
    }
}

/// Returns the digest of a file. `None` when it isn't a file that can be read.
pub(super) fn digest(path: &Path) -> Option<String> {
    let is_file = fs::symlink_metadata(path).is_ok_and(|file| file.is_file());
    let contents = is_file.then(|| fs::read(path).ok()).flatten()?;
    Some(hex(&Sha256::digest(contents)))
}

/// Returns whether there's anything at `path`, also a link that leads nowhere.
pub(super) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Copies a file or a link, with its owner and permissions. The copy only gets its name when it's
/// complete.
pub(super) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let metadata = fs::symlink_metadata(from)?;
    let mut new = to.as_os_str().to_owned();
    new.push(".tuxsculpt-new");
    let new = PathBuf::from(new);
    if exists(&new) {
        fs::remove_file(&new)?;
    }
    let (owner, group) = (Some(metadata.uid()), Some(metadata.gid()));
    if metadata.is_symlink() {
        symlink(fs::read_link(from)?, &new)?;
        lchown(&new, owner, group)?;
    } else {
        fs::copy(from, &new)?;
        chown(&new, owner, group)?;
        // After the owner, because changing that clears some of them.
        fs::set_permissions(&new, Permissions::from_mode(metadata.mode() & 0o7777))?;
        File::open(&new)?.sync_all()?;
    }
    fs::rename(new, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{target::chroot::Chroot, testing::Recorder};

    #[test]
    fn a_running_system_is_changed_without_a_chroot() {
        let folder = tempfile::tempdir().unwrap();
        let runner = Recorder::default();
        let backup = folder.path().join("backup");
        let tracked = Tracked::this_system(&runner, folder.path(), backup, Files::new());
        Chroot { runner: &tracked }
            .run("systemctl", ["enable", "--", "sshd"])
            .unwrap();
        let link = format!("{TARGET}/etc/resolv.conf");
        tracked.run(&Cmd::new("ln", ["-s", "x", &link])).unwrap();
        tracked.run(&Cmd::new("ls", [TARGET])).unwrap();
        assert_eq!(
            runner.lines(),
            [
                "systemctl enable -- sshd",
                "ln -s x /etc/resolv.conf",
                "ls /"
            ]
        );
    }

    #[test]
    fn a_new_system_is_changed_inside_a_chroot() {
        let runner = Recorder::default();
        let tracked = Tracked::new_system(&runner, Files::new(), &[]);
        Chroot { runner: &tracked }.run("true", []).unwrap();
        assert_eq!(runner.lines(), [format!("arch-chroot {TARGET} true")]);
    }

    #[test]
    fn only_what_the_user_had_is_kept() {
        let folder = tempfile::tempdir().unwrap();
        for (path, text) in [
            ("etc/skel/.bashrc", "distro"),
            ("home/ana/.bashrc", "distro"),
            ("home/ana/.zshrc", "mine"),
            ("home/ana/.vimrc", "written"),
            ("srv/notes", "mine"),
        ] {
            let path = folder.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let runner = Recorder::default();
        let kept = [AbsolutePath::try_from("/home".to_owned()).unwrap()];
        let written = Files::from([("/home/ana/.vimrc".to_owned(), Written::default())]);
        let mut tracked = Tracked::new_system(&runner, written, &kept);
        folder.path().clone_into(&mut tracked.root);
        let files = [".bashrc", ".zshrc", ".vimrc", ".profile"];
        let is_kept = files.map(|file| tracked.is_kept(&format!("/home/ana/{file}")));
        assert_eq!(is_kept, [false, true, false, false]);
        assert!(!tracked.is_kept("/srv/notes"));
    }

    #[test]
    fn a_file_is_copied_once_before_it_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let (root, backup) = (folder.path().join("root"), folder.path().join("backup"));
        fs::create_dir_all(root.join("etc")).unwrap();
        let old = root.join("etc/old");
        fs::write(&old, "1").unwrap();
        fs::set_permissions(&old, Permissions::from_mode(0o440)).unwrap();
        let runner = Recorder::default();
        let tracked = Tracked::this_system(&runner, &root, backup.clone(), Files::new());
        let chroot = Chroot { runner: &tracked };
        tracked.start("one");
        chroot.write("/etc/old", "0644", "2").unwrap();
        chroot.write("/etc/new", "0644", "2").unwrap();
        fs::set_permissions(&old, Permissions::from_mode(0o640)).unwrap();
        fs::write(&old, "2").unwrap();
        tracked.start("two");
        chroot
            .write_for_user("ana", "/etc/old", "0644", "3")
            .unwrap();

        let copy = backup.join("etc/old");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "1");
        assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o777, 0o440);
        assert!(!exists(&backup.join("etc/new")));
        let files = tracked.files();
        assert!(files["/etc/new"].is_new && !files["/etc/old"].is_new);
        let steps: Vec<_> = files["/etc/old"].steps.iter().map(String::as_str).collect();
        assert_eq!(steps, ["one", "two"]);
    }

    #[test]
    fn the_first_copy_stays_when_a_run_was_cut_off_before_its_journal() {
        let folder = tempfile::tempdir().unwrap();
        let (root, backup) = (folder.path().join("root"), folder.path().join("backup"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("old"), "1").unwrap();
        let runner = Recorder::default();
        // The journal has no files, because it wasn't saved in between.
        for _ in 0..2 {
            let tracked = Tracked::this_system(&runner, &root, backup.clone(), Files::new());
            tracked.keep("/old").unwrap();
            tracked.keep("/new").unwrap();
            let files = tracked.files();
            assert!(files["/new"].is_new && !files["/old"].is_new);
            fs::write(root.join("old"), "2").unwrap();
            fs::write(root.join("new"), "2").unwrap();
        }
        assert_eq!(fs::read_to_string(backup.join("old")).unwrap(), "1");
    }

    #[test]
    fn links_are_copied_as_links() {
        let folder = tempfile::tempdir().unwrap();
        let (link, copied) = (folder.path().join("a"), folder.path().join("b/c"));
        symlink("/nowhere", &link).unwrap();
        copy(&link, &copied).unwrap();
        assert_eq!(fs::read_link(copied).unwrap(), Path::new("/nowhere"));
        assert_eq!(digest(&link), None);
    }
}
