//! Installs a system by running the steps of a plan.

pub(crate) mod arrival;
mod change;
mod command;
mod devices;
mod files;
pub(crate) mod migrate;
mod preflight;
mod records;
pub(crate) mod rescue;
mod session;
mod state;
mod target;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod toolbox;

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use jiff::{Zoned, civil::Date};
use serde::Serialize;

#[cfg(test)]
pub(crate) use self::change::Drift;
pub(crate) use self::{
    change::{Changed, Status, forget},
    records::{from_disk, from_this_computer},
    session::progress::Format,
    state::Differences,
    target::users::git::GitSetup,
};
use self::{
    command::{Runner, System, cancel::Cancel, tracked::Tracked},
    session::{
        Session, Work as _,
        journal::{self, Journal},
        lock::{self, Lock, LockError},
    },
    target::Installer,
};
use crate::{
    config::{Config, storage::Disk},
    detect::{Hardware, linux},
    diagnostic::Diagnostic,
    plan::{Action, Mode, Plan, plan},
    readiness::{CONFIRM, MISSING_SECRET, SETUP_MODE_CODE, Secrets, missing, proxy, support},
    record::log,
    resolve::{Resolved, resolve},
};

/// Where logs and the journal are while installing. It's in memory, so it's gone after a restart.
const FOLDER: &str = "/run/tuxsculpt";
/// Where the new system is mounted. It's below `/run`, so it can't hide anything of this system.
const TARGET: &str = "/run/tuxsculpt/target";
/// Where they're kept on the new system.
const INSTALLED_FOLDER: &str = "/var/log/tuxsculpt";
/// The solution of a problem that only another config solves.
const IN_CONFIG: &str = "Change the config, then install again without \"--resume\".";

/// Why an install step stopped.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The user asked for it.
    Cancelled,
    /// Something went wrong.
    Problem(Box<Diagnostic>),
}

impl Failure {
    fn problem(code: &'static str, message: String) -> Self {
        Self::Problem(Box::new(Diagnostic::general(code, message)))
    }

    /// A problem that only a change to the config solves. The plan changes with the config, so the
    /// install can't be continued.
    fn in_config(code: &'static str, message: String) -> Self {
        let problem = Diagnostic::general(code, message).fix(IN_CONFIG);
        Self::Problem(Box::new(problem))
    }

    pub(crate) fn into_diagnostic(self) -> Diagnostic {
        match self {
            Self::Cancelled => Diagnostic::general(
                "cancelled",
                "The install was stopped before it finished.".to_owned(),
            ),
            Self::Problem(problem) => *problem,
        }
    }
}

/// Returns whether a command worked, for commands that answer a question by failing.
fn succeeded<T>(result: Result<T, Failure>) -> Result<bool, Failure> {
    result.map(|_| true).or_else(|failure| match failure {
        Failure::Problem(_) => Ok(false),
        Failure::Cancelled => Err(failure),
    })
}

/// Returns the problem of a command that only root can run, because of what `message` says.
fn needs_root(message: &str) -> Diagnostic {
    Diagnostic::general("needs_root", message.to_owned())
        .fix("Run the same command with sudo. Add \"--preserve-env\" if your secrets are in environment variables.")
}

const INSTALL_NEEDS_ROOT: &str = "Installing a system needs root access.";

/// What the user asked for.
pub(crate) struct Request<'a> {
    /// The config. Continuing an install also works without it, unless it has password hashes.
    pub(crate) config: Option<&'a Config>,
    /// Whether to install a system or change this one. Decided by the config when left out.
    pub(crate) mode: Option<Mode>,
    /// Continue an interrupted install.
    pub(crate) resume: bool,
    /// The only plan the user agreed to.
    pub(crate) plan_id: Option<&'a str>,
    /// The flags the user agreed to risks with, such as `--yes`.
    pub(crate) agreed: Vec<&'static str>,
    pub(crate) secrets: &'a Secrets,
    pub(crate) install_tools: bool,
    /// The computer, when it can't be detected from here. Detected when left out.
    pub(crate) hardware: Option<&'a Hardware>,
    pub(crate) format: Format,
}

