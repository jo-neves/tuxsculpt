//! One run of an install or a change: does the steps that are left, and always cleans up after it.

use std::{
    fs::{self, Permissions},
    io,
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Instant,
};

use super::{
    Failure,
    cancel::Cancel,
    command::Runner as _,
    journal::{self, Journal},
    progress::{Format, Progress},
    tracked::Tracked,
};
use crate::{
    plan::{Action, Plan, Step},
    record::{crash, log},
};

/// What the steps of a plan are done with.
pub(super) trait Work {
    /// Does what a step says.
    fn perform(&mut self, step: &Step) -> Result<(), Failure>;

    /// Makes the result of a step that's done available again, after an interruption.
    fn restore(&mut self, step: &Step) -> Result<(), Failure>;

    /// Lets go of everything that's in use.
    fn release(&mut self) -> Result<(), Failure>;

    /// Writes down which partitions were created.
    fn remember_partitions(&self, journal: &mut Journal);

    /// Returns whether the partitions are the ones in the journal.
    fn has_partitions_of(&self, journal: &Journal) -> bool;
}

pub(super) struct Session<'a, W> {
    pub(super) work: W,
    pub(super) tracked: &'a Tracked<'a>,
    pub(super) journal: Journal,
    pub(super) cancel: Cancel,
    pub(super) format: Format,
    /// Where the new system keeps the log and the journal. None for images.
    pub(super) installed_folder: Option<PathBuf>,
}

impl<W: Work> Session<'_, W> {
    /// Does every step that isn't done yet. Lets go of the disk afterwards, even after a crash.
    pub(super) fn run(mut self, plan: &Plan) -> Result<W, Failure> {
        let work = panic::catch_unwind(AssertUnwindSafe(|| self.steps(plan)));
        self.leave_installed_folder();
        let released = self.work.release();
        match work {
            Ok(Ok(())) => released.map(|()| self.work),
            Ok(Err(failure)) => {
                if let Err(Failure::Problem(problem)) = released {
                    tracing::error!(reason = problem.message, "Couldn't unmount the new system");
                }
                Err(failure)
            }
            Err(crash) => panic::resume_unwind(crash),
        }
    }

    fn steps(&mut self, plan: &Plan) -> Result<(), Failure> {
        let progress = Progress {
            format: self.format,
            total: plan.steps.len(),
        };
        self.journal.restart_base_system(plan);
        for (index, step) in plan.steps.iter().enumerate() {
            self.cancel.check()?;
            crash::set_step(&step.id);
            if self.journal.is_done(&step.id) {
                self.restore(step)?;
                continue;
            }
            progress.started(index + 1, step);
            let start = Instant::now();
            if let Err(failure) = self.perform(step) {
                return Err(match failure {
                    Failure::Cancelled => Failure::Cancelled,
                    Failure::Problem(mut problem) => {
                        progress.failed(step, &problem);
                        problem.message = format!(
                            "This step failed: {}. {}",
                            step.description, problem.message
                        );
                        Failure::Problem(problem)
                    }
                });
            }
            progress.done(step, start.elapsed());
        }
        Ok(())
    }

    fn perform(&mut self, step: &Step) -> Result<(), Failure> {
        force_failure(step)?;
        if matches!(step.action, Action::Unmount) {
            self.leave_installed_folder();
        }
        self.tracked.start(&step.id);
        let result = self.work.perform(step);
        // Also after a failure, because the step may have written some.
        self.journal.files = self.tracked.files();
        if result.is_err() {
            self.journal
                .save()
                .map_err(|error| journal::not_saved(&error))?;
        }
        result?;
        if matches!(step.action, Action::Partition { .. }) {
            self.work.remember_partitions(&mut self.journal);
        }
        self.journal
            .finish(&step.id)
            .map_err(|error| journal::not_saved(&error))?;
        if matches!(step.action, Action::Mount) {
            self.enter_installed_folder()?;
        }
        Ok(())
    }

    /// Makes the result of a step that's already done available again.
    fn restore(&mut self, step: &Step) -> Result<(), Failure> {
        tracing::info!(step = step.id, "Already done");
        match step.action {
            Action::Partition { .. } => {
                self.work.restore(step)?;
                if !self.work.has_partitions_of(&self.journal) {
                    return Err(Failure::problem(
                        "disk_changed",
                        "The disk changed since the install was interrupted. Start again without \"--resume\"."
                            .to_owned(),
                    ));
                }
                Ok(())
            }
            Action::Unmount => {
                self.leave_installed_folder();
                self.work.restore(step)
            }
            Action::Mount => {
                self.work.restore(step)?;
                self.enter_installed_folder()
            }
            _ => self.work.restore(step),
        }
    }

    /// Keeps the log and the journal on the new system too, because this one may be in memory.
    fn enter_installed_folder(&mut self) -> Result<(), Failure> {
        let Some(folder) = self.installed_folder.clone() else {
            return Ok(());
        };
        create_private_folder(&folder)
            .and_then(|()| self.journal.add_folder(&folder))
            .map_err(|error| journal::not_saved(&error))?;
        if let Err(error) = log::add_folder(&folder) {
            tracing::warn!(%error, "Couldn't keep the log on the new system");
        }
        Ok(())
    }

    fn leave_installed_folder(&mut self) {
        if let Some(folder) = &self.installed_folder {
            self.journal.remove_folder(folder);
            log::remove_folder(folder);
        }
    }
}

