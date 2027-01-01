//! What `apply` and `preflight` refuse before they change anything. Real installs are tested in
//! virtual machines with `cargo xtask e2e`.
#![cfg(target_os = "linux")]

use std::{fs, process::Command};

use serde_json::{Value, json};

const AGREE: [&str; 2] = ["--yes", "--i-understand-data-risk"];

/// Runs `tuxsculpt <command> -c <config> --json`. Returns its exit code and output.
fn run(command: &str, changes: &Value, args: &[&str]) -> (i32, Value) {
    let mut config = json!({
        "distro": { "name": "arch" },
        "disk": { "target": "/dev/disk/by-id/no-such-disk" },
        "users": { "accounts": [{ "name": "ana", "admin": true, "password": { "secret": "ana" } }] },
    });
    json_patch::merge(&mut config, changes);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.json");
    fs::write(&path, config.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"))
        .arg(command)
        .arg("-c")
        .arg(&path)
        .arg("--json")
        .args(args)
        .env_remove("tuxsculpt_ana")
        .output()
        .unwrap();
    let json = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code().unwrap(), json)
}

fn codes(output: &Value) -> Vec<&str> {
    let problems = output["problems"].as_array().unwrap();
    problems
        .iter()
        .map(|problem| problem["code"].as_str().unwrap())
        .collect()
}

#[test]
fn everything_it_needs_is_listed() {
    let (code, output) = run("apply", &json!({}), &[]);
    assert_eq!(code, 5);
    let expected = ["needs_confirmation", "missing_secret", "needs_confirmation"];
    assert_eq!(codes(&output), expected, "{output:#}");
    assert!(output.to_string().contains("tuxsculpt_ana"));
}

#[test]
fn agreeing_to_install_does_not_agree_to_lose_data() {
    let (code, output) = run("apply", &json!({}), &["--yes"]);
    assert_eq!(code, 5);
    assert!(output.to_string().contains("--i-understand-data-risk"));
}

#[test]
fn a_secrets_file_provides_secrets() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("secrets.json");
    fs::write(&path, r#"{ "ana": "correct horse" }"#).unwrap();
    let (code, output) = run(
        "apply",
        &json!({}),
        &["--secrets-file", path.to_str().unwrap()],
    );
    assert_eq!(code, 5);
    assert!(!codes(&output).contains(&"missing_secret"), "{output:#}");
}

#[test]
fn another_plan_is_refused() {
    let args = [&AGREE[..], &["--plan-id", "abc"]].concat();
    let (code, output) = run("apply", &json!({}), &args);
    assert_eq!((code, codes(&output)), (3, vec!["plan_changed"]));
}

#[test]
fn what_cannot_be_installed_yet_is_refused() {
    let apparmor = json!({ "security": { "access_control": "apparmor" } });
    for command in ["apply", "preflight", "plan", "validate"] {
        let (code, output) = run(command, &apparmor, &[]);
        assert_eq!(code, 3, "{output:#}");
        assert!(codes(&output).contains(&"not_supported_yet"), "{output:#}");
    }
}

#[test]
fn a_config_that_cannot_be_installed_yet_is_not_valid() {
    let (_, output) = run(
        "validate",
        &json!({ "security": { "access_control": "apparmor" } }),
        &[],
    );
    assert_eq!(output["valid"], false, "{output:#}");
}

#[test]
fn a_wrong_config_is_refused() {
    let (code, _) = run("apply", &json!({ "distro": { "name": "archy" } }), &AGREE);
    assert_eq!(code, 2);
}

#[test]
fn a_dry_run_shows_the_plan() {
    let (code, output) = run("apply", &json!({}), &["--dry-run"]);
    assert_eq!(code, 0);
    assert!(output["plan_id"].is_string());
}