/// Why nothing was installed, or only a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    InvalidConfig,
    /// This computer isn't ready, or the plan changed.
    NotReady,
    Failed,
    NeedsConfirmation,
    /// `tuxsculpt` was updated, and the system has to follow first.
    NeedsMigration,
    Cancelled,
    /// Another install is running.
    Locked,
}

#[derive(Debug)]
pub(crate) struct Stop {
    pub(crate) reason: Reason,
    pub(crate) problems: Vec<Diagnostic>,
    /// The log, when there's one.
    pub(crate) log: Option<PathBuf>,
}

impl Stop {
    fn new(reason: Reason, problems: Vec<Diagnostic>) -> Self {
        Self {
            reason,
            problems,
            log: None,
        }
    }

    fn not_ready(problem: Diagnostic) -> Self {
        Self::new(Reason::NotReady, vec![problem])
    }
}

/// A finished install.
#[derive(Debug, Serialize)]
pub(crate) struct Installed {
    pub(crate) plan_id: String,
    /// The disk image, when that's what was built.
    pub(crate) image: Option<String>,
    /// Unlocks the disk when every other way fails. It's nowhere else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recovery_key: Option<String>,
    /// The Git setup, when the config has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) git: Option<GitSetup>,
    /// The log on the computer that ran the install.
    pub(crate) log: PathBuf,
}

/// A plan with everything needed to run it.
struct Job {
    plan: Plan,
    resolved: Resolved,
    journal: Journal,
}

impl Job {
    fn new(config: &Config, hardware: Option<Hardware>, date: Date) -> Result<Self, Stop> {
        let plan = plan(config, hardware.as_ref(), date)
            .map_err(|problems| Stop::new(Reason::InvalidConfig, problems))?;
        let resolved = resolve(config, hardware.as_ref()).ok_or_else(|| {
            let message = "The config can't be installed.".to_owned();
            let problem = Diagnostic::general("invalid_config", message);
            Stop::new(Reason::InvalidConfig, vec![problem])
        })?;
        if resolved.is_apple_silicon() {
            let message = "On Macs with Apple's own processor, only Asahi's installer can install Linux, and it runs in macOS.";
            let problem = Diagnostic::general("needs_asahi", message.to_owned());
            return Err(Stop::not_ready(problem.fix(
                "In macOS, run \"tuxsculpt apple-silicon-prepare\" with this config.",
            )));
        }
        let journal = Journal::new(&plan.plan_id, date, config, hardware);
        Ok(Self {
            plan,
            resolved,
            journal,
        })
    }

    /// Checks that the plan can be installed, and that the user agreed to it.
    fn check(&self, request: &Request) -> Result<(), Stop> {
        let unsupported = support::unsupported(&self.plan, &self.resolved, self.journal.date);
        if !unsupported.is_empty() {
            return Err(Stop::new(Reason::NotReady, unsupported));
        }
        proxy::choose(&self.resolved.config, request.secrets);
        agreed_to(&self.plan, request, true)
    }
}

/// Checks that the user agreed to this plan. One that does nothing only has to be the right one.
fn agreed_to(plan: &Plan, request: &Request, does_anything: bool) -> Result<(), Stop> {
    if request.plan_id.is_some_and(|id| id != plan.plan_id) {
        return Err(Stop::not_ready(
            Diagnostic::general(
                "plan_changed",
                "The plan isn't the one you agreed to. The config, the system or tuxsculpt changed since."
                    .to_owned(),
            )
            .fix("Run \"tuxsculpt plan\" again, check it, and use its new ID."),
        ));
    }
    let missing = if does_anything {
        missing(plan, &request.agreed, Some(request.secrets))
    } else {
        Vec::new()
    };
    if !missing.is_empty() {
        return Err(Stop::new(Reason::NeedsConfirmation, missing));
    }
    Ok(())
}

