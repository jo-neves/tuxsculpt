//! Changes a system that `tuxsculpt` installed, and goes back to how it was before.

mod changer;
mod drift;
mod record;

use self::{
    changer::{Changer, has_mirrors, moved_ubuntu, unreadable},
    drift::{edited_files, repos_in_use},
    record::{Originals, Record, originals, unfinished},
};
use super::{
    Failure, GitSetup, IN_CONFIG, Reason, Request, Stop, agreed_to,
    command::{Runner, System, cancel::Cancel, tracked::Tracked},
    is_root, needs_root,
    preflight::{self, LookUp},
    prepare,
    session::{
        Awake, Session,
        journal::{self, Journal},
        progress,
    },
    state::{BACKUPS, Conditions, STATE_FILE, Software, State},
    target::{
        Installed, Installer,
        boot::snapshots,
        chroot::Chroot,
        distros::{apt, inventory, upgrade},
    },
};
use crate::{
    config::Config,
    detect::{Hardware, linux},
    diagnostic::Diagnostic,
    plan::{self, Action, Change, Mode, Plan, Recorded},
    readiness::{proxy, support},
    record::log,
    resolve::{Resolved, resolve},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use jiff::{Timestamp, Zoned, civil::Date};
use serde::Serialize;

pub(crate) use self::drift::Drift;

const RESUME: &str = "Run \"tuxsculpt apply --resume\" to continue, or \"tuxsculpt undo\" to go back. You can also leave the system as it is.";
const RESUME_UNDO: &str = "Run \"tuxsculpt undo\" again to continue.";
const CHANGE_CONFIG: &str =
    "Run \"tuxsculpt undo\" to go back. Then change the config and apply it.";

/// A system that `tuxsculpt` set up, and that can be changed.
pub(crate) struct Managed<'a> {
    root: PathBuf,
    runner: &'a dyn Runner,
    cancel: Cancel,
    hardware: Option<Hardware>,
    today: Date,
    state: State,
    /// Whether the state isn't saved yet, because Asahi's installer only just set the system up.
    is_new: bool,
    /// Looks for reasons not to start.
    check: Check,
    look_up: LookUp,
}

type Check = fn(&dyn Runner, &Plan, &Resolved) -> Result<Vec<Diagnostic>, Failure>;

/// A finished change.
#[derive(Debug, Serialize)]
pub(crate) struct Changed {
    /// Whether there was anything to change.
    #[serde(rename = "changed")]
    pub(crate) did_change: bool,
    pub(crate) plan_id: String,
    /// The number to undo it with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change: Option<u32>,
    /// Settings that nothing uses anymore, and that stayed because someone edited them.
    pub(crate) kept: Vec<String>,
    /// The repos that an upgrade turned off, because they have nothing for the new release.
    pub(crate) turned_off_repos: Vec<String>,
    /// What going back couldn't do.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) warnings: Vec<Diagnostic>,
    /// The Git setup, when the change set it up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) git: Option<GitSetup>,
    /// Whether a restart has to install something before the change can be finished.
    pub(crate) reboot_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) log: Option<PathBuf>,
}

impl Changed {
    /// Returns the result of a plan without steps.
    fn nothing(plan: &Plan) -> Self {
        Self {
            did_change: false,
            plan_id: plan.plan_id.clone(),
            change: None,
            kept: Vec::new(),
            turned_off_repos: Vec::new(),
            warnings: Vec::new(),
            git: None,
            reboot_required: false,
            log: None,
        }
    }
}

/// What a system is supposed to be, and what differs.
#[derive(Debug, Serialize)]
pub(crate) struct Status {
    /// The `tuxsculpt` that changed it last.
    pub(crate) version: String,
    pub(crate) installed: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) changed: Option<Timestamp>,
    pub(crate) config: Config,
    /// The numbers of the changes that can be undone, oldest first.
    pub(crate) changes: Vec<u32>,
    /// Whether `tuxsculpt` was updated, and the system has to follow before other changes.
    pub(crate) needs_migration: bool,
    /// A change that didn't finish.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) unfinished: Option<u32>,
    pub(crate) drift: Drift,
}

/// A plan, or why there is none.
type Planned = Result<Plan, Vec<Diagnostic>>;

/// A change with everything needed to run it.
struct Job {
    change: Change,
    record: Record,
    journal: Journal,
    is_resumed: bool,
}

