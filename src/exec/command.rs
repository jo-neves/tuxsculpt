//! Runs other programs, and logs each one with its arguments, output and duration.

use std::{
    env,
    ffi::OsString,
    fmt,
    fs::File,
    io::{self, Read as _, Seek as _, Write as _},
    os::unix::process::CommandExt as _,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process_group};

use super::{Failure, cancel::Cancel, tools};
use crate::{config::text::SecretRef, record::secret};

const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// How many bytes to log from each end of a long output.
const LOGGED_END: usize = 8 * 1024;
const MAX_ATTEMPTS: u32 = 5;
const FIRST_DELAY: Duration = Duration::from_secs(2);

/// A program to run, with its arguments. No shell is involved, so nothing in them is ever run.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Cmd {
    program: String,
    args: Vec<String>,
    /// Written to standard input. May be secret, so it's never logged.
    input: Option<Vec<u8>>,
    can_be_stopped: bool,
}

impl Cmd {
    pub(super) fn new<A: Into<String>>(program: &str, args: impl IntoIterator<Item = A>) -> Self {
        Self {
            program: program.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            input: None,
            can_be_stopped: true,
        }
    }

    pub(super) fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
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
        // Most programs explain the failure last, but not all of them use standard error.
        let output = [finished.stderr, finished.stdout].join("\n");
        let reason = output
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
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
}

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
            // Ctrl+C in the terminal goes to tuxsculpt only, which decides when to stop.
            .process_group(0)
            .spawn()?;
        if let (Some(mut pipe), Some(input)) = (child.stdin.take(), command.input.clone()) {
            // In a thread, because a program that doesn't read its input would block this one. It
            // may also stop early, and then its status says why.
            thread::spawn(move || {
                let _ = pipe.write_all(&input);
            });
        }
        let (status, was_stopped) = self.finish(&mut child, command.can_be_stopped)?;
        Ok(Finished {
            status,
            stdout: contents(stdout)?,
            stderr: contents(stderr)?,
            was_stopped,
        })
    }

    /// Waits for a program, and stops it when the user insists.
    fn finish(&self, child: &mut Child, can_be_stopped: bool) -> io::Result<(ExitStatus, bool)> {
        let mut was_stopped = false;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok((status, was_stopped));
            }
            if self.cancel.is_urgent() && !was_stopped {
                if can_be_stopped {
                    let group = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
                    // It may have just finished by itself.
                    let _ = group.map(|group| kill_process_group(group, Signal::TERM));
                    was_stopped = true;
                } else {
                    self.cancel.explain_wait();
                }
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

/// Returns the command to start. It doesn't get the secrets among `variables`, because scripts and
/// packages of the new system would see them too.
fn prepare(command: &Cmd, variables: impl Iterator<Item = OsString>) -> Command {
    let mut prepared = Command::new(&command.program);
    prepared
        .args(&command.args)
        .env("LC_ALL", "C")
        .env("PATH", tools::search_path());
    for name in variables {
        if name
            .as_encoded_bytes()
            .starts_with(SecretRef::VARIABLE_PREFIX.as_bytes())
        {
            prepared.env_remove(name);
        }
    }
    prepared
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
}