/// What applying a config did.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Outcome {
    Installed(Installed),
    Changed(Changed),
}

/// Installs a system, changes this one, or continues either. Never asks anything.
pub(crate) fn apply(request: &Request) -> Result<Outcome, Stop> {
    // Before looking at the disks, because another install uses them. Without root access, the
    // config is still checked first.
    let lock = is_root().then(prepare).transpose()?;
    let system = this_computer();
    if let Some(managed) = change::managed(&system, request.config, request.mode)? {
        system.cancel.listen().map_err(|error| no_signals(&error))?;
        if let Some(changed) = managed.apply(request)? {
            return Ok(Outcome::Changed(changed));
        }
    }
    install(request, lock.as_ref()).map(Outcome::Installed)
}

/// Plans the change to this computer's system. Returns `None` when `config` is for a new one.
pub(crate) fn plan_change(config: &Config, mode: Option<Mode>) -> Result<Option<Plan>, Stop> {
    let system = this_computer();
    let Some(managed) = change::managed(&system, Some(config), mode)? else {
        return Ok(None);
    };
    managed.plan(config).map(Some)
}

/// Returns whether `tuxsculpt` installed this computer's system. Doesn't need root access.
pub(crate) fn is_managed() -> bool {
    Path::new(state::STATE_FILE).exists()
}

/// Returns what plans changes to this computer's system, for planning many times.
pub(crate) fn planner() -> Result<impl Fn(&Config) -> Result<Plan, Vec<Diagnostic>>, Stop> {
    change::this_system(&this_computer())?.into_planner()
}

/// Compares this computer's system with what was applied last.
pub(crate) fn status() -> Result<Status, Stop> {
    change::this_system(&this_computer())?.status()
}

/// Plans compiling this system's kernel again, as `version` or as the one it has now.
pub(crate) fn plan_kernel_rebuild(version: Option<&str>) -> Result<Plan, Stop> {
    change::this_system(&this_computer())?.plan_rebuild(version)
}

/// Compiles this system's kernel again, as `version` or as the one it has now.
pub(crate) fn rebuild_kernel(version: Option<&str>, request: &Request) -> Result<Changed, Stop> {
    change_this_system(|managed| managed.rebuild(version, request))
}

/// Plans what this version sets up in another way than the one that changed this system last.
pub(crate) fn plan_migration(config: Option<&Config>) -> Result<Plan, Stop> {
    change::this_system(&this_computer())?.plan_migration(config)
}

/// Makes this system what this version sets up, and brings its records up to date.
pub(crate) fn migrate(request: &Request) -> Result<Changed, Stop> {
    change_this_system(|managed| managed.migrate(request))
}

/// Plans the upgrade of this system to another release of its distro.
pub(crate) fn plan_upgrade(release: Option<&str>) -> Result<Plan, Stop> {
    change::this_system(&this_computer())?.plan_upgrade(release)
}

/// Upgrades this system to another release of its distro.
pub(crate) fn upgrade(release: Option<&str>, request: &Request) -> Result<Changed, Stop> {
    change_this_system(|managed| managed.upgrade(release, request))
}

/// Calls `change` with this computer's system, while no other `tuxsculpt` can change it.
fn change_this_system(
    change: impl FnOnce(&change::Managed) -> Result<Changed, Stop>,
) -> Result<Changed, Stop> {
    let _lock = is_root().then(prepare).transpose()?;
    let system = this_computer();
    let managed = change::this_system(&system)?;
    system.cancel.listen().map_err(|error| no_signals(&error))?;
    change(&managed)
}

/// Plans going back to before change `number`, or before the last one.
pub(crate) fn plan_undo(number: Option<u32>) -> Result<Plan, Stop> {
    change::this_system(&this_computer())?.plan_undo(number)
}

