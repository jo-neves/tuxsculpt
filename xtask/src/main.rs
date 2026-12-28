//! Development tasks. Run them with `cargo xtask <task>`.

mod desktops;
mod distros;
mod drift;
mod dual_boot;
mod e2e;
mod manage;
mod privacy;
mod toolbox;
mod vm;

use std::{path::Path, process::ExitCode};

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
  cargo xtask distros <iso> [name...]   The same for Debian, Ubuntu, Fedora and Alpine
  cargo xtask dual-boot <iso> <windows-iso> [name...]  The same next to Windows
  cargo xtask manage <iso> [name...]    Install, change the desktop and apps, and undo it
  cargo xtask manage --check [name...]  Only change and undo what the last run installed
  cargo xtask privacy <iso> [name...]   Install with Tor and the other privacy options, and look for leaks
  cargo xtask privacy --check [name...] Only check what the last run installed
  cargo xtask toolbox [--release]       Build the toolbox and the live ISO, with Podman
  cargo xtask toolbox test [name...]    Try the last build without --release: install, start, rescue, direct, network
  cargo xtask drift [name...] Check that what the catalog installs still exists, with Docker or Podman
  cargo xtask drift --list    List the names, as JSON";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["schema"] => write_schema(Path::new(SCHEMA_PATH)),
        ["schema", "--check"] => check_schema(Path::new(SCHEMA_PATH)),
        ["e2e", "--check"] => e2e::check(),
        ["e2e", iso] => e2e::run(Path::new(iso)),
        ["desktops", "--check", names @ ..] => desktops::check(names),
        ["desktops", iso, names @ ..] => desktops::run(Path::new(iso), names),
        ["distros", "--check", names @ ..] => distros::check(names),
        ["distros", iso, names @ ..] => distros::run(Path::new(iso), names),
        ["dual-boot", iso, windows, names @ ..] => {
            dual_boot::run(Path::new(iso), Path::new(windows), names)
        }
        ["manage", "--check", names @ ..] => manage::check(names),
        ["manage", iso, names @ ..] => manage::run(Path::new(iso), names),
        ["privacy", "--check", names @ ..] => privacy::check(names),
        ["privacy", iso, names @ ..] => privacy::run(Path::new(iso), names),
        ["toolbox"] => toolbox::build(false),
        ["toolbox", "--release"] => toolbox::build(true),
        ["toolbox", "test", names @ ..] => toolbox::test(names),
        ["drift", "--list"] => Ok(drift::list()),
        ["drift", names @ ..] => drift::run(names),
        _ => Err(USAGE.to_owned()),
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
