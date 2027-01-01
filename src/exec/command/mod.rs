//! Runs other programs, and logs each one with its arguments, output and duration.

pub(in crate::exec) mod cancel;
pub(in crate::exec) mod tracked;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fmt,
    fs::File,
    io::{self, Read as _, Seek as _, Write as _},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use serde::{Deserialize, Serialize};

use self::cancel::Cancel;
use super::{Failure, TARGET};
use crate::{config::text::SecretRef, readiness::proxy, record::secret};

const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// How long programs get to stop by themselves. Some ignore the request.
const STOP_TIME: Duration = Duration::from_secs(3);
/// How many bytes to log from each end of a long output.
const LOGGED_END: usize = 8 * 1024;
const MAX_ATTEMPTS: u32 = 5;
const FIRST_DELAY: Duration = Duration::from_secs(2);

/// The files that `tuxsculpt` wrote on a system, by path.
pub(super) type Files = BTreeMap<String, Written>;

/// A file that `tuxsculpt` wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Written {
    /// The IDs of the steps that wrote it.
    pub(super) steps: BTreeSet<String>,
    /// Whether there was no file before.
    pub(super) is_new: bool,
    /// A digest of what was written, to notice when someone edits it.
    pub(super) digest: String,
}

/// A program to run, with its arguments. No shell is involved, so nothing in them is ever run.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Cmd {
    program: String,
    args: Vec<String>,
    /// Written to standard input. May be secret, so it's never logged.
    input: Option<Vec<u8>>,
    /// The file it writes on the system it's for.
    writes: Option<String>,
    can_be_stopped: bool,
}

impl Cmd {
    pub(super) fn new<A: Into<String>>(program: &str, args: impl IntoIterator<Item = A>) -> Self {
        Self {
            program: program.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            input: None,
            writes: None,
            can_be_stopped: true,
        }
    }

    pub(super) fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
    }

    /// Says which file of the system it writes, by its path there.
    pub(super) fn writing(mut self, path: &str) -> Self {
        self.writes = Some(path.to_owned());
        self
    }

    pub(super) fn writes(&self) -> Option<&str> {
        self.writes.as_deref()
    }

    /// Returns the same command for the system that's running, instead of the one at [`TARGET`].
    pub(super) fn on_this_system(&self) -> Self {
        let mut command = self.clone();
        if command.program == "arch-chroot" && command.args.len() > 1 {
            command.program = command.args.remove(1);
            command.args.remove(0);
        }
        for arg in &mut command.args {
            if arg == TARGET {
                "/".clone_into(arg);
            } else if let Some(path) = arg.strip_prefix(TARGET)
                && path.starts_with('/')
            {
                *arg = path.to_owned();
            }
        }
        command
    }

    /// Marks a command that has to finish, because stopping it would leave a disk or a package
    /// half changed.
    pub(super) fn must_finish(mut self) -> Self {
        self.can_be_stopped = false;
        self
    }

    #[cfg(test)]
    pub(super) fn can_be_stopped(&self) -> bool {
        self.can_be_stopped
    }

    /// Returns the program, its arguments and its input.
    #[cfg(test)]
    pub(super) fn parts(&self) -> (&str, Vec<&str>, &[u8]) {
        let args = self.args.iter().map(String::as_str).collect();
        (
            &self.program,
            args,
            self.input.as_deref().unwrap_or_default(),
        )
    }

    #[cfg(test)]
    pub(super) fn has_input(&self, text: &str) -> bool {
        self.input
            .as_deref()
            .is_some_and(|input| String::from_utf8_lossy(input).contains(text))
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.program)?;
        self.args.iter().try_for_each(|arg| {
            if arg.is_empty() || arg.contains(char::is_whitespace) {
                write!(formatter, " {arg:?}")
            } else {
                write!(formatter, " {arg}")
            }
        })
    }
}

impl fmt::Debug for Cmd {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "`{self}`")
    }
}

/// Something that runs commands: this computer, or a fake one in tests.
pub(super) trait Runner {
    /// Runs a command and returns its standard output.
    fn run(&self, command: &Cmd) -> Result<String, Failure>;

    /// Waits before another attempt.
    fn wait(&self, delay: Duration) -> Result<(), Failure>;