/// Returns this computer's system if `config` is about it. With `mode`, the user already decided
/// that. Without it, a config that names another disk is for a new system.
pub(super) fn managed<'a>(
    runner: &'a System,
    config: Option<&Config>,
    mode: Option<Mode>,
) -> Result<Option<Managed<'a>>, Stop> {
    if mode == Some(Mode::Install) {
        return Ok(None);
    }
    let root = PathBuf::from("/");
    let state = State::read(&root).map_err(|problem| {
        // Asked for this system, so another one is no solution.
        if mode.is_some() {
            return Stop::not_ready(problem);
        }
        let fix = problem.fix.clone().unwrap_or_default();
        let other = " To install another system instead, add \"--mode install\".";
        Stop::not_ready(problem.fix(fix + other))
    })?;
    let hardware = || found(linux::detect());
    let mut is_new = false;
    let state = match state {
        Some(state) if mode.is_some() || config.is_none_or(|config| is_for(&state, config)) => {
            state
        }
        None => {
            let from_asahi = match config {
                Some(config) if has_asahi(&root) => taken_over(config, &hardware()?),
                _ => None,
            };
            let Some(state) = from_asahi else {
                return if mode.is_some() {
                    Err(Stop::not_ready(not_managed()))
                } else {
                    Ok(None)
                };
            };
            is_new = true;
            state
        }
        Some(_) => return Ok(None),
    };
    let mut managed = Managed {
        root,
        runner,
        cancel: runner.cancel.clone(),
        hardware: Some(hardware()?),
        today: Zoned::now().date(),
        state,
        is_new,
        check: preflight::check_change,
        look_up: preflight::look_up,
    };
    // Reading the packages and services needs no root access.
    if is_new {
        let software = managed.software()?;
        managed.state = managed.state.with_software(software);
    }
    Ok(Some(managed))
}

/// Returns whether the system in `root` is the one that Asahi's installer sets up.
fn has_asahi(root: &Path) -> bool {
    let release = fs::read_to_string(root.join("etc/os-release")).unwrap_or_default();
    let mut ids = release.lines().filter_map(|line| line.strip_prefix("ID="));
    ids.any(|id| id.trim_matches('"') == "fedora-asahi-remix")
}

/// Returns the state of a system that Asahi's installer set up for `config`, so the rest of the
/// config is a change to it. `None` when the config is for another computer or disk.
fn taken_over(config: &Config, hardware: &Hardware) -> Option<State> {
    if !hardware.is_apple_silicon() {
        return None;
    }
    // The config may name a disk of another Mac.
    let target = config.disk.as_ref()?.target.as_ref()?;
    hardware.disk(target.as_str())?;
    plan::installed_by_asahi(config, hardware).map(State::from_asahi)
}

/// Returns the hardware. Without it, a change would remove what only this hardware needs.
fn found(hardware: Result<Hardware, String>) -> Result<Hardware, Stop> {
    hardware.map_err(|reason| {
        let message = format!("Couldn't detect this computer's hardware. {reason}");
        let problem = Diagnostic::general("hardware_unknown", message);
        Stop::not_ready(problem.fix("Install lsblk if it's missing, then try again."))
    })
}

/// Returns this computer's system. Fails when `tuxsculpt` didn't install it.
pub(super) fn this_system(runner: &System) -> Result<Managed<'_>, Stop> {
    managed(runner, None, Some(Mode::Manage))?.ok_or_else(|| Stop::not_ready(not_managed()))
}

/// Returns whether a config is for the system in `state`, instead of for a new one.
fn is_for(state: &State, config: &Config) -> bool {
    let Some(disk) = &config.disk else {
        return true;
    };
    let known = state.config().disk.as_ref();
    let same_target =
        disk.target.is_none() || known.is_some_and(|known| known.target == disk.target);
    let path = |disk: &crate::config::storage::Disk| disk.image.as_ref()?.path.clone();
    same_target && (path(disk).is_none() || known.and_then(path) == path(disk))
}

fn not_managed() -> Diagnostic {
    let message = "This computer's system wasn't installed with tuxsculpt.".to_owned();
    Diagnostic::general("not_managed", message)
        .fix("To install a system, run \"tuxsculpt apply\" with a config that names a disk.")
}