/// Creates a folder that only root can read, with parents that everyone can.
fn create_private_folder(folder: &Path) -> io::Result<()> {
    let missing: Vec<_> = folder
        .ancestors()
        .take_while(|part| !part.exists())
        .collect();
    for part in missing.into_iter().rev() {
        fs::create_dir(part)?;
        fs::set_permissions(part, Permissions::from_mode(0o755))?;
    }
    // A link on the new system could lead to a folder of this one.
    if folder.canonicalize()? != folder {
        return Err(io::Error::other(format!("{} is a link", folder.display())));
    }
    fs::set_permissions(folder, Permissions::from_mode(0o700))
}

/// Fails or crashes at the step in an environment variable, for tests.
#[cfg(debug_assertions)]
fn force_failure(step: &Step) -> Result<(), Failure> {
    let is_here = |variable: &str| std::env::var(variable).is_ok_and(|id| id == step.id);
    assert!(!is_here("TUXSCULPT_CRASH_AT"), "forced crash");
    if is_here("TUXSCULPT_FAIL_AT") {
        return Err(Failure::problem("forced", "Forced failure.".to_owned()));
    }
    Ok(())
}

#[cfg(not(debug_assertions))]
#[expect(clippy::unnecessary_wraps, reason = "the version for tests can fail")]
fn force_failure(_step: &Step) -> Result<(), Failure> {
    Ok(())
}

/// Keeps this computer from going to sleep for as long as it exists.
pub(super) struct Awake(Option<Child>);