    /// Returns the files of the system that the commands wrote, if they were tracked.
    fn files(&self) -> Files;

    /// Returns whether a file is from the system before this one, and has to stay as it is.
    fn is_kept(&self, _path: &str) -> bool {
        false
    }
}

/// Runs a command that uses the network, again when it fails. Waits longer after each attempt, for
/// a slightly random time, so that many computers don't retry together.
pub(super) fn run_with_retries(runner: &dyn Runner, command: &Cmd) -> Result<String, Failure> {
    let mut delay = FIRST_DELAY;
    for attempt in 1..MAX_ATTEMPTS {
        match runner.run(command) {
            Err(Failure::Problem(problem)) => {
                tracing::warn!(attempt, reason = problem.message, "Trying again");
                runner.wait(delay.mul_f64(0.5 + fastrand::f64()))?;
                delay *= 2;
            }
            result => return result,
        }
    }
    runner.run(command)
}

/// Runs commands on this computer.
pub(super) struct System {
    pub(super) cancel: Cancel,
}

impl Runner for System {
    fn run(&self, command: &Cmd) -> Result<String, Failure> {
        let start = Instant::now();
        let result = self.execute(command);
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finished = match result {
            Ok(finished) => finished,
            Err(error) => {
                tracing::error!(%command, %error, "Couldn't run a command");
                return Err(Failure::problem(
                    "command_failed",
                    format!("Couldn't run {}: {error}.", command.program),
                ));
            }
        };
        tracing::info!(
            %command,
            status = %finished.status,
            duration_ms,
            stdout = shorten(&finished.stdout),
            stderr = shorten(&finished.stderr),
            "Ran a command"
        );
        if finished.was_stopped {
            return Err(Failure::Cancelled);
        }
        if finished.status.success() {
            return Ok(finished.stdout);
        }
        let reason = reason(&finished.stderr, &finished.stdout)
            .map_or_else(|| finished.status.to_string(), secret::hide);
        Err(Failure::problem(
            "command_failed",
            format!("{} failed: {reason}", command.program),
        ))
    }

    fn wait(&self, delay: Duration) -> Result<(), Failure> {
        let end = Instant::now() + delay;
        while Instant::now() < end {
            self.cancel.check()?;
            thread::sleep(POLL_INTERVAL);
        }
        Ok(())
    }

    fn files(&self) -> Files {
        Files::new()
    }
}

/// Returns the line that says why a program failed.
fn reason<'o>(errors: &'o str, output: &'o str) -> Option<&'o str> {
    // Most programs explain the failure last, but not all of them use standard error.
    let lines = errors.lines().chain(output.lines()).map(str::trim);
    let last = lines.rev().find(|line| !line.is_empty())?;
    if let Some(failed) = portage_failure(output) {
        return Some(failed);
    }
    let mut errors = errors.lines().rev().map(str::trim);
    let above = errors.find(|line| last == PACMAN_SUMMARY && line.starts_with("error: "));
    Some(above.unwrap_or(last))
}

/// Returns the line of Portage that names the package it couldn't install. What it prints last is
/// about something else, such as news.
fn portage_failure(output: &str) -> Option<&str> {
    let mut lines = output
        .lines()
        .map(|line| line.trim_start_matches([' ', '*']));
    lines.find(|line| {
        line.starts_with("ERROR: ") && line.contains("::") && line.contains(" failed (")
    })
}

/// What `pacman` always prints last when it fails. The reason is above it.
const PACMAN_SUMMARY: &str = "Errors occurred, no packages were upgraded.";

struct Finished {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    was_stopped: bool,
}