/// Goes back to before change `number`, or before the last one.
pub(crate) fn undo(number: Option<u32>, request: &Request) -> Result<Changed, Stop> {
    change_this_system(|managed| managed.undo(number, request))
}

fn this_computer() -> System {
    System {
        cancel: Cancel::default(),
    }
}

fn no_signals(error: &std::io::Error) -> Stop {
    let message = format!("Couldn't listen for Ctrl+C: {error}.");
    Stop::not_ready(Diagnostic::general("signals_failed", message))
}

fn install(request: &Request, lock: Option<&Lock>) -> Result<Installed, Stop> {
    if request.resume && lock.is_some() {
        let job = interrupted(request)?;
        job.check(request)?;
        return run(job, request);
    }
    if request.resume {
        return Err(Stop::not_ready(needs_root(INSTALL_NEEDS_ROOT)));
    }
    let hardware = request.hardware.cloned();
    let mut hardware = hardware.or_else(|| linux::detect().ok());
    let config = request.config.cloned().unwrap_or_default();
    if let Some(hardware) = hardware.as_mut().filter(|_| lock.is_some()) {
        rescue::kept::find(&this_computer(), &config, hardware, request.secrets)?;
    }
    let job = Job::new(&config, hardware, Zoned::now().date())?;
    job.check(request)?;
    if lock.is_none() {
        return Err(Stop::not_ready(needs_root(INSTALL_NEEDS_ROOT)));
    }
    run(job, request)
}

/// Finds the folders that `config` keeps on this computer, and adds them to `hardware`. Without root
/// access, it leaves them out, which validation reports.
pub(crate) fn find_kept(
    config: &Config,
    hardware: &mut Hardware,
    secrets: &Secrets,
) -> Result<(), Stop> {
    let keeps = config
        .disk
        .as_ref()
        .is_some_and(|disk| !disk.kept().is_empty());
    if !keeps || !is_root() {
        return Ok(());
    }
    let _lock = prepare()?;
    rescue::kept::find(&this_computer(), config, hardware, secrets)
}

/// Checks this computer, without changing anything unless `install_tools` is set.
pub(crate) fn check_computer(config: &Config, install_tools: bool) -> Result<(), Stop> {
    let mut hardware = linux::detect().ok();
    let secrets = Secrets::from_environment();
    if let Some(hardware) = &mut hardware {
        find_kept(config, hardware, &secrets)?;
    }
    let job = Job::new(config, hardware, Zoned::now().date())?;
    let unsupported = support::unsupported(&job.plan, &job.resolved, job.journal.date);
    if !unsupported.is_empty() {
        return Err(Stop::new(Reason::NotReady, unsupported));
    }
    proxy::choose(config, &secrets);
    let system = System {
        cancel: Cancel::default(),
    };
    check_ready(&system, &job, &secrets, install_tools)
}

fn check_ready(
    runner: &dyn Runner,
    job: &Job,
    secrets: &Secrets,
    install_tools: bool,
) -> Result<(), Stop> {
    let found = preflight::check(runner, &job.plan, &job.resolved, secrets, install_tools);
    // An install that continues may have added its keys already.
    let mut steps = job.plan.steps.iter();
    let is_new = !steps.any(|step| job.journal.is_done(&step.id));
    let found = found.map(|mut problems| {
        let has_it = |problem: &Diagnostic| problem.code == SETUP_MODE_CODE;
        if is_new && !problems.iter().any(has_it) {
            problems.extend(preflight::firmware_keys(Path::new("/"), &job.resolved));
        }
        problems
    });
    match found {
        Ok(problems) if problems.is_empty() => Ok(()),
        Ok(problems) => Err(Stop::new(Reason::NotReady, problems)),
        Err(Failure::Cancelled) => Err(Stop::new(
            Reason::Cancelled,
            vec![Failure::Cancelled.into_diagnostic()],
        )),
        Err(Failure::Problem(problem)) => Err(Stop::not_ready(*problem)),
    }
}