impl Awake {
    /// `reason` says what must not be interrupted.
    pub(super) fn start(reason: &str) -> Self {
        // `cat` ends when this process does, because that closes its input.
        let child = Command::new("systemd-inhibit")
            .args(["--what=sleep:idle:handle-lid-switch", "--who=tuxsculpt"])
            .args([&format!("--why={reason}"), "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Ctrl+C in the terminal would end it too early.
            .process_group(0)
            .spawn();
        if let Err(error) = &child {
            tracing::warn!(%error, "Couldn't keep this computer awake");
        }
        Self(child.ok())
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            drop(child.stdin.take());
            // It only fails when it already ended.
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        super::{
            command::Files,
            target::Installer,
            testing::{Recorder, plan_for, resolved},
        },
        *,
    };
    use crate::readiness::Secrets;

    const PARTITIONS: &str = r#"{ "partitiontable": { "id": "A", "label": "gpt", "partitions": [{ "node": "/dev/sda1", "uuid": "P1" }, { "node": "/dev/sda2", "uuid": "P2" }] } }"#;

    fn recorder() -> Recorder {
        Recorder::default()
            .answer("sfdisk --json", PARTITIONS)
            .answer("blkid", "fs-id")
            .answer("id --user", "1000")
            .answer("find /boot", "vmlinuz-linux\n")
    }

    /// Runs the default plan, and returns its result and the journal.
    fn run(runner: &Recorder, folder: &Path, cancel: Cancel) -> (Result<(), Failure>, Journal) {
        let resolved = resolved(&json!({}));
        let plan = plan_for(&json!({}));
        let secrets = Secrets::default();
        let today = jiff::civil::date(2026, 12, 18);
        let mut journal = Journal::read(folder)
            .unwrap()
            .unwrap_or_else(|| Journal::new(&plan.plan_id, today, &resolved.config, None));
        journal.add_folder(folder).unwrap();
        let tracked = Tracked::new_system(runner, Files::new(), &[]);
        let session = Session {
            work: Installer::new(&tracked, &resolved, &plan, &secrets),
            tracked: &tracked,
            journal,
            cancel,
            format: Format::Json,
            installed_folder: Some(folder.join("installed/log")),
        };
        let result = session.run(&plan).map(|_| ());
        (result, Journal::read(folder).unwrap().unwrap())
    }

    #[test]
    fn a_failed_install_is_unmounted_and_continues_where_it_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let runner = recorder().fail("id --user").fail("useradd");
        let (result, journal) = run(&runner, folder.path(), Cancel::default());
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert!(
            problem.message.starts_with("This step failed: "),
            "{}",
            problem.message
        );
        assert!(runner.lines().last().unwrap().starts_with("umount"));
        assert!(journal.is_done("disk.partition"));
        assert!(folder.path().join("installed/log/journal.json").exists());

        let runner = recorder();
        let (result, journal) = run(&runner, folder.path(), Cancel::default());
        assert!(result.is_ok(), "{result:?}");
        let lines = runner.lines();
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("pacstrap") || line.contains("mkfs"))
        );
        assert!(lines.iter().any(|line| line.starts_with("mount")));
        let plan = plan_for(&json!({}));
        assert!(plan.steps.iter().all(|step| journal.is_done(&step.id)));
    }

    #[test]
    fn an_interrupted_base_system_starts_again() {
        let folder = tempfile::tempdir().unwrap();
        let failing = recorder().fail("pacstrap");
        let (result, _) = run(&failing, folder.path(), Cancel::default());
        result.unwrap_err();
        let runner = recorder();
        let (result, _) = run(&runner, folder.path(), Cancel::default());
        assert!(result.is_ok(), "{result:?}");
        runner.find("mkfs.ext4");
        assert!(!runner.lines().concat().contains("sfdisk --wipe"));
    }

    #[test]
    fn nothing_runs_after_cancelling() {
        let folder = tempfile::tempdir().unwrap();
        let cancel = Cancel::default();
        cancel.request();
        let runner = recorder();
        let (result, _) = run(&runner, folder.path(), cancel);
        assert!(matches!(result, Err(Failure::Cancelled)));
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn another_disk_is_not_continued() {
        let folder = tempfile::tempdir().unwrap();
        run(
            &recorder().fail("id --user").fail("useradd"),
            folder.path(),
            Cancel::default(),
        )
        .0
        .unwrap_err();
        let other = PARTITIONS.replace("P2", "P3");
        let runner = Recorder::default().answer("sfdisk --json", &other);
        let (result, _) = run(&runner, folder.path(), Cancel::default());
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "disk_changed");
    }

    #[test]
    fn the_private_folder_is_not_a_link() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("log")).unwrap();
        assert!(create_private_folder(&root.path().join("log/tuxsculpt")).is_err());
    }
}
