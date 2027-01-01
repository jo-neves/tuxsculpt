//! Runs the programs that come with Windows and macOS.

pub(crate) mod powershell;

use std::{
    ffi::OsStr,
    io::Write as _,
    process::{Command, Stdio},
};

/// Runs a program and returns what it prints, or why it failed.
pub(crate) fn output(program: &str, args: &[impl AsRef<OsStr>]) -> Result<String, String> {
    run(Command::new(program).args(args), program, None)
}

/// Does the same, with `input` as its standard input.
pub(crate) fn output_with_input(
    program: &str,
    args: &[impl AsRef<OsStr>],
    input: &[u8],
) -> Result<String, String> {
    run(Command::new(program).args(args), program, Some(input))
}

/// Runs a prepared command. `name` is what to call it when it fails.
pub(crate) fn run(
    command: &mut Command,
    name: &str,
    input: Option<&[u8]>,
) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("Couldn't run {name}: {error}.");
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut pipe = child.stdin.take();
    let output = std::thread::scope(|scope| {
        if let (Some(input), Some(mut pipe)) = (input, pipe.take()) {
            // In its own thread, because a program can print a lot before it has read everything. One
            // that stops early says why itself.
            scope.spawn(move || pipe.write_all(input));
        }
        child.wait_with_output()
    })
    .map_err(failed)?;
    tracing::debug!(name, status = %output.status, "Ran a program");
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!("{name} said: {}", said.trim()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn input_reaches_the_program_and_failures_say_why() {
        // More than a pipe holds.
        let input = vec![b'a'; 1 << 20];
        let printed = output_with_input("cat", &["-"], &input).unwrap();
        assert_eq!(printed.len(), input.len());
        let error = output("sh", &["-c", "echo no >&2; exit 3"]).unwrap_err();
        assert_eq!(error, "sh said: no");
        let error = output("tuxsculpt-has-no-such-program", &[""]).unwrap_err();
        assert!(error.starts_with("Couldn't run"), "{error}");
    }
}
