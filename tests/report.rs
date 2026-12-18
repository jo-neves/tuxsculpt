//! What happens when something goes wrong: crash files, logs and problem reports.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    process::Command,
};

use common::{DISK, computer, windows_computer};
use serde_json::{Value, json};
use tempfile::TempDir;

const SECRET: &str = "correct-horse-battery";

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Output {
    #[track_caller]
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("{error}: {:?} {:?}", self.stdout, self.stderr))
    }
}

/// Runs `tuxsculpt` in `folder`, where it also puts its temporary files.
fn run(folder: &Path, args: &[&str], variables: &[(&str, &str)]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"))
        .current_dir(folder)
        .args(args)
        .env("TMPDIR", folder)
        .env("TEMP", folder)
        .env("TMP", folder)
        .env("tuxsculpt_me", SECRET)
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    Output {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Returns the files in an archive, by name.
fn unpack(archive: &Path) -> BTreeMap<String, String> {
    let file = fs::File::open(archive).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            (name, text)
        })
        .collect()
}

/// Returns the file in a report whose name ends with `name`.
#[track_caller]
fn file<'a>(files: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    let found = files.iter().find(|(path, _)| path.ends_with(name));
    found
        .unwrap_or_else(|| panic!("no {name} in {:?}", files.keys()))
        .1
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A config with a recognizable value in every personal field.
fn personal_config() -> Value {
    json!({
        "distro": { "name": "arch" },
        "disk": { "target": DISK },
        "network": {
            "hostname": "planted-host",
            "manager": "networkmanager",
            "dns": ["203.0.113.53"],
            "wifi": [{ "ssid": "Planted Wifi", "passphrase": { "secret": "wifi" } }],
        },
        "users": { "accounts": [{
            "name": "plantedlogin",
            "full_name": "Planted Person",
            "admin": true,
            "password": { "secret": "me" },
            "ssh_keys": ["ssh-ed25519 AAAAPlantedKey planted@laptop"],
        }] },
        "dotfiles": { "repo": "https://github.com/plantedhub/dots", "user": "plantedlogin", "method": "stow" },
        "apps": { "git": {
            "user": "plantedlogin", "name": "Planted Author", "email": "planted@example.org",
        } },
    })
}

const PLANTED: [&str; 14] = [
    SECRET,
    "wifi-secret-value",
    "planted-host",
    "203.0.113.53",
    "Planted Wifi",
    "plantedlogin",
    "Planted Person",
    "AAAAPlantedKey",
    "planted@laptop",
    "plantedhub",
    "Planted Author",
    "planted@example.org",
    "S0000000",
    "nvme-Example",
];

struct Folder(TempDir);

impl Folder {
    fn new() -> Self {
        let folder = Self(TempDir::new().unwrap());
        fs::write(folder.path("config.json"), personal_config().to_string()).unwrap();
        let hardware = serde_json::to_string(&windows_computer("ntfs")).unwrap();
        fs::write(folder.path("pc.json"), hardware).unwrap();
        folder
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        run(
            self.0.path(),
            args,
            &[("tuxsculpt_wifi", "wifi-secret-value")],
        )
    }

    /// Creates a report with the config and the hardware, and returns its files.
    fn report(&self, more: &[&str]) -> BTreeMap<String, String> {
        let archive = self.path("report.tar.gz");
        let args = ["report", "-c", "config.json", "--hardware", "pc.json"];
        let output = self.run(&[&args[..], &["--output", text(&archive)], more].concat());
        assert_eq!(output.code, 0, "{}{}", output.stdout, output.stderr);
        unpack(&archive)
    }
}

#[test]
fn a_report_has_no_secrets_or_personal_details() {
    let folder = Folder::new();
    let crash = format!("The last text was {}.", PLANTED.join(" and "));
    fs::write(folder.path("crash.txt"), crash).unwrap();
    let files = folder.report(&["--crash", "crash.txt"]);
    for (name, text) in &files {
        for planted in PLANTED {
            assert!(!text.contains(planted), "{planted} is in {name}: {text}");
        }
    }
    let names: Vec<_> = files
        .keys()
        .filter_map(|name| name.rsplit('/').next())
        .collect();
    assert_eq!(
        names,
        [
            "about.json",
            "config.json",
            "crash.txt",
            "hardware.json",
            "plan.json"
        ]
    );
}

