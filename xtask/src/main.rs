//! Development tasks. Run them with `cargo xtask <task>`.

mod drift;
#[cfg(unix)]
mod e2e;
mod release;
#[cfg(unix)]
mod toolbox;
#[cfg(unix)]
mod windows_host;

use std::{path::Path, process::ExitCode};

#[cfg(unix)]
use self::e2e::{
    desktops, distros, dual_boot, kernels, manage, options, privacy, storage, upgrades,
};

const SCHEMA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../schema/tuxsculpt.schema.json"
);
const USAGE: &str = "Usage:
  cargo xtask schema          Write schema/tuxsculpt.schema.json
  cargo xtask schema --check  Check that the file is up to date
  cargo xtask e2e <iso>       Install in virtual machines, using the Arch ISO at <iso>
  cargo xtask e2e --check     Only start the systems that the last run installed
  cargo xtask desktops <iso> [name...]  The same for desktops and graphics drivers
  cargo xtask distros <iso> [name...]   The same for Debian, Ubuntu, Fedora, Alpine and Gentoo
  cargo xtask kernels <iso> [name...]   Install with a kernel compiled from source, which takes long
  cargo xtask kernels --check [name...] Only check what the last run installed
  cargo xtask dual-boot <iso> <windows-iso> [name...]  The same next to Windows
  cargo xtask windows <windows-iso> <tuxsculpt.exe> [name...]  Run tuxsculpt in Windows: reboot, usb
  cargo xtask manage <iso> [name...]    Install, change the desktop and apps, and undo it
  cargo xtask manage --check [name...]  Only change and undo what the last run installed
  cargo xtask upgrades <iso> [name...]  Install older releases, migrate them, and upgrade them
  cargo xtask upgrades --previous <tuxsculpt> <iso> [name...]  Install them with an earlier tuxsculpt
  cargo xtask upgrades --check [name...]  Only migrate and upgrade what the last run installed
  cargo xtask privacy <iso> [name...]   Install with Tor and the other privacy options, and look for leaks
  cargo xtask privacy --check [name...] Only check what the last run installed
  cargo xtask options <iso> [name...]   Try the ways to start, unlock and hibernate. TPM2 needs swtpm
  cargo xtask storage <iso> [name...]   Reinstall without losing /home, and start a mirror with 1 disk
  cargo xtask toolbox [--release] [--t2]  Build the toolbox and the live ISO, with Podman. --t2 is for Macs with a T2 chip
  cargo xtask toolbox sources [--t2]    Download the source code of everything in the last build
  cargo xtask toolbox sources --check [--t2]  Only check that it can still be downloaded
  cargo xtask toolbox test [name...]    Try the last build without --release: install, start, rescue, direct, network, t2
  cargo xtask release key <file>        Make the key that signs releases, once. Its secret half goes to <file>
  cargo xtask release check <tag>       Check that a version is ready to release
  cargo xtask release npm <archives> <folder>    Write the npm packages, from what dist built
  cargo xtask release sign [--throwaway] <folder>  Sign a list of the files' hashes
  cargo xtask drift [name...] Check that what the catalog installs still exists, with Docker or Podman
  cargo xtask drift --list    List the names, as JSON";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["schema"] => write_schema(Path::new(SCHEMA_PATH)),
        ["schema", "--check"] => check_schema(Path::new(SCHEMA_PATH)),
        ["release", "key", secret] => release::key(Path::new(secret)),
        ["release", "check", tag] => release::check(tag),
        ["release", "npm", archives, to] => release::npm(Path::new(archives), Path::new(to)),
        ["release", "sign", "--throwaway", folder] => release::sign(Path::new(folder), true),
        ["release", "sign", folder] => release::sign(Path::new(folder), false),
        ["drift", "--list"] => Ok(drift::list()),
        ["drift", names @ ..] => drift::run(names),
        args => machine_task(args),
    };
    match result {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// Runs a task that uses virtual machines or builds the toolbox.
#[cfg(unix)]
fn machine_task(args: &[&str]) -> Result<String, String> {
    match args {
        ["e2e", "--check"] => e2e::check(),
        ["e2e", iso] => e2e::run(Path::new(iso)),
        ["desktops", "--check", names @ ..] => desktops::check(names),
        ["desktops", iso, names @ ..] => desktops::run(Path::new(iso), names),
        ["distros", "--check", names @ ..] => distros::check(names),
        ["distros", iso, names @ ..] => distros::run(Path::new(iso), names),
        ["kernels", "--check", names @ ..] => kernels::check(names),
        ["kernels", iso, names @ ..] => kernels::run(Path::new(iso), names),
        ["dual-boot", iso, windows, names @ ..] => {
            dual_boot::run(Path::new(iso), Path::new(windows), names)
        }
        ["windows", windows, program, names @ ..] => {
            windows_host::run(Path::new(windows), Path::new(program), names)
        }
        ["manage", "--check", names @ ..] => manage::check(names),
        ["manage", iso, names @ ..] => manage::run(Path::new(iso), names),
        ["upgrades", "--check", names @ ..] => upgrades::check(names),
        ["upgrades", "--previous", previous, iso, names @ ..] => {
            upgrades::run(Path::new(iso), Some(Path::new(previous)), names)
        }
        ["upgrades", iso, names @ ..] => upgrades::run(Path::new(iso), None, names),
        ["privacy", "--check", names @ ..] => privacy::check(names),
        ["privacy", iso, names @ ..] => privacy::run(Path::new(iso), names),
        ["options", iso, names @ ..] => options::run(Path::new(iso), names),
        ["storage", iso, names @ ..] => storage::run(Path::new(iso), names),
        ["toolbox", "test", names @ ..] => toolbox::test(names),
        ["toolbox", "sources", "--check", options @ ..] => toolbox::sources(options, true),
        ["toolbox", "sources", options @ ..] => toolbox::sources(options, false),
        ["toolbox", options @ ..] => toolbox::build(options),
        _ => Err(USAGE.to_owned()),
    }
}

/// These tasks talk to QEMU over Unix sockets, which Rust doesn't have on Windows.
#[cfg(not(unix))]
fn machine_task(_args: &[&str]) -> Result<String, String> {
    Err(format!(
        "{USAGE}\n\nThe tasks for virtual machines and the toolbox only work on Linux."
    ))
}

/// Writes the generated schema to `path`.
fn write_schema(path: &Path) -> Result<String, String> {
    std::fs::write(path, schema_text())
        .map_err(|error| format!("Couldn't write {}: {error}.", path.display()))?;
    Ok("Schema written.".to_owned())
}

/// Fails when the file at `path` differs from the generated schema.
fn check_schema(path: &Path) -> Result<String, String> {
    let current = std::fs::read_to_string(path)
        .map_err(|error| format!("Couldn't read {}: {error}.", path.display()))?;
    if current != schema_text() {
        return Err(
            "The schema is out of date. Run \"cargo xtask schema\" and commit the result."
                .to_owned(),
        );
    }
    Ok("The schema is up to date.".to_owned())
}

/// Returns the generated schema as formatted JSON.
fn schema_text() -> String {
    format!("{:#}\n", tuxsculpt::config::schema())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_schema_passes_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schema.json");
        write_schema(&path).unwrap();
        assert_eq!(check_schema(&path).unwrap(), "The schema is up to date.");
    }

    #[test]
    fn outdated_schema_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schema.json");
        std::fs::write(&path, "{}\n").unwrap();
        let error = check_schema(&path).unwrap_err();
        assert!(error.contains("Run \"cargo xtask schema\""), "{error}");
    }

    #[test]
    fn missing_schema_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let error = check_schema(&dir.path().join("schema.json")).unwrap_err();
        assert!(error.contains("Couldn't read"), "{error}");
    }
}