/// Deletes what `tuxsculpt` remembers about this computer's system, and nothing else. Also works when
/// the state can't be read.
pub(crate) fn forget(agreed: &[&'static str]) -> Result<(), Stop> {
    if !is_root() {
        return Err(Stop::not_ready(needs_root(
            "Deleting what tuxsculpt remembers needs root access.",
        )));
    }
    let _lock = prepare()?;
    forget_in(Path::new("/"), agreed)
}

fn forget_in(root: &Path, agreed: &[&'static str]) -> Result<(), Stop> {
    let state = root.join(STATE_FILE.trim_start_matches('/'));
    let backups = root.join(BACKUPS);
    let changes = Record::all(root);
    if !state.exists() && !changes.exists() {
        return Err(Stop::not_ready(not_managed()));
    }
    if !agreed.contains(&super::CONFIRM) {
        let message = "Without its records, tuxsculpt can't change this system or undo changes anymore. The system itself stays as it is.";
        let problem = Diagnostic::general("needs_confirmation", message.to_owned())
            .fix(format!("If that's OK, add {}.", super::CONFIRM));
        return Err(Stop::new(Reason::NeedsConfirmation, vec![problem]));
    }
    let ignore_missing = |result: io::Result<()>| match result {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    // The state goes last, so that a failure can be tried again.
    ignore_missing(fs::remove_dir_all(changes))
        .and_then(|()| ignore_missing(fs::remove_dir_all(backups)))
        .and_then(|()| ignore_missing(fs::remove_file(state)))
        .map_err(|error| {
            let message = format!("Couldn't delete what tuxsculpt remembers: {error}.");
            let problem = Diagnostic::general("not_forgotten", message);
            Stop::new(Reason::Failed, vec![problem])
        })
}

impl Managed<'_> {
    /// Returns what plans the change to a config, for planning many times. Refuses while another
    /// change didn't finish, so nobody answers questions for nothing.
    pub(super) fn into_planner(self) -> Result<impl Fn(&Config) -> Planned + use<>, Stop> {
        self.is_ready()?;
        let edited = edited_files(&self.state, &self.root);
        let (state, hardware, today) = (self.state, self.hardware, self.today);
        Ok(move |config: &Config| {
            let now = Conditions {
                hardware: hardware.as_ref(),
                edited: &edited,
                today,
            };
            supported(state.change_to(config, &now)?, today)
        })
    }

    /// Runs commands on this system instead of in a chroot, without keeping copies.
    fn look(&self) -> Tracked<'_> {
        let nowhere = self.root.join("run/tuxsculpt/unused");
        Tracked::this_system(self.runner, &self.root, nowhere, BTreeMap::default())
    }

    fn unfinished(&self) -> Result<Option<(Record, Journal)>, Stop> {
        unfinished(&self.root, &self.state).map_err(|error| {
            let message = format!("Couldn't read the changes to this system: {error}.");
            Stop::not_ready(Diagnostic::general("invalid_change", message))
        })
    }

    /// Refuses a change while another one didn't finish, or before the migration to this version.
    fn is_ready(&self) -> Result<(), Stop> {
        none_unfinished(self.unfinished()?)?;
        self.is_migrated()
    }

    fn is_migrated(&self) -> Result<(), Stop> {
        if !self.state.is_outdated() {
            return Ok(());
        }
        let message = format!(
            "tuxsculpt was updated since version {}, and this system has to follow before it can change.",
            self.state.version
        );
        let problem = Diagnostic::general("needs_migration", message).fix(
            "Check the steps with \"tuxsculpt migrate --dry-run\". Then run \"tuxsculpt migrate --yes\".",
        );
        Err(Stop::new(Reason::NeedsMigration, vec![problem]))
    }

    /// Plans the change to `config`.
    pub(crate) fn plan(&self, config: &Config) -> Result<Plan, Stop> {
        self.is_migrated()?;
        supported(self.change(config)?, self.today)
            .map_err(|problems| Stop::new(Reason::NotReady, problems))
    }

    fn conditions<'c>(&'c self, edited: &'c BTreeMap<String, Vec<String>>) -> Conditions<'c> {
        Conditions {
            hardware: self.hardware.as_ref(),
            edited,
            today: self.today,
        }
    }

    fn change(&self, config: &Config) -> Result<Change, Stop> {
        let edited = edited_files(&self.state, &self.root);
        let change = self.state.change_to(config, &self.conditions(&edited));
        change.map_err(|problems| Stop::new(Reason::InvalidConfig, problems))
    }

    /// Plans what this version sets up in another way than the one that changed the system last.
    /// `config` takes the place of the saved one.
    pub(crate) fn plan_migration(&self, config: Option<&Config>) -> Result<Plan, Stop> {
        none_unfinished(self.unfinished()?)?;
        self.migration(config).map(|change| change.plan)
    }

    fn migration(&self, config: Option<&Config>) -> Result<Change, Stop> {
        if let Some(config) = config {
            return self.change(config);
        }
        self.change(self.state.config()).map_err(|mut stop| {
            const OTHER: &str = "To change the config first, get it from \"config\" in \"tuxsculpt status --json\", then use \"tuxsculpt migrate -c <config>\".";
            for problem in stop.problems.iter_mut().filter(|problem| problem.is_error()) {
                let fix = problem.fix.take().map_or_default(|fix| fix + " ");
                problem.fix = Some(fix + OTHER);
            }
            stop
        })
    }

    /// Makes the system what this version sets up for its config, and brings the records up to date.
    pub(crate) fn migrate(&self, request: &Request) -> Result<Changed, Stop> {
        none_unfinished(self.unfinished()?)?;
        let change = self.migration(request.config)?;
        let applied = change.plan.steps.is_empty().then(|| change.applied.clone());
        let changed = self.start(self.job(change, None), request)?;
        if let Some(applied) = applied.filter(|_| self.state.is_outdated()) {
            self.back_up()?;
            self.state
                .migrated(applied)
                .save(&self.root)
                .map_err(|error| state_not_saved(&error))?;
        }
        Ok(changed)
    }

    /// Plans the upgrade to `release`, or to the newest one when it's left out.
    pub(crate) fn plan_upgrade(&self, release: Option<&str>) -> Result<Plan, Stop> {
        none_unfinished(self.unfinished()?)?;
        self.upgraded(release).map(|change| change.plan)
    }

    /// Upgrades to `release`, or to the newest one when it's left out. It also does what a migration
    /// would, because the release that the system has may have ended.
    pub(crate) fn upgrade(
        &self,
        release: Option<&str>,
        request: &Request,
    ) -> Result<Changed, Stop> {
        none_unfinished(self.unfinished()?)?;
        self.start(self.job(self.upgraded(release)?, None), request)
    }

    fn upgraded(&self, release: Option<&str>) -> Result<Change, Stop> {
        let edited = edited_files(&self.state, &self.root);
        let repos = repos_in_use(&self.state, &self.root);
        let change = self
            .state
            .upgrade_to(release, &repos, &self.conditions(&edited))
            .map_err(|problems| Stop::new(Reason::InvalidConfig, problems))?;
        if let Some(change) = change {
            return Ok(change);
        }
        // Nothing to upgrade, which is a change without steps.
        self.is_migrated()?;
        self.change(self.state.config())
    }

    /// Keeps a copy of a state that this version replaces.
    fn back_up(&self) -> Result<(), Stop> {
        if !self.state.is_outdated() {
            return Ok(());
        }
        self.state.back_up(&self.root).map_err(|error| {
            let message = format!("Couldn't keep a copy of {STATE_FILE}: {error}.");
            Stop::not_ready(Diagnostic::general("folder_not_usable", message))
        })
    }

    /// Compares the system with what was applied last.
    pub(crate) fn status(&self) -> Result<Status, Stop> {
        let state = &self.state;
        let found = self.software()?;
        Ok(Status {
            version: state.version.clone(),
            installed: state.installed,
            changed: state.changed,
            config: state.config().clone(),
            changes: state.changes.clone(),
            needs_migration: state.is_outdated(),
            unfinished: self.unfinished()?.map(|(record, _)| record.number),
            drift: Drift::of(state, &self.root, &found),
        })
    }

    fn software(&self) -> Result<Software, Stop> {
        let config = self.state.config();
        let resolved = resolve(config, self.hardware.as_ref()).ok_or_else(|| {
            let message = "The saved config can't be used anymore.".to_owned();
            Stop::not_ready(Diagnostic::general("invalid_state", message))
        })?;
        let tracked = self.look();
        inventory::software(Chroot { runner: &tracked }, &resolved)
            .map_err(|failure| Stop::not_ready(failure.into_diagnostic()))
    }

    /// Applies a config, or continues an unfinished change. Returns `None` when there's no change to
    /// continue.
    pub(crate) fn apply(&self, request: &Request) -> Result<Option<Changed>, Stop> {
        let unfinished = self.unfinished()?;
        if request.resume {
            let Some((record, journal)) = unfinished else {
                // An interrupted install could be continued instead, but not when asked for this
                // system.
                return if request.mode == Some(Mode::Manage) {
                    Err(Stop::not_ready(nothing_to_resume()))
                } else {
                    Ok(None)
                };
            };
            let job = resume(record, journal, request.config)?;
            return self.start(job, request).map(Some);
        }
        none_unfinished(unfinished)?;
        self.is_migrated()?;
        let config = request.config.cloned().unwrap_or_default();
        let change = self.change(&config)?;
        self.start(self.job(change, None), request).map(Some)
    }

    /// Plans compiling the kernel again, as `version` or as the one it has now.
    pub(crate) fn plan_rebuild(&self, version: Option<&str>) -> Result<Plan, Stop> {
        self.rebuilt(version).map(|change| change.plan)
    }

    /// Compiles the kernel again, as `version` or as the one it has now.
    pub(crate) fn rebuild(
        &self,
        version: Option<&str>,
        request: &Request,
    ) -> Result<Changed, Stop> {
        self.is_ready()?;
        self.start(self.job(self.rebuilt(version)?, None), request)
    }

    fn rebuilt(&self, version: Option<&str>) -> Result<Change, Stop> {
        self.is_migrated()?;
        let edited = edited_files(&self.state, &self.root);
        let now = self.conditions(&edited);
        let Some(change) = self.state.compile_kernel(version, &now) else {
            let message = "This system's kernel wasn't compiled from source.".to_owned();
            let problem = Diagnostic::general("no_compiled_kernel", message);
            return Err(Stop::not_ready(problem.fix(
                "To compile one, set \"build\" to \"source\" under \"kernel\" in the config, and apply it.",
            )));
        };
        change.map_err(|problems| Stop::new(Reason::InvalidConfig, problems))
    }

    /// Plans going back to before change `number`, or before the last one.
    pub(crate) fn plan_undo(&self, number: Option<u32>) -> Result<Plan, Stop> {
        self.undo_job(number).map(|job| job.change.plan)
    }

    /// Goes back to before change `number`, or before the last one.
    pub(crate) fn undo(&self, number: Option<u32>, request: &Request) -> Result<Changed, Stop> {
        self.start(self.undo_job(number)?, request)
    }

    fn job(&self, change: Change, undoes: Option<u32>) -> Job {
        let number = self.state.last_change() + 1;
        let record = Record::new(number, undoes, self.state.clone(), &change);
        self.job_for(change, record)
    }

    fn job_for(&self, change: Change, record: Record) -> Job {
        let (plan, resolved) = (&change.plan, &change.resolved);
        let hardware = self.hardware.clone();
        Job {
            journal: Journal::new(&plan.plan_id, self.today, &resolved.config, hardware),
            change,
            record,
            is_resumed: false,
        }
    }

    fn undo_job(&self, number: Option<u32>) -> Result<Job, Stop> {
        let unfinished = self.unfinished()?;
        let half_done = match unfinished {
            // Going back again would only repeat it.
            Some((record, journal)) if record.is_undo() => {
                return resume(record, journal, None);
            }
            other => other,
        };
        // Without its copy of /boot, going back to the snapshot would leave nothing to start.
        let is_backed_up = half_done
            .as_ref()
            .is_none_or(|(record, journal)| record.is_backed_up(journal));
        let half_done = half_done.map(|(record, _)| record);
        let last = half_done
            .as_ref()
            .map_or(self.state.last_change(), |record| record.number);
        let mut possible = self.state.changes.clone();
        possible.extend(half_done.as_ref().map(|record| record.number));
        let Some(first) = number.or_else(|| possible.last().copied()) else {
            let message = "There's no change to undo.".to_owned();
            return Err(Stop::not_ready(Diagnostic::general(
                "nothing_to_undo",
                message,
            )));
        };
        if !possible.contains(&first) {
            let numbers: Vec<_> = possible.iter().map(u32::to_string).collect();
            let message = format!("There's no change {first} to undo.");
            let problem = Diagnostic::general("unknown_change", message);
            return Err(Stop::not_ready(if numbers.is_empty() {
                problem
            } else {
                problem.fix(format!("Use one of these: {}.", numbers.join(", ")))
            }));
        }

        let target = self.record(first)?;
        let files = self.originals(first, last)?;
        let recorded = Recorded {
            services: self.turned_off(&target, last)?,
            files: files.keys().cloned().collect(),
            updated_packages: self.updated_packages(first, last)?,
        };
        let now = half_done
            .as_ref()
            .map_or_else(|| self.state.clone(), Record::interrupted);
        let mut edited = edited_files(&self.state, &self.root);
        if let Some(record) = &half_done {
            // The change itself wrote these.
            let written = self.originals(record.number, record.number)?;
            edited.retain(|path, _| !written.contains_key(path));
        }
        let has_snapshot =
            first == last && is_backed_up && self.has_snapshot(&target, half_done.is_some())?;
        if !has_snapshot {
            self.has_packages_from_before(&target, half_done.as_ref())?;
        }
        let change = target.go_back(&now, has_snapshot, &recorded, &self.conditions(&edited));
        let change = change.map_err(|problems| Stop::new(Reason::NotReady, problems))?;
        let record = Record::new(last + 1, Some(first), self.state.clone(), &change);
        Ok(self.job_for(change, record))
    }

    /// Refuses to go back to before `target` when the packages are from another release of the distro.
    /// Nothing installs older ones. `half_done` is the change that didn't finish.
    fn has_packages_from_before(
        &self,
        target: &Record,
        half_done: Option<&Record>,
    ) -> Result<(), Stop> {
        let is_new = half_done.is_some_and(|record| {
            record.new_release().is_some_and(|next| {
                record.has_new_release || upgrade::is_installed(&self.root, &next)
            })
        });
        if !is_new && target.had_release(self.state.release()) {
            return Ok(());
        }
        let message = "This system has the packages of another release since then, and there's no snapshot to go back to.";
        let problem = Diagnostic::general("needs_snapshot", message.to_owned());
        Err(Stop::not_ready(problem.fix(if is_new {
            "Continue the upgrade with \"tuxsculpt apply --resume\"."
        } else {
            "Undo only the changes after the upgrade, or reinstall the system."
        })))
    }

    fn record(&self, number: u32) -> Result<Record, Stop> {
        Record::read(&self.root, number)
            .map_err(|error| Stop::not_ready(unreadable(number, &error).into_diagnostic()))
    }

    fn originals(&self, first: u32, last: u32) -> Result<Originals, Stop> {
        let numbers: Vec<_> = (first..=last).collect();
        originals(&self.root, &numbers)
            .map_err(|error| Stop::not_ready(unreadable(first, &error).into_diagnostic()))
    }

    /// Returns whether one of the changes from `first` to `last` updated every package.
    fn updated_packages(&self, first: u32, last: u32) -> Result<bool, Stop> {
        for number in first..=last {
            if self.record(number)?.updates_packages() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns the services that were on before the change `target`, and that it or a later one
    /// turned off.
    fn turned_off(&self, target: &Record, last: u32) -> Result<Vec<String>, Stop> {
        let mut services = BTreeSet::new();
        for number in target.number..=last {
            services.extend(self.record(number)?.turned_off);
        }
        let services = services
            .into_iter()
            .filter(|service| target.was_on(service));
        Ok(services.collect())
    }

    /// Returns whether going back to the snapshot of a change loses nothing that happened since.
    fn has_snapshot(&self, record: &Record, is_unfinished: bool) -> Result<bool, Stop> {
        // A change that removes Snapper leaves its snapshots behind, and nothing to use them with.
        if !record.keeps_snapshots() {
            return Ok(false);
        }
        let Some(number) = record.snapshot else {
            return Ok(false);
        };
        let tracked = self.look();
        let chroot = Chroot { runner: &tracked };
        let stop = |failure: Failure| Stop::not_ready(failure.into_diagnostic());
        if !snapshots::is_there(chroot, number).map_err(stop)? {
            return Ok(false);
        }
        if is_unfinished {
            return Ok(true);
        }
        let Some(after) = record.snapshot_after else {
            return Ok(false);
        };
        let distro = self.state.config().distro.as_ref();
        let Some(distro) = distro.and_then(|distro| distro.name) else {
            return Ok(false);
        };
        let now = inventory::versions(chroot, distro).map_err(stop)?;
        Ok(record.left_versions(&now) && snapshots::is_there(chroot, after).map_err(stop)?)
    }

    /// Saves the state of a system that Asahi's installer just set up. Continuing and undoing start
    /// from it, also when the first change stops halfway.
    fn save_first_state(&self) -> Result<(), Stop> {
        if !self.is_new {
            return Ok(());
        }
        let saved = self.state.clone().save(&self.root);
        saved.map_err(|error| state_not_saved(&error))
    }

    /// Returns the part of a plan that comes before a restart. `None` when it needs none, or when the
    /// restart installed the upgrade already.
    fn until_restart(&self, change: &Change) -> Option<Plan> {
        let plan = &change.plan;
        let mut steps = plan.steps.iter();
        let restart = steps.position(|step| step.action == Action::Restart)?;
        let release = &change.resolved.target.release;
        (!upgrade::is_installed(&self.root, release)).then(|| Plan {
            steps: plan.steps[..restart].to_vec(),
            ..plan.clone()
        })
    }

    /// Looks for reasons not to start what's left of a change. What's done needs nothing anymore: an
    /// upgrade that's installed took the space it needed.
    fn is_possible(&self, change: &Change, record: &Record, journal: &Journal) -> Result<(), Stop> {
        let steps = change.plan.steps.iter();
        let left = Plan {
            steps: steps
                .filter(|step| !journal.is_done(&step.id))
                .cloned()
                .collect(),
            ..change.plan.clone()
        };
        let problems = (self.check)(&self.look(), &left, &change.resolved);
        let mut problems = problems.map_err(|failure| match failure {
            Failure::Cancelled => Stop::new(Reason::Cancelled, vec![cancelled(record)]),
            Failure::Problem(problem) => Stop::not_ready(*problem),
        })?;
        let before = self.state.config();
        let updates = left
            .steps
            .iter()
            .any(|step| step.action == Action::UpdateSystem);
        if updates
            && has_mirrors(before)
            && let Some(release) = moved_ubuntu(before, &left, self.look_up)
        {
            problems.extend(apt::mirrors_problem(&self.root, &release));
        }
        if problems.is_empty() {
            return Ok(());
        }
        Err(Stop::new(Reason::NotReady, problems))
    }

    /// Checks that the change can be made and that the user agreed to it, and makes it.
    fn start(&self, job: Job, request: &Request) -> Result<Changed, Stop> {
        let Job {
            change,
            record,
            mut journal,
            is_resumed,
        } = job;
        let plan = &change.plan;
        let unsupported = support::unsupported(&change.complete, &change.resolved, journal.date);
        // Going back without installing anything also works when the old release has ended.
        let only_goes_back =
            restores_snapshot(plan) || (record.is_undo() && !preflight::uses_network(plan));
        if !unsupported.is_empty() && !only_goes_back {
            return Err(Stop::new(Reason::NotReady, unsupported));
        }
        agreed_to(plan, request, !plan.steps.is_empty())?;
        if plan.steps.is_empty() {
            return Ok(Changed::nothing(plan));
        }
        let until_restart = self.until_restart(&change);
        if until_restart.is_some() {
            // The restart may have been tried already, and dnf forgets an upgrade that failed.
            journal.forget(|step| step.starts_with("upgrade."));
        }
        proxy::choose(&change.resolved.config, request.secrets);
        self.is_possible(&change, &record, &journal)?;

        let folder = Record::folder(&self.root, record.number);
        let log = folder.join(log::FILE_NAME);
        let undoes = record.undoes;
        let stop = |failure: Failure| stopped(failure, &record, &log);
        self.save_first_state()?;
        if !is_resumed {
            self.back_up()?;
            record.create(&self.root).map_err(|error| {
                let message = format!("Couldn't create the folder {}: {error}.", folder.display());
                Stop::not_ready(Diagnostic::general("folder_not_usable", message))
            })?;
        }
        journal
            .add_folder(&folder)
            .map_err(|error| stop(journal::not_saved(&error)))?;
        start_log(&folder, plan, record.number, is_resumed);
        let goal = undoes.map(|first| {
            let target = self.record(first)?;
            Ok((
                target.into_before(),
                self.originals(first, record.number - 1)?,
            ))
        });
        let goal = goal.transpose()?;
        let _awake = Awake::start("Changing the system");
        let files = journal.files.clone();
        let tracked = Tracked::this_system(self.runner, &self.root, folder.join("files"), files);
        let installer = Installer::for_installed(
            &tracked,
            &change.resolved,
            &change.complete,
            request.secrets,
            Installed {
                layout: self.state.layout(),
                may_create_ssh_key: record.may_create_ssh_key(),
            },
        );
        let session = Session {
            work: Changer {
                installer,
                tracked: &tracked,
                change: &change,
                root: &self.root,
                before: &self.state,
                record: record.clone(),
                goal,
                look_up: self.look_up,
            },
            tracked: &tracked,
            journal,
            cancel: self.cancel.clone(),
            format: request.format,
            installed_folder: None,
        };
        let done = session.run(until_restart.as_ref().unwrap_or(plan));
        log::remove_folder(&folder);
        let done = done.map_err(stop)?;
        if until_restart.is_some() {
            progress::needs_restart(request.format);
        }
        Ok(Changed {
            did_change: true,
            plan_id: plan.plan_id.clone(),
            change: Some(done.record.number),
            warnings: if done.record.is_undo() {
                plan.warnings.clone()
            } else {
                Vec::new()
            },
            kept: done.record.kept,
            turned_off_repos: done.record.turned_off_repos,
            git: done.installer.into_git_setup(),
            reboot_required: until_restart.is_some(),
            log: Some(log),
        })
    }
}

/// Writes the log of change `number` to `folder` too, from now on.
fn start_log(folder: &Path, plan: &Plan, number: u32, is_resumed: bool) {
    if let Err(error) = log::add_folder(folder) {
        eprintln!(
            "Couldn't create the log {}: {error}. The change continues without it.",
            folder.join(log::FILE_NAME).display()
        );
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        plan_id = plan.plan_id,
        change = number,
        is_resumed,
        "Started"
    );
}

fn restores_snapshot(plan: &Plan) -> bool {
    let mut actions = plan.steps.iter().map(|step| &step.action);
    actions.any(|action| matches!(action, Action::RestoreSnapshot { .. }))
}

fn state_not_saved(error: &io::Error) -> Stop {
    let message = format!("Couldn't write {STATE_FILE}: {error}.");
    Stop::not_ready(Diagnostic::general("folder_not_usable", message))
}

fn nothing_to_resume() -> Diagnostic {
    let message = "There's no unfinished change to continue.".to_owned();
    Diagnostic::general("nothing_to_resume", message).fix("Start again without \"--resume\".")
}

/// Refuses another change while one didn't finish.
fn none_unfinished(unfinished: Option<(Record, Journal)>) -> Result<(), Stop> {
    let Some((record, _)) = unfinished else {
        return Ok(());
    };
    let message = format!("Change {} didn't finish.", record.number);
    let fix = if record.is_undo() {
        RESUME_UNDO
    } else {
        RESUME
    };
    let problem = Diagnostic::general("unfinished_change", message);
    Err(Stop::not_ready(problem.fix(fix)))
}

/// Plans the rest of an unfinished change, from what it recorded.
fn resume(record: Record, journal: Journal, config: Option<&Config>) -> Result<Job, Stop> {
    // Passwords aren't changed when going back.
    let config = config.filter(|_| !record.is_undo());
    if record.needs_password_hash(&journal) && config.is_none() {
        let problem = super::needs_config();
        return Err(Stop::new(Reason::NeedsConfirmation, vec![problem]));
    }
    let resolved = match config {
        Some(config) => {
            let edited = BTreeMap::new();
            let change = journal
                .plan_again(Some(config), |config, hardware, today| {
                    let now = Conditions {
                        hardware: hardware.as_ref(),
                        edited: &edited,
                        today,
                    };
                    record.change_to(config, &now)
                })
                .map_err(|problems| Stop::new(Reason::InvalidConfig, problems))?;
            if change.plan.plan_id != journal.plan_id {
                let message = "The unfinished change had another plan, so it can't be continued with this config.";
                let problem = Diagnostic::general("plan_changed", message.to_owned());
                return Err(Stop::not_ready(problem.fix(
                    "Run \"tuxsculpt apply --resume\" without a config to continue it, or \"tuxsculpt undo\" to go back.",
                )));
            }
            Some(change.resolved)
        }
        None => journal.plan_again(None, |config, hardware, _| {
            resolve(config, hardware.as_ref())
        }),
    };
    let resolved = resolved.ok_or_else(|| {
        let message = "What the unfinished change did can't be used anymore.".to_owned();
        Stop::not_ready(Diagnostic::general("invalid_change", message))
    })?;
    Ok(Job {
        change: record.to_change(&journal.plan_id, resolved),
        record,
        journal,
        is_resumed: true,
    })
}

/// Says what can be done about a change that stopped halfway.
fn stopped(failure: Failure, record: &Record, log: &Path) -> Stop {
    let (reason, mut problem) = match failure {
        Failure::Cancelled => (Reason::Cancelled, cancelled(record)),
        Failure::Problem(problem) => (Reason::Failed, *problem),
    };
    let needs_other_config = problem.fix.as_deref() == Some(IN_CONFIG);
    problem.fix = Some(
        match (record.undoes, needs_other_config) {
            (Some(_), _) => RESUME_UNDO,
            (None, true) => CHANGE_CONFIG,
            (None, false) => RESUME,
        }
        .to_owned(),
    );
    Stop {
        reason,
        problems: vec![problem],
        log: Some(log.to_owned()),
    }
}

fn cancelled(record: &Record) -> Diagnostic {
    let message = format!("Change {} was stopped before it finished.", record.number);
    Diagnostic::general("cancelled", message)
}

/// Returns the plan of a change to another config, or what it can't carry out yet.
fn supported(change: Change, today: Date) -> Planned {
    let found = support::unsupported(&change.complete, &change.resolved, today);
    if found.is_empty() {
        return Ok(change.plan);
    }
    Err([found, change.plan.warnings].concat())
}

#[cfg(test)]
mod tests;