impl System {
    fn execute(&self, command: &Cmd) -> io::Result<Finished> {
        // Files, because a program that keeps running in the background would hold a pipe open.
        let (stdout, stderr) = (tempfile::tempfile()?, tempfile::tempfile()?);
        let mut child = prepare(command, env::vars_os().map(|(name, _)| name))
            .stdin(if command.input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .spawn()?;
        if let (Some(mut pipe), Some(input)) = (child.stdin.take(), command.input.clone()) {
            // In a thread, because a program that doesn't read its input would block this one. It
            // may also stop early, and then its status says why.
            thread::spawn(move || {
                let _ = pipe.write_all(&input);
            });
        }
        let (status, was_stopped) = self.finish(&mut child, command.can_be_stopped)?;
        let stderr = contents(stderr)?;
        // `setsid` started, but the program itself didn't.
        let not_started = format!("setsid: failed to execute {}: ", command.program);
        if let Some(reason) = stderr.strip_prefix(&not_started) {
            return Err(io::Error::other(reason.trim_end().to_owned()));
        }
        Ok(Finished {
            status,
            stdout: contents(stdout)?,
            stderr,
            was_stopped,
        })
    }

    /// Waits for a program, and stops it when the user insists. Then it also waits for everything
    /// the program started, which could otherwise keep writing to the disk.
    fn finish(&self, child: &mut Child, can_be_stopped: bool) -> io::Result<(ExitStatus, bool)> {
        let group = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
        // These fail when nothing is left to stop.
        let signal = |signal| group.map(|group| kill_process_group(group, signal));
        let is_running = || group.is_some_and(|group| test_kill_process_group(group).is_ok());
        let mut stopped: Option<Instant> = None;
        let mut status = None;
        loop {
            if status.is_none() {
                status = child.try_wait()?;
            }
            if let Some(status) = status {
                let has_waited_enough = stopped.is_none_or(|at| at.elapsed() > 2 * STOP_TIME);
                if has_waited_enough || !is_running() {
                    return Ok((status, stopped.is_some()));
                }
            }
            match stopped {
                Some(at) if at.elapsed() > STOP_TIME => {
                    signal(Signal::KILL);
                }
                None if self.cancel.is_urgent() && can_be_stopped => {
                    signal(Signal::TERM);
                    stopped = Some(Instant::now());
                }
                None if self.cancel.is_urgent() => self.cancel.explain_wait(),
                _ => {}
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

/// Folders with programs that `PATH` may not have. Some distros leave the ones for administrators
/// out of a normal user's. Alpine's `/bin` isn't a link to `/usr/bin`, as on this computer.
const MORE_FOLDERS: [&str; 4] = ["/usr/local/sbin", "/usr/sbin", "/sbin", "/bin"];

/// Returns where to look for programs: the folders in `PATH`, and those it may not have.
pub(super) fn search_path() -> OsString {
    with_more_folders(&env::var_os("PATH").unwrap_or_default())
}

fn with_more_folders(path: &OsStr) -> OsString {
    let mut folders: Vec<_> = env::split_paths(path)
        .filter(|folder| !folder.as_os_str().is_empty())
        .collect();
    for folder in MORE_FOLDERS.map(PathBuf::from) {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    // These folders came from a list like this one, so none contains the separator.
    env::join_paths(folders).unwrap_or_else(|_| path.to_owned())
}

/// Returns the command to start. It doesn't get the secrets among `variables`, because scripts and
/// packages of the new system would see them too.
///
/// It starts in a session of its own, without a terminal. Nobody is there to answer, so a program
/// that asks, such as `sudo` or `ssh`, has to fail instead of waiting forever. It also means that
/// Ctrl+C only reaches `tuxsculpt`, which decides when to stop. `setsid` keeps the process ID, so
/// the program leads a group with that ID.
fn prepare(command: &Cmd, variables: impl Iterator<Item = OsString>) -> Command {
    let mut prepared = Command::new("setsid");
    prepared
        .args(["--", &command.program])
        .args(&command.args)
        .env("LC_ALL", "C")
        .env("PATH", search_path())
        .envs(proxy::variables());
    hide_secrets(&mut prepared, variables);
    prepared
}

/// Keeps the secrets among `variables` from a program.
pub(super) fn hide_secrets(command: &mut Command, variables: impl Iterator<Item = OsString>) {
    for name in variables {
        if name
            .as_encoded_bytes()
            .starts_with(SecretRef::VARIABLE_PREFIX.as_bytes())
        {
            command.env_remove(name);
        }
    }
}

fn contents(mut file: File) -> io::Result<String> {
    let mut bytes = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Keeps the start and the end of a long output.
fn shorten(output: &str) -> String {
    let output = output.trim_end();
    if output.len() <= 2 * LOGGED_END {
        return output.to_owned();
    }
    let start = output.floor_char_boundary(LOGGED_END);
    let end = output.ceil_char_boundary(output.len() - LOGGED_END);
    format!(
        "{}\n[{} bytes left out]\n{}",
        &output[..start],
        end - start,
        &output[end..]
    )
}

/// Returns gpg with `args`, using only the keys in `home`.
pub(super) fn gpg(home: &str, args: &[&str]) -> Cmd {
    let options = ["--homedir", home, "--batch", "--quiet"];
    Cmd::new("gpg", options.into_iter().chain(args.iter().copied()))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn system() -> System {
        System {
            cancel: Cancel::default(),
        }
    }

    fn message(result: Result<String, Failure>) -> String {
        match result {
            Err(Failure::Problem(problem)) => problem.message,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn returns_the_output() {
        let command = Cmd::new("cat", ["-"]).input("hello\n");
        assert_eq!(system().run(&command).unwrap(), "hello\n");
    }

    #[test]
    fn programs_do_not_get_secrets() {
        let variables = ["tuxsculpt_disk", "HOME"].map(OsString::from);
        let prepared = prepare(&Cmd::new("env", [""; 0]), variables.into_iter());
        let removed: Vec<_> = prepared
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name)
            .collect();
        assert_eq!(removed, ["tuxsculpt_disk"]);
    }

    #[test]
    fn arguments_are_never_run() {
        let command = Cmd::new("echo", ["$(id); `id`"]);
        assert_eq!(system().run(&command).unwrap(), "$(id); `id`\n");
    }

    #[test]
    fn a_failure_has_the_reason() {
        let command = Cmd::new("ls", ["/does/not/exist"]);
        let message = message(system().run(&command));
        assert!(message.starts_with("ls failed: "), "{message}");
        assert!(message.contains("No such file"), "{message}");
    }

    #[test]
    fn a_failure_of_pacman_has_more_than_its_summary() {
        let errors = "error: Partition / too full\nerror: failed to commit transaction (not enough free disk space)\n";
        let output = ":: Retrieving packages...\nErrors occurred, no packages were upgraded.\n";
        assert_eq!(
            reason(errors, output),
            Some("error: failed to commit transaction (not enough free disk space)")
        );
        assert_eq!(reason("", output), Some(PACMAN_SUMMARY));
        assert_eq!(reason("one\ntwo\n\n", ""), Some("two"));
    }

    #[test]
    fn a_failure_of_portage_names_the_package() {
        // It ends with news, whatever went wrong.
        let news = "\n * IMPORTANT: 22 news items need reading for repository 'gentoo'.\n * Use eselect news read to view new items.\n";
        let failed = " * ERROR: sys-kernel/gentoo-kernel-bin-6.18.71_p1::gentoo failed (postinst phase):\n *   Kernel install failed, please fix the problems and run emerge --config\n * Call stack:\n";
        assert_eq!(
            reason(
                "[gentoo] Local copy of remote index is within TTL.\n",
                &format!("{failed}{news}")
            ),
            Some("ERROR: sys-kernel/gentoo-kernel-bin-6.18.71_p1::gentoo failed (postinst phase):")
        );
        let blocked = "!!! The following binary packages have been ignored due to non matching USE:\n * Error: The above package list contains packages which cannot be\n";
        assert_eq!(
            reason(
                blocked,
                "[blocks B      ] gui-apps/qt6ct (\"gui-apps/qt6ct\" is soft blocking kde-plasma/plasma-meta-6.7.6)"
            ),
            Some(
                "[blocks B      ] gui-apps/qt6ct (\"gui-apps/qt6ct\" is soft blocking kde-plasma/plasma-meta-6.7.6)"
            )
        );
    }

    #[test]
    fn a_failure_without_text_has_no_reason() {
        assert_eq!(reason("", ""), None);
    }

    #[test]
    fn a_missing_program_is_a_failure() {
        let message = message(system().run(&Cmd::new("tuxsculpt-no-such-tool", [""; 0])));
        assert!(
            message.contains("Couldn't run tuxsculpt-no-such-tool"),
            "{message}"
        );
    }

    #[test]
    fn a_program_left_in_the_background_does_not_block() {
        let start = Instant::now();
        system()
            .run(&Cmd::new("sh", ["-c", "sleep 20 & echo"]))
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn input_is_never_shown() {
        let command = Cmd::new("cryptsetup", ["open"]).input("hunter2");
        assert!(!format!("{command:?} {command}").contains("hunter2"));
    }

    #[test]
    fn the_second_request_stops_a_command() {
        let system = system();
        system.cancel.request();
        system.cancel.request();
        let start = Instant::now();
        let result = system.run(&Cmd::new("sleep", ["20"]));
        assert!(matches!(result, Err(Failure::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn programs_have_no_terminal_to_ask_on() {
        // In a session of its own, which starts without a terminal.
        let script = "read -r pid _ _ _ group session _ < /proc/$$/stat; echo $pid $group $session";
        let output = system().run(&Cmd::new("bash", ["-c", script])).unwrap();
        let ids: Vec<_> = output.split_whitespace().collect();
        assert_eq!(ids, [ids[0]; 3]);
    }

    #[test]
    fn stopping_waits_for_everything_the_command_started() {
        let system = system();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("pid");
        // Like pacstrap, which stops at once, while the pacman it started ignores the signal.
        let script = "(trap '' TERM; echo $BASHPID > \"$1\"; exec sleep 60) & wait";
        let args = ["-c", script, "bash", file.to_str().unwrap()];
        let (cancel, ready) = (system.cancel.clone(), file.clone());
        thread::spawn(move || {
            while !std::fs::read_to_string(&ready).is_ok_and(|id| id.ends_with('\n')) {
                thread::sleep(POLL_INTERVAL);
            }
            cancel.request();
            cancel.request();
        });
        let result = system.run(&Cmd::new("bash", args));
        assert!(matches!(result, Err(Failure::Cancelled)));
        let id = std::fs::read_to_string(&file).unwrap();
        assert!(!std::path::Path::new("/proc").join(id.trim()).exists());
    }

    #[test]
    fn a_command_that_must_finish_is_not_stopped() {
        let system = system();
        system.cancel.request();
        system.cancel.request();
        let command = Cmd::new("sh", ["-c", "sleep 0.3; echo done"]).must_finish();
        assert_eq!(system.run(&command).unwrap(), "done\n");
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let text = format!("start{}end", "é".repeat(40_000));
        let short = shorten(&text);
        assert!(short.starts_with("start") && short.ends_with("end"));
        assert!(short.len() < 20_000);
    }

    struct Flaky {
        failures: RefCell<u32>,
        delays: RefCell<Vec<Duration>>,
    }

    impl Runner for Flaky {
        fn run(&self, _command: &Cmd) -> Result<String, Failure> {
            let mut failures = self.failures.borrow_mut();
            if *failures == 0 {
                return Ok("done".to_owned());
            }
            *failures -= 1;
            Err(Failure::problem("command_failed", "No network.".to_owned()))
        }

        fn wait(&self, delay: Duration) -> Result<(), Failure> {
            self.delays.borrow_mut().push(delay);
            Ok(())
        }

        fn files(&self) -> Files {
            Files::new()
        }
    }

    fn flaky(failures: u32) -> Flaky {
        Flaky {
            failures: RefCell::new(failures),
            delays: RefCell::default(),
        }
    }

    #[test]
    fn network_failures_are_retried_with_longer_waits() {
        let runner = flaky(4);
        let command = Cmd::new("pacman", [""; 0]);
        assert_eq!(run_with_retries(&runner, &command).unwrap(), "done");
        let delays = runner.delays.into_inner();
        assert_eq!(delays.len(), 4);
        for (delay, base) in delays.iter().zip([2, 4, 8, 16]) {
            let base = Duration::from_secs(base);
            assert!(*delay >= base / 2 && *delay <= base * 3 / 2, "{delays:?}");
        }
    }

    #[test]
    fn retries_end() {
        let runner = flaky(99);
        assert!(run_with_retries(&runner, &Cmd::new("pacman", [""; 0])).is_err());
        assert_eq!(runner.delays.into_inner().len(), 4);
    }

    #[test]
    fn programs_are_found_in_folders_that_path_lacks() {
        assert_eq!(
            with_more_folders(OsStr::new("/usr/bin:/usr/sbin")),
            "/usr/bin:/usr/sbin:/usr/local/sbin:/sbin:/bin"
        );
        assert_eq!(
            with_more_folders(OsStr::new("")),
            "/usr/local/sbin:/usr/sbin:/sbin:/bin"
        );
    }
}
