//! The command line, as people and programs use it.

mod common;

use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use common::{DISK, computer, windows_computer};
use serde_json::{Value, json};
use tempfile::TempDir;
use tuxsculpt::detect::Hardware;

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

fn run(args: &[&str]) -> Output {
    run_with_input(args, "")
}

fn run_with_input(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that doesn't read its input may have closed it already.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    Output {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// A folder with a config and a hardware report.
struct Files {
    folder: TempDir,
}

impl Files {
    fn new(config: &Value, hardware: &Hardware) -> Self {
        let files = Self {
            folder: TempDir::new().unwrap(),
        };
        fs::write(files.path("config.json"), config.to_string()).unwrap();
        fs::write(
            files.path("hardware.json"),
            serde_json::to_string(hardware).unwrap(),
        )
        .unwrap();
        files
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// Runs a command with the config and the hardware report.
    fn run(&self, command: &str, more: &[&str]) -> Output {
        let (config, hardware) = (self.path("config.json"), self.path("hardware.json"));
        let mut args = vec![command, "-c", text(&config), "--hardware", text(&hardware)];
        args.extend(more);
        run(&args)
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn valid() -> Value {
    json!({
        "distro": { "name": "arch" },
        "disk": { "target": DISK },
        "network": { "manager": "networkmanager" },
        "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "me" } }] },
    })
}

#[test]
fn validate_accepts_a_good_config() {
    let files = Files::new(&valid(), &computer(&[]));
    let output = files.run("validate", &[]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert_eq!(output.stdout, "The config is valid.\n");
    assert_eq!(output.stderr, "");

    let output = files.run("validate", &["--json"]);
    assert_eq!(output.code, 0);
    assert_eq!(
        output.json(),
        json!({ "valid": true, "problems": [], "runs_code": [] })
    );
}

#[test]
fn validate_reports_problems_with_their_fix() {
    let mut config = valid();
    config["distro"]["name"] = json!("alpine");
    config["init"] = json!("systemd");
    let files = Files::new(&config, &computer(&[]));
    let output = files.run("validate", &["--json"]);
    assert_eq!(output.code, 2);
    let report = output.json();
    assert_eq!(report["valid"], false);
    let problem = &report["problems"][0];
    assert_eq!(problem["code"], "unavailable");
    assert_eq!(problem["severity"], "error");
    assert_eq!(problem["path"], "init");
    assert!(problem["fix"].is_string());

    let output = files.run("validate", &[]);
    assert_eq!(output.code, 2);
    assert!(output.stdout.contains("init: "), "{}", output.stdout);
}

#[test]
fn validate_lists_the_code_a_config_runs() {
    let mut config = valid();
    config["post_install"] = json!({ "scripts": ["./setup.sh"] });
    let files = Files::new(&config, &computer(&[]));
    let report = files.run("validate", &["--json"]).json();
    assert_eq!(report["runs_code"][0]["kind"], "script");
    let text = files.run("validate", &[]).stdout;
    assert!(text.contains("This config runs code"), "{text}");
    assert!(text.contains("setup.sh"), "{text}");
}

#[test]
fn unreadable_configs_use_the_same_format() {
    let output = run(&["validate", "-c", "missing.json", "--json"]);
    assert_eq!(output.code, 2);
    let report = output.json();
    assert_eq!(report["valid"], false);
    assert_eq!(report["problems"][0]["code"], "unreadable_file");
    let output = run(&["plan", "-c", "missing.json", "--json"]);
    assert_eq!(output.code, 2);
    assert_eq!(output.json()["problems"][0]["code"], "unreadable_file");
}

#[test]
fn layers_and_single_values_are_merged() {
    let files = Files::new(&valid(), &computer(&[]));
    fs::write(
        files.path("more.json"),
        json!({ "distro": { "name": "debian" } }).to_string(),
    )
    .unwrap();
    let more = files.path("more.json");
    let plan = files
        .run(
            "plan",
            &["-c", text(&more), "--set", "distro.release=13", "--json"],
        )
        .json();
    let step = plan["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "system.bootstrap")
        .unwrap();
    assert_eq!(step["action"]["distro"], "debian");
}

#[test]
fn reads_a_config_from_standard_input() {
    let files = Files::new(&valid(), &computer(&[]));
    let hardware = files.path("hardware.json");
    let args = ["validate", "-c", "-", "--hardware", text(&hardware)];
    let output = run_with_input(&args, &valid().to_string());
    assert_eq!(output.code, 0, "{}", output.stdout);
    assert_eq!(output.stdout, "The config is valid.\n");
    assert_eq!(run_with_input(&args, "{}").code, 2);
}

#[test]
fn plan_is_complete_as_json() {
    let files = Files::new(&valid(), &windows_computer("ntfs"));
    let output = files.run("plan", &["--json"]);
    assert_eq!(output.code, 0, "{}", output.stdout);
    let plan = output.json();
    assert_eq!(plan["plan_id"].as_str().unwrap().len(), 64);
    assert_eq!(plan["erases_data"], true);
    assert_eq!(plan["disks"][0]["partitions"][1]["label"], "Windows");
    assert_eq!(plan["needs"][0]["provide_with"], "--i-understand-data-risk");
    assert_eq!(plan["steps"][0]["id"], "preflight.check");
    let again = files.run("plan", &["--json"]);
    assert_eq!(output.stdout, again.stdout);
}

#[test]
fn plan_shows_what_it_erases_to_people() {
    let files = Files::new(&valid(), &windows_computer("ntfs"));
    let mut output = files.run("plan", &[]);
    assert_eq!(output.code, 0);
    // The ID covers the tool's version, so it changes with each release.
    output.stdout = output
        .stdout
        .lines()
        .filter(|line| !line.starts_with("Plan ID: "))
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(output.stdout);
}

#[test]
fn a_plan_for_an_invalid_config_has_the_problems() {
    let files = Files::new(&json!({}), &computer(&[]));
    let output = files.run("plan", &["--json"]);
    assert_eq!(output.code, 2);
    assert_eq!(output.json()["problems"][0]["path"], "distro.name");
}

#[test]
fn explain_describes_an_option() {
    let output = run(&["explain", "audio.server", "--json"]);
    assert_eq!(output.code, 0);
    assert_eq!(output.json()["path"], "audio.server");
    let text = run(&["explain", "audio.server"]).stdout;
    assert!(text.contains("pipewire"), "{text}");
    assert!(text.starts_with("audio.server\n"), "{text}");
}

#[test]
fn explain_says_what_cannot_change_later() {
    let text = run(&["explain", "disk.filesystem"]).stdout;
    assert!(text.contains("can't be changed after install"), "{text}");
}

#[test]
fn explain_suggests_a_close_option() {
    let output = run(&["explain", "audio.sever", "--json"]);
    assert_eq!(output.code, 2);
    let problem = &output.json()["problems"][0];
    assert_eq!(problem["code"], "unknown_option");
    assert!(problem["fix"].as_str().unwrap().contains("audio.server"));
}

#[test]
fn catalog_search_finds_apps_for_a_distro() {
    let output = run(&["catalog", "search", "firefox", "--json"]);
    assert_eq!(output.code, 0);
    let found = output.json();
    let firefox = found
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "apps.catalog.firefox")
        .unwrap()
        .clone();
    assert!(firefox["summary"].is_string());

    let all = run(&["catalog", "list", "--json"]).json();
    let alpine = run(&["catalog", "list", "--distro", "alpine", "--json"]).json();
    assert!(alpine.as_array().unwrap().len() < all.as_array().unwrap().len());
    assert!(
        alpine
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["path"] != "init.systemd")
    );
}

#[test]
fn a_search_without_results_says_so() {
    let output = run(&["catalog", "search", "qqqq"]);
    assert_eq!(output.code, 0);
    assert_eq!(output.stdout, "Nothing in the catalog matches \"qqqq\".\n");
    let output = run(&["catalog", "search", "qqqq", "--json"]);
    assert_eq!(output.json(), json!([]));
}

#[test]
fn presets_can_be_listed_and_shown() {
    let names = run(&["presets", "list", "--json"]).json();
    assert!(names.as_array().unwrap().contains(&json!("fedora-kde")));
    let preset = run(&["presets", "show", "fedora-kde"]);
    assert_eq!(preset.json()["distro"]["name"], "fedora");
    let unknown = run(&["presets", "show", "fedora-kd", "--json"]);
    assert_eq!(unknown.code, 2);
    assert_eq!(unknown.json()["problems"][0]["code"], "unknown_preset");
}

#[test]
fn suggestions_are_only_made_for_typing_mistakes() {
    let fix = |name| {
        let problem = run(&["presets", "show", name, "--json"]).json()["problems"][0].clone();
        assert!(problem["path"].is_null(), "{problem}");
        problem["fix"].as_str().unwrap().to_owned()
    };
    assert!(fix("fedora-kd").contains("Did you mean \"fedora-kde\"?"));
    assert!(!fix("nope").contains("Did you mean"));
}

#[test]
fn help_is_plain_text() {
    let text = run(&["catalog", "list"]).stdout + &run(&["explain", "audio.server"]).stdout;
    assert!(!text.contains('`'), "{text}");
}

#[test]
fn plan_names_the_packages_it_installs() {
    let text = Files::new(&valid(), &computer(&[])).run("plan", &[]).stdout;
    assert!(text.contains("linux-firmware"), "{text}");
}

/// Returns the first JSON example in a document, which people and agents copy.
fn documented_config(document: &str) -> Value {
    // Git may check files out with Windows line endings.
    let document = document.replace('\r', "");
    let (_, after) = document.split_once("```json\n").unwrap();
    serde_json::from_str(after.split_once("```").unwrap().0).unwrap()
}

#[test]
fn documented_configs_are_valid() {
    let mut hardware = computer(&[]);
    hardware.disks[0].path = "/dev/nvme0n1".to_owned();
    for document in [include_str!("../README.md"), include_str!("../AGENTS.md")] {
        let files = Files::new(&documented_config(document), &hardware);
        let output = files.run("validate", &[]);
        assert_eq!(output.code, 0, "{}", output.stdout);
        assert!(!output.stdout.contains("Nobody can sign in"));
    }
}

#[test]
fn schema_is_printed() {
    assert!(run(&["schema"]).json()["properties"]["distro"].is_object());
}

#[test]
fn wrong_usage_is_json_when_asked_for() {
    let output = run(&["validate", "--nope", "--json"]);
    assert_eq!(output.code, 2);
    assert_eq!(output.json()["problems"][0]["code"], "usage");
    let output = run(&["validate", "--nope"]);
    assert_eq!(output.code, 2);
    assert_eq!(output.stdout, "");
    assert!(output.stderr.contains("--nope"));
}

#[test]
fn help_and_version_succeed() {
    for args in [["--help"], ["--version"]] {
        let output = run(&args);
        assert_eq!(output.code, 0);
        assert!(output.stdout.contains("tuxsculpt"));
    }
}

#[test]
fn an_unreadable_hardware_report_is_an_error() {
    let files = Files::new(&valid(), &computer(&[]));
    fs::write(files.path("hardware.json"), "{}").unwrap();
    let output = files.run("validate", &["--json"]);
    assert_eq!(output.code, 2);
    assert_eq!(
        output.json()["problems"][0]["code"],
        "invalid_hardware_report"
    );
}

/// On every system, because each one is asked in its own way.
#[test]
fn detect_finds_this_computer() {
    let output = run(&["detect", "--json"]);
    // Containers don't always have "lsblk".
    if output.code == 3 {
        assert_eq!(output.json()["problems"][0]["code"], "detection_failed");
        return;
    }
    assert_eq!(output.code, 0);
    let hardware = output.json();
    assert!(
        hardware["cpu"]["threads"].as_u64() > Some(0),
        "{hardware:#}"
    );
    let host = if cfg!(windows) {
        json!("windows")
    } else if cfg!(target_os = "macos") {
        json!("macos")
    } else {
        Value::Null
    };
    assert_eq!(hardware["host"], host);
}

#[cfg(target_os = "linux")]
#[test]
fn a_computer_without_lsblk_is_not_ready() {
    let empty = TempDir::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"))
        .args(["detect", "--json"])
        .env("PATH", empty.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("detection_failed"), "{stdout}");
}

/// Every write to `/dev/full` fails, like on a full disk.
#[cfg(target_os = "linux")]
#[test]
fn output_that_cannot_be_written_is_a_failure() {
    let full = || {
        fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap()
    };
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"));
        command.arg("schema").stdout(full());
        command
    };
    let output = command().output().unwrap();
    assert_eq!(output.status.code(), Some(4));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("Couldn't write the output"), "{message}");

    // Nowhere is left to write the message, but it still isn't a crash.
    let status = command().stderr(full()).status().unwrap();
    assert_eq!(status.code(), Some(4));
}

#[test]
fn the_wizard_does_not_read_a_config_from_its_own_input() {
    let output = run_with_input(&["wizard", "--plain", "--from", "-"], "{}\n");
    assert_eq!(output.code, 2, "{}", output.stderr);
    assert!(
        output.stderr.contains("standard input"),
        "{}",
        output.stderr
    );
}

#[test]
fn a_computer_without_an_installed_system_has_nothing_to_manage() {
    let files = Files::new(&valid(), &computer(&[]));
    let file = files.path("config.json");
    let config = text(&file);
    let apply = ["apply", "--mode", "manage", "-c", config, "--yes", "--json"];
    let plan = ["plan", "--mode", "manage", "-c", config, "--json"];
    let validate = ["validate", "--mode", "manage", "-c", config, "--json"];
    let commands: [&[&str]; 12] = [
        &["status", "--json"],
        &["migrate", "--yes", "--json"],
        &["migrate", "--dry-run", "--json"],
        &["migrate", "-c", config, "--yes", "--json"],
        &["system-upgrade", "--yes", "--json"],
        &["system-upgrade", "--to", "13", "--dry-run", "--json"],
        &["status", "--check-updates", "--json"],
        &["undo", "--yes", "--json"],
        &["undo", "3", "--dry-run", "--json"],
        &apply,
        &plan,
        &validate,
    ];
    for args in commands {
        let output = run(args);
        assert_eq!(output.code, 3, "{args:?}: {}", output.stdout);
        let problem = &output.json()["problems"][0];
        assert_eq!(problem["code"], "not_managed", "{args:?}");
        assert!(problem["fix"].is_string(), "{args:?}");
    }
}

#[test]
fn a_hardware_report_is_never_about_this_system() {
    let files = Files::new(&valid(), &computer(&[]));
    assert_eq!(files.run("plan", &["--json"]).json()["mode"], "install");
    assert_eq!(files.run("plan", &["--mode", "manage"]).code, 2);
}

#[test]
fn a_toolbox_is_only_for_the_direct_route() {
    let toolbox = ["--toolbox", "b.squashfs", "--json"];
    let output = run(&[&["apply", "-c", "a.json"][..], &toolbox].concat());
    assert_eq!(output.code, 2);
    assert_eq!(output.json()["problems"][0]["code"], "usage");
}

#[test]
#[cfg(target_os = "linux")]
fn the_direct_route_never_installs_when_asked_to_change_this_system() {
    let change = ["apply", "-c", "a.json", "--mode", "manage"];
    for route in [
        &["--via", "direct", "--json"][..],
        &["--via", "direct", "--toolbox", "b.squashfs", "--json"],
    ] {
        let output = run(&[&change[..], route].concat());
        assert_eq!(output.code, 2);
        let problem = &output.json()["problems"][0];
        assert_eq!(problem["code"], "usage");
        let fix = problem["fix"].as_str().unwrap();
        assert!(fix.contains("--mode install"), "{fix}");
    }
}

#[test]
fn boot_options_are_the_only_way_to_agree_to_an_unattended_install() {
    for flag in ["--i-understand-data-risk", "--allow-scripts"] {
        let output = run(&["apply", "--from-boot-options", flag, "--json"]);
        assert_eq!(output.code, 2, "{flag}");
        assert_eq!(output.json()["problems"][0]["code"], "usage", "{flag}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn boot_options_are_needed_for_an_unattended_install() {
    // This computer didn't start with them.
    let output = run(&["apply", "--from-boot-options", "--json"]);
    assert_eq!(output.code, 2);
    assert_eq!(output.json()["problems"][0]["code"], "missing_boot_option");
}

#[test]
#[cfg(target_os = "linux")]
fn rescue_needs_root_and_an_agreement_only_with_a_fix() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    for args in [
        &["rescue", "--json"][..],
        &[
            "rescue",
            "--fix",
            "bootloader",
            "--fix",
            "initramfs",
            "--json",
        ],
    ] {
        let output = run(args);
        assert_eq!(output.code, 3, "{args:?}");
        assert_eq!(output.json()["problems"][0]["code"], "needs_root");
    }
    for args in [
        &["rescue", "--yes", "--json"][..],
        &["rescue", "--fix", "coffee", "--json"],
        &["rescue", "--fix", "bootloader", "--shell", "--json"],
    ] {
        assert_eq!(run(args).code, 2, "{args:?}");
    }
}