/// Creates the folder for logs, and makes sure nothing else is installing.
fn prepare() -> Result<Lock, Stop> {
    let folder = Path::new(FOLDER);
    let fail = |error: std::io::Error| {
        let message = format!("Couldn't use the folder {FOLDER}: {error}.");
        Stop::not_ready(Diagnostic::general("folder_not_usable", message))
    };
    // The journal and the log are only for administrators.
    fs::create_dir_all(folder)
        .and_then(|()| fs::set_permissions(folder, fs::Permissions::from_mode(0o700)))
        .map_err(fail)?;
    Lock::take(&folder.join("lock")).map_err(|error| match error {
        LockError::Io(error) => fail(error),
        LockError::Held(process) => {
            let message =
                format!("Another tuxsculpt is already running. Its process ID is {process}.");
            let problem = Diagnostic::general("already_running", message)
                .fix("Wait until it finishes, then try again.");
            Stop::new(Reason::Locked, vec![problem])
        }
    })
}

/// Makes the plan of an interrupted install again.
fn interrupted(request: &Request) -> Result<Job, Stop> {
    let unreadable = |error: std::io::Error| {
        let message = format!("Couldn't read what the interrupted install did: {error}.");
        Stop::not_ready(
            Diagnostic::general("invalid_journal", message)
                .fix("Start again, without \"--resume\"."),
        )
    };
    let found = match Journal::read(Path::new(FOLDER)).map_err(unreadable)? {
        Some(journal) => Some(journal),
        None => recover(request)?,
    };
    let Some(journal) = found else {
        let problem = Diagnostic::general(
            "nothing_to_resume",
            "There's no interrupted install to continue.".to_owned(),
        );
        return Err(Stop::not_ready(problem.fix(
            "If this computer restarted since, add the same config with \"-c\". Otherwise, start again without \"--resume\".",
        )));
    };
    if request.config.is_none() && journal.had_hashes {
        return Err(Stop::new(Reason::NeedsConfirmation, vec![needs_config()]));
    }
    let job = journal.plan_again(request.config, Job::new)?;
    if job.plan.plan_id != journal.plan_id {
        return Err(Stop::not_ready(
            Diagnostic::general(
                "plan_changed",
                "The interrupted install had another plan, so it can't be continued.".to_owned(),
            )
            .fix("Use the same config and the same tuxsculpt version, or start again without \"--resume\"."),
        ));
    }
    if job.plan.steps.iter().all(|step| journal.is_done(&step.id)) {
        return Err(Stop::not_ready(Diagnostic::general(
            "nothing_to_resume",
            "The install is already finished.".to_owned(),
        )));
    }
    Ok(Job { journal, ..job })
}

/// Password hashes aren't saved, so the same plan can't be made without the config.
fn needs_config() -> Diagnostic {
    Diagnostic::general(
        "missing_config",
        "The config has password hashes, which tuxsculpt doesn't save.".to_owned(),
    )
    .fix("Add the same config with \"-c\".")
}

/// Makes a plan only to find the new system with. In a dual-boot, that system already uses the space
/// it needs, so the checks for room next to the other system would refuse the disk.
fn job_to_recover(
    config: &Config,
    mut hardware: Option<Hardware>,
    date: Date,
) -> Result<Job, Stop> {
    let mut config = config.clone();
    if let Some(dual_boot) = &mut config.dual_boot {
        dual_boot.linux_size = None;
        // The partitions stay, because their numbers and filesystems still matter.
        let disks = hardware.iter_mut().flat_map(|hardware| &mut hardware.disks);
        for partition in disks.flat_map(|disk| &mut disk.partitions) {
            partition.size_bytes = 0;
        }
    }
    Job::new(&config, hardware, date)
}