#[test]
fn a_report_still_makes_sense() {
    let files = Folder::new().report(&[]);
    let config: Value = serde_json::from_str(file(&files, "config.json")).unwrap();
    assert_eq!(config["distro"]["name"], "arch");
    let user = &config["users"]["accounts"][0]["name"];
    assert_eq!(*user, "<user-1>");
    let plan = file(&files, "plan.json");
    assert!(plan.contains("Create the user <user-1>"), "{plan}");
    let hardware: Value = serde_json::from_str(file(&files, "hardware.json")).unwrap();
    assert_eq!(hardware["cpu"]["threads"], 16);
    let disk = &hardware["disks"][0];
    let name = disk["ids"][0].as_str().unwrap();
    assert_eq!(disk["partitions"][0]["ids"][0], format!("{name}-part1"));
    let about: Value = serde_json::from_str(file(&files, "about.json")).unwrap();
    assert_eq!(about["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn a_report_lists_what_it_holds_and_what_is_missing() {
    let folder = Folder::new();
    let output = folder.run(&["report", "--hardware", "pc.json", "--output", "r.tar.gz"]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(output.stdout.contains("hardware.json"), "{}", output.stdout);
    assert!(output.stdout.contains("--crash"), "{}", output.stdout);
    assert!(
        output.stdout.contains("read the files"),
        "{}",
        output.stdout
    );

    let args = [
        "report",
        "--hardware",
        "pc.json",
        "--output",
        "s.tar.gz",
        "--json",
    ];
    let report = folder.run(&args).json();
    assert_eq!(report["path"], "s.tar.gz");
    let missing: Vec<_> = report["missing"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part["name"].clone())
        .collect();
    let expected = [
        "crash.txt",
        "log.txt",
        "journal.json",
        "config.json",
        "plan.json",
    ];
    assert_eq!(missing, expected);
}

#[test]
fn a_broken_config_does_not_stop_a_report() {
    let folder = Folder::new();
    fs::write(
        folder.path("config.json"),
        r#"{"distro": {"name": "archy"}}"#,
    )
    .unwrap();
    let files = folder.report(&[]);
    assert!(file(&files, "problems.json").contains("distro.name"));
    assert!(!files.keys().any(|name| name.ends_with("config.json")));
}

#[test]
fn a_config_that_cannot_be_planned_is_in_the_report_with_its_problems() {
    let folder = Folder::new();
    fs::write(
        folder.path("config.json"),
        r#"{"distro": {"name": "arch"}}"#,
    )
    .unwrap();
    let files = folder.report(&[]);
    file(&files, "config.json");
    assert!(file(&files, "problems.json").contains("disk.target"));
}

#[test]
fn a_report_hides_who_published_a_config() {
    let folder = Folder::new();
    let url = format!(
        "http://raw.example.com/plantedhub/dots/main/my.json#sha256={}",
        "0".repeat(64)
    );
    let output = folder.run(&[
        "report",
        "-c",
        &url,
        "--hardware",
        "pc.json",
        "--output",
        "r",
    ]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    let files = unpack(&folder.path("r"));
    assert!(files.keys().any(|name| name.ends_with("problems.json")));
    assert!(!format!("{files:?}").contains("plantedhub"), "{files:?}");
}

#[test]
fn a_report_never_replaces_a_file() {
    let folder = Folder::new();
    fs::write(folder.path("mine"), "keep me").unwrap();
    let output = folder.run(&[
        "report",
        "--hardware",
        "pc.json",
        "--output",
        "mine",
        "--json",
    ]);
    assert_eq!(output.code, 4);
    assert_eq!(output.json()["problems"][0]["code"], "report_not_saved");
    assert_eq!(fs::read_to_string(folder.path("mine")).unwrap(), "keep me");
}

#[test]
fn verbose_explains_what_happens_on_standard_error() {
    let folder = Folder::new();
    let args = [
        "plan",
        "-c",
        "config.json",
        "--hardware",
        "pc.json",
        "--json",
    ];
    let quiet = folder.run(&args);
    assert_eq!(quiet.stderr, "");
    let verbose = folder.run(&[&args[..], &["--verbose"]].concat());
    assert_eq!(verbose.stdout, quiet.stdout);
    assert!(verbose.stderr.contains("config.json"), "{}", verbose.stderr);
    let plan_id = quiet.json()["plan_id"].as_str().unwrap().to_owned();
    assert!(verbose.stderr.contains(&plan_id), "{}", verbose.stderr);
}

#[test]
fn verbose_hides_secrets() {
    let folder = Folder::new();
    let name = format!("{SECRET}.json");
    fs::copy(folder.path("config.json"), folder.path(&name)).unwrap();
    let args = ["plan", "-c", &name, "--hardware", "pc.json", "--verbose"];
    let output = folder.run(&args);
    assert!(output.stderr.contains("<secret>.json"), "{}", output.stderr);
    assert!(!output.stderr.contains(SECRET), "{}", output.stderr);
}

/// Crashes can only be forced in debug builds.
#[cfg(debug_assertions)]
mod crash {
    use super::*;

    const CRASH: (&str, &str) = ("TUXSCULPT_CRASH", "The secret is correct-horse-battery");

    #[test]
    fn saves_a_crash_file_and_explains_what_to_do() {
        let folder = TempDir::new().unwrap();
        let output = run(folder.path(), &["schema"], &[CRASH]);
        assert_eq!(output.code, 10);
        assert_eq!(output.stdout, "");
        assert!(!output.stderr.contains(SECRET), "{}", output.stderr);
        assert!(!output.stderr.contains("panicked at"), "{}", output.stderr);
        let command = output
            .stderr
            .lines()
            .find(|line| line.contains("tuxsculpt report --crash"));
        let path = command
            .unwrap()
            .trim()
            .rsplit(' ')
            .next()
            .unwrap()
            .trim_matches('"');
        let saved = fs::read_to_string(path).unwrap();
        assert!(saved.contains("The secret is <secret>"), "{saved}");
        assert!(saved.contains(env!("CARGO_PKG_VERSION")), "{saved}");
        assert!(saved.contains("tuxsculpt::cli"), "{saved}");
        assert!(output.stderr.contains("/issues/new"), "{}", output.stderr);
    }

    #[test]
    fn is_json_when_asked_for() {
        let folder = TempDir::new().unwrap();
        let output = run(folder.path(), &["schema", "--json"], &[CRASH]);
        assert_eq!(output.code, 10);
        let problem = &output.json()["problems"][0];
        assert_eq!(problem["code"], "crash");
        assert!(Path::new(problem["log"].as_str().unwrap()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let folder = TempDir::new().unwrap();
        let output = run(folder.path(), &["schema", "--json"], &[CRASH]);
        let path = output.json()["problems"][0]["log"]
            .as_str()
            .unwrap()
            .to_owned();
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn without_a_place_for_the_file_the_details_are_printed() {
        let folder = TempDir::new().unwrap();
        let output = run(folder.path(), &["schema"], &[CRASH, ("TMPDIR", "/nowhere")]);
        assert_eq!(output.code, 10);
        assert!(
            output.stderr.contains("The secret is <secret>"),
            "{}",
            output.stderr
        );
    }
}

#[test]
fn reports_work_without_a_detected_disk() {
    let folder = Folder::new();
    let hardware = serde_json::to_string(&computer(&[])).unwrap();
    fs::write(folder.path("pc.json"), hardware).unwrap();
    assert!(
        folder
            .report(&[])
            .keys()
            .any(|name| name.ends_with("plan.json"))
    );
}
