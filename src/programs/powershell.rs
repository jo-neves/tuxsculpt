//! Runs PowerShell scripts, which can ask Windows for what its other programs only print translated.

use std::process::Command;

use serde::de::DeserializeOwned;

use crate::programs;

/// What every script starts with. The first error stops it, and the output is UTF-8 in any language.
const START: &str = "$ErrorActionPreference = 'Stop'\n\
     $ProgressPreference = 'SilentlyContinue'\n\
     [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n\
     trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }\n";

/// Runs `script` and returns what it prints. It gets `inputs` as environment variables, so a value
/// can never become a part of the script.
pub(crate) fn run(script: &str, inputs: &[(&str, &str)]) -> Result<String, String> {
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        // As a file, "-" would run it line by line, and a long script doesn't fit in the arguments.
        .args(["-Command", "Invoke-Expression ([Console]::In.ReadToEnd())"])
        .envs(inputs.iter().copied());
    let script = format!("{START}{script}");
    programs::run(&mut command, "Windows", Some(script.as_bytes()))
}

/// Does the same with a script that prints JSON.
pub(crate) fn ask<T: DeserializeOwned>(script: &str, inputs: &[(&str, &str)]) -> Result<T, String> {
    let printed = run(script, inputs)?;
    serde_json::from_str(printed.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("Couldn't read what Windows answered: {error}."))
}