/// Reads the journal on the new system's disk, for when this computer restarted.
fn recover(request: &Request) -> Result<Option<Journal>, Stop> {
    let Some(config) = request.config else {
        return Ok(None);
    };
    let hardware = linux::detect().ok();
    if config.disk.as_ref().is_some_and(Disk::edits_partitions) {
        return recover_between_others(request, config, hardware.as_ref());
    }
    let job = job_to_recover(config, hardware, Zoned::now().date())?;
    if job.resolved.is_image() {
        return Ok(None);
    }
    let system = System {
        cancel: Cancel::default(),
    };
    let mut installer = Installer::new(&system, &job.resolved, &job.plan, request.secrets);
    let found = read_installed(&mut installer, &installed_folder());
    if matches!(found, Ok(Some(_))) {
        copy_log(&installed_folder());
    }
    let released = installer.release();
    let journal = found.map_err(|failure| locked(failure, &job.plan, request))?;
    released.map_err(|failure| Stop::not_ready(failure.into_diagnostic()))?;
    Ok(journal)
}

/// Copies the log in `folder` to this computer. It continues in memory, so it needs what was logged
/// before the restart.
fn copy_log(folder: &Path) {
    let copied = files::read_file(&folder.join(log::FILE_NAME))
        .and_then(|text| fs::write(Path::new(FOLDER).join(log::FILE_NAME), text));
    if let Err(error) = copied {
        tracing::warn!(%error, "Couldn't copy the earlier log");
    }
}

/// Reads the journal on a disk where other partitions stayed. The same plan can't be made to find it,
/// because the partitions have changed since.
fn recover_between_others(
    request: &Request,
    config: &Config,
    hardware: Option<&Hardware>,
) -> Result<Option<Journal>, Stop> {
    let system = this_computer();
    let folder = Path::new(rescue::LOOK);
    rescue::interrupted::find(
        &system,
        folder,
        config,
        hardware,
        request.secrets,
        &copy_log,
    )
    .map_err(|failure| {
        let problem = failure.into_diagnostic();
        if problem.code == MISSING_SECRET {
            return Stop::new(Reason::NeedsConfirmation, vec![problem]);
        }
        Stop::not_ready(problem.fix("Check the passphrase, then try again with \"--resume\"."))
    })
}

/// Mounts the new system and reads its journal in `folder`. Returns `None` when the install didn't
/// get that far, and fails when the disk can't be unlocked.
fn read_installed(installer: &mut Installer, folder: &Path) -> Result<Option<Journal>, Failure> {
    if !installer.mount_existing()? {
        return Ok(None);
    }
    let journal = Journal::read(folder).ok().flatten();
    Ok(journal.filter(|journal| installer.has_partitions_of(journal)))
}

/// Explains why the disk of an interrupted install couldn't be unlocked.
fn locked(failure: Failure, plan: &Plan, request: &Request) -> Stop {
    let problem = failure.into_diagnostic();
    if problem.code == MISSING_SECRET {
        let mut secrets = missing(plan, &request.agreed, Some(request.secrets));
        secrets.retain(|problem| problem.code == MISSING_SECRET);
        return Stop::new(Reason::NeedsConfirmation, secrets);
    }
    let message = format!("Couldn't unlock the disk. {}", problem.message);
    Stop::not_ready(
        Diagnostic::general("disk_not_unlocked", message)
            .fix("Check the passphrase, then try again with \"--resume\"."),
    )
}

fn installed_folder() -> PathBuf {
    PathBuf::from(format!("{TARGET}{INSTALLED_FOLDER}"))
}

fn run(job: Job, request: &Request) -> Result<Installed, Stop> {
    let folder = Path::new(FOLDER);
    let log = folder.join(log::FILE_NAME);
    let cancel = Cancel::on_signals().map_err(|error| no_signals(&error))?;
    let system = System {
        cancel: cancel.clone(),
    };
    // Before the old log is replaced, because it's still needed when this install doesn't start.
    check_ready(&system, &job, request.secrets, request.install_tools)?;
    if !request.resume {
        records::remove_old(folder);
    }
    if let Err(error) = log::add_folder(folder) {
        eprintln!(
            "Couldn't create the log {}: {error}. The install continues without it.",
            log.display()
        );
    }
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        plan_id = job.plan.plan_id,
        resume = request.resume,
        "Started"
    );

    let Job {
        plan,
        resolved,
        mut journal,
    } = job;
    let stop = |failure: Failure| {
        let reason = match failure {
            Failure::Cancelled => Reason::Cancelled,
            Failure::Problem(_) => Reason::Failed,
        };
        Stop {
            reason,
            problems: vec![failure.into_diagnostic()],
            log: Some(log.clone()),
        }
    };
    journal
        .add_folder(folder)
        .map_err(|error| stop(journal::not_saved(&error)))?;
    let _awake = session::Awake::start("Installing a system");
    let disk = resolved.config.disk.as_ref();
    let kept = disk.map_or(&[][..], Disk::kept);
    let tracked = Tracked::new_system(&system, journal.files.clone(), kept);
    let session = Session {
        work: Installer::new(&tracked, &resolved, &plan, request.secrets),
        tracked: &tracked,
        journal,
        cancel,
        format: request.format,
        // An image is copied to other computers, so it doesn't get this one's details.
        installed_folder: (!resolved.is_image()).then(installed_folder),
    };
    let mut installer = session.run(&plan).map_err(stop)?;
    let recovery_key = installer.take_recovery_key();
    let git = installer.into_git_setup();
    let image = plan.steps.iter().find_map(|step| match &step.action {
        Action::FinishImage { path, .. } => Some(path.clone()),
        _ => None,
    });
    Ok(Installed {
        plan_id: plan.plan_id,
        image,
        recovery_key,
        git,
        log: log.clone(),
    })
}

/// Returns whether this program may change the computer.
fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        testing::{Recorder, plan_for, resolved},
        *,
    };

    fn request<'a>(secrets: &'a Secrets, agreed: &[&'static str]) -> Request<'a> {
        Request {
            config: None,
            mode: None,
            resume: false,
            plan_id: None,
            agreed: agreed.to_vec(),
            secrets,
            install_tools: false,
            hardware: None,
            format: Format::Text,
        }
    }

    #[test]
    fn apple_silicon_is_left_to_asahi() {
        let changes = json!({ "distro": { "name": "fedora" } });
        let stop = Job::new(
            &testing::config(&changes),
            Some(testing::apple_silicon()),
            testing::TODAY,
        );
        let Err(stop) = stop else {
            panic!("it was planned");
        };
        assert_eq!(
            (stop.reason, stop.problems[0].code),
            (Reason::NotReady, "needs_asahi")
        );
    }

    #[test]
    fn everything_missing_is_listed_at_once() {
        let plan = plan_for(&json!({ "post_install": { "scripts": ["/tmp/x"] } }));
        let secrets = Secrets::default();
        let found = missing(&plan, &[], Some(&secrets));
        let fixes: String = found
            .iter()
            .filter_map(|problem| problem.fix.clone())
            .collect();
        for expected in [
            "--yes",
            "--i-understand-data-risk",
            "--allow-scripts",
            "tuxsculpt_ana",
        ] {
            assert!(fixes.contains(expected), "{expected}: {fixes}");
        }
    }

    const PARTITIONS: &str = r#"{ "partitiontable": { "id": "A", "label": "gpt", "partitions": [{ "node": "/dev/sda1", "uuid": "P1" }, { "node": "/dev/sda2", "uuid": "P2" }, { "node": "/dev/sda3", "uuid": "P3" }] } }"#;

    /// Looks for an interrupted install on an encrypted disk.
    fn read_encrypted(runner: &Recorder, passphrase: bool) -> Result<Option<Journal>, Stop> {
        let changes = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
        let (resolved, plan) = (resolved(&changes), plan_for(&changes));
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("secrets.json");
        let text = if passphrase {
            r#"{ "disk": "x" }"#
        } else {
            "{}"
        };
        fs::write(&file, text).unwrap();
        let secrets = Secrets::load(Some(&file)).unwrap();
        let mut installer = Installer::new(runner, &resolved, &plan, &secrets);
        read_installed(&mut installer, folder.path())
            .map_err(|failure| locked(failure, &plan, &request(&secrets, &[])))
    }

    #[test]
    fn continuing_on_an_encrypted_disk_needs_its_passphrase() {
        let runner = Recorder::default().answer("sfdisk --json", PARTITIONS);
        let stop = read_encrypted(&runner, false).unwrap_err();
        assert_eq!(stop.reason, Reason::NeedsConfirmation);
        let disk = stop
            .problems
            .iter()
            .filter_map(|problem| problem.fix.as_ref());
        assert!(
            disk.clone().any(|fix| fix.contains("tuxsculpt_disk")),
            "{stop:?}"
        );
    }

    #[test]
    fn a_wrong_passphrase_is_not_a_missing_install() {
        let runner = Recorder::default()
            .answer("sfdisk --json", PARTITIONS)
            .fail("cryptsetup open");
        let stop = read_encrypted(&runner, true).unwrap_err();
        assert_eq!(stop.reason, Reason::NotReady);
        assert_eq!(stop.problems[0].code, "disk_not_unlocked");
    }

    #[test]
    fn a_disk_without_an_install_has_nothing_to_continue() {
        for failure in ["sfdisk --json", "isLuks", "mount"] {
            let runner = Recorder::default()
                .answer("sfdisk --json", PARTITIONS)
                .fail(failure);
            assert!(
                matches!(read_encrypted(&runner, true), Ok(None)),
                "{failure}"
            );
        }
    }

    #[test]
    fn a_dual_boot_is_found_again_after_a_restart() {
        // Windows is smaller now, and the new system takes all the space that was free.
        let mut hardware = testing::windows_computer(crate::config::system::Firmware::Uefi);
        let disk = &mut hardware.disks[0];
        disk.partitions[1].size_bytes = 90 << 30;
        let mut root = disk.partitions[1].clone();
        root.path = "/dev/sda3".to_owned();
        root.ids = Vec::new();
        root.size_bytes = 109 << 30;
        root.filesystem = Some("ext4".to_owned());
        disk.partitions.push(root);
        for size in [json!("100G"), json!(null)] {
            let changes = json!({ "dual_boot": { "linux_size": size } });
            let config = testing::dual_boot_config(&changes);
            let job = job_to_recover(&config, Some(hardware.clone()), testing::TODAY);
            assert!(job.is_ok(), "{size}: {:#?}", job.err());
        }
    }

    #[test]
    fn a_copied_file_belongs_to_its_users_group_too() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("a");
        fs::write(&source, "text").unwrap();
        for (owner, wanted) in [
            ("ana", "--owner ana --group ana --mode 0640"),
            // A system account may have no group of the same name.
            ("nobody", "--owner nobody --mode 0640"),
        ] {
            let changes = json!({ "post_install": { "files": [
                { "source": source, "destination": "/etc/a", "owner": owner, "mode": "0640" },
            ] } });
            let (resolved, plan) = (resolved(&changes), plan_for(&changes));
            let (runner, secrets) = (Recorder::default(), Secrets::default());
            let mut installer = Installer::new(&runner, &resolved, &plan, &secrets);
            let step = plan
                .steps
                .iter()
                .find(|step| step.id == "post_install.file./etc/a")
                .unwrap();
            installer.perform(step).unwrap();
            runner.find(wanted);
        }
    }

    #[test]
    fn agreeing_to_everything_leaves_only_the_secret() {
        let plan = plan_for(&json!({}));
        let secrets = Secrets::default();
        let agreed = ["--yes", "--i-understand-data-risk"];
        let found = missing(&plan, &agreed, Some(&secrets));
        let codes: Vec<_> = found.iter().map(|problem| problem.code).collect();
        assert_eq!(codes, ["missing_secret"]);
    }
}
