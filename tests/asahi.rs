//! `tuxsculpt apple-silicon-prepare`, with pretended macOS programs. `tuxsculpt` only acts as if it
//! ran on macOS in builds for tests.

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use tempfile::TempDir;

use self::release::Release;

#[path = "common/release.rs"]
mod release;

const ARCHIVE: &str = "tuxsculpt-aarch64-unknown-linux-musl.tar.gz";
const LINUX_NAME: &str = "Fedora Asahi Remix 45 Minimal";

/// A Mac with pretended programs. The installer downloads the extra files as Asahi's does.
struct Mac {
    folder: TempDir,
    release: Release,
}

impl Mac {
    fn new(processor: &str) -> Self {
        let mac = Self {
            folder: TempDir::new().unwrap(),
            release: Release::new(
                env!("CARGO_PKG_VERSION"),
                &[(ARCHIVE, &archive(&program(183)))],
            ),
        };
        let data = json!({ "os_list": [
            { "name": "Fedora Asahi Remix 45 with KDE Plasma", "extras": ["https://example.com/a.rpm"] },
            { "name": LINUX_NAME, "extras": {}, "package": "https://example.com/minimal.zip" },
            { "name": "UEFI environment only (m1n1 + U-Boot + ESP)" },
        ] });
        fs::write(mac.path("data.json"), data.to_string()).unwrap();
        fs::create_dir(mac.path("received")).unwrap();
        fs::create_dir(mac.path("bin")).unwrap();
        mac.program(
            "sysctl",
            &format!("case $2 in hw.memsize) echo 17179869184 ;; *) echo '{processor}' ;; esac"),
        );
        mac.program(
            "diskutil",
            "echo '   Disk Size:   494.4 GB (494384795648 Bytes) (exactly 965595304 512-Byte-Units)'",
        );
        mac.program(
            "curl",
            r#"while [ $# -gt 1 ]; do [ "$1" != --output ] || output=$2; shift; done
echo "$1" >> "$MAC/downloads"
case $1 in
*/latest) echo v0.9.1 > "$output" ;;
*.json) cp "$MAC/data.json" "$output" ;;
*) echo '#!/bin/sh' > "$MAC/install.sh" && tar -czf "$output" -C "$MAC" install.sh ;;
esac"#,
        );
        mac.program(
            "caffeinate",
            r#"echo "$*" > "$MAC/started"
test -f install.sh || exit 3
cp installer_data.json "$MAC/used.json"
for url in $(grep -o 'http://[^"]*' installer_data.json); do
    /usr/bin/curl -fsS --head "$url" > /dev/null &&
    /usr/bin/curl -fsS --range 0-1048575 -o "$MAC/received/${url##*/}" "$url" || exit 1
done
exit "${INSTALLER_CODE:-0}""#,
        );
        mac
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn program(&self, name: &str, script: &str) {
        let path = self.path("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, config: &Value, options: &[&str]) -> Command {
        let file = self.path("my.json");
        fs::write(&file, config.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"));
        let path = format!("{}:/usr/bin:/bin", self.path("bin").display());
        command
            .args(["apple-silicon-prepare", "--json", "-c"])
            .arg(file)
            .args(options)
            .env("PATH", path)
            .env("MAC", self.folder.path())
            .env("TUXSCULPT_TEST_MACOS", "1")
            .env("TUXSCULPT_TEST_RELEASE", &self.release.address)
            .env("TUXSCULPT_TEST_RELEASE_KEY", &self.release.key)
            // The extra files come from this computer, which a proxy can't reach.
            .env("http_proxy", "http://127.0.0.1:1");
        command
    }

    fn run(&self, config: &Value, options: &[&str]) -> (i32, Value) {
        reply(&self.command(config, options).output().unwrap())
    }

    fn started(&self) -> bool {
        self.path("started").exists()
    }
}

fn reply(output: &Output) -> (i32, Value) {
    let text = String::from_utf8_lossy(&output.stdout);
    let value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{output:?}"));
    (output.status.code().unwrap(), value)
}

fn codes(reply: &Value) -> Vec<&str> {
    let problems = reply["problems"].as_array().unwrap().iter();
    problems
        .map(|problem| problem["code"].as_str().unwrap())
        .collect()
}

fn config(changes: &Value) -> Value {
    let mut config = json!({
        "distro": { "name": "fedora" },
        "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "me" } }] },
    });
    json_patch::merge(&mut config, changes);
    config
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// The start of a program for Linux on ARM.
fn program(processor: u8) -> Vec<u8> {
    let mut bytes = vec![0x7f, b'E', b'L', b'F', 2, 1, 1];
    bytes.resize(18, 0);
    bytes.extend([processor, 0]);
    bytes.resize(3 << 20, 7);
    bytes
}

/// Packs a program as a release does.
fn archive(program: &[u8]) -> Vec<u8> {
    let zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(zip);
    let mut header = tar::Header::new_gnu();
    header.set_size(program.len() as u64);
    header.set_cksum();
    let name = "tuxsculpt-aarch64-unknown-linux-musl/tuxsculpt";
    archive.append_data(&mut header, name, program).unwrap();
    archive.into_inner().unwrap().finish().unwrap()
}

#[test]
fn the_program_for_linux_comes_from_the_release() {
    let mac = Mac::new("Apple M1");
    let (code, reply) = mac.run(&config(&json!({})), &["--yes"]);
    assert_eq!(code, 0, "{reply:#}");
    let sent = fs::read(mac.path("received/tuxsculpt")).unwrap();
    assert_eq!(sent, program(183)[..1 << 20]);
    let command = reply["then_run"].as_str().unwrap();
    assert!(
        command.starts_with("/boot/efi/asahi/extras/tuxsculpt "),
        "{command}"
    );
}

#[test]
fn nothing_starts_without_the_right_program_for_linux() {
    for (bytes, expected) in [
        (b"changed".to_vec(), "wrong_signature"),
        (archive(&program(62)), "wrong_program"),
    ] {
        let mut mac = Mac::new("Apple M1");
        if expected == "wrong_signature" {
            mac.release.replace(ARCHIVE, &bytes);
        } else {
            mac.release = Release::new(env!("CARGO_PKG_VERSION"), &[(ARCHIVE, &bytes)]);
        }
        let (code, reply) = mac.run(&config(&json!({})), &["--yes"]);
        assert_eq!((code, codes(&reply)), (4, vec![expected]));
        assert!(!mac.started() && !mac.path("downloads").exists());
        // A changed file isn't something to work around.
        let fix = reply["problems"][0]["fix"].as_str().unwrap();
        let has_option = fix.contains("--linux-program");
        assert_eq!(has_option, expected == "wrong_program", "{fix}");
    }
}

#[test]
fn asahi_s_installer_gets_the_config_and_the_program() {
    let mac = Mac::new("Apple M2 Pro");
    let file = mac.path("tuxsculpt-linux");
    fs::write(&file, program(183)).unwrap();
    let file = file.to_str().unwrap();
    let (code, reply) = mac.run(
        &config(&json!({ "apps": { "catalog": ["firefox"] } })),
        &["--yes", "--linux-program", file],
    );
    assert_eq!(code, 0, "{reply:#}");
    let started = fs::read_to_string(mac.path("started")).unwrap();
    assert_eq!(started, "-dis sudo -E ./install.sh\n");

    // Only the system that the config is for can be chosen.
    let used = read(&mac.path("used.json"));
    let systems = used["os_list"].as_array().unwrap();
    assert_eq!(systems.len(), 1);
    assert_eq!(systems[0]["name"], LINUX_NAME);
    assert_eq!(systems[0]["extras"].as_array().unwrap().len(), 2);

    let handed = read(&mac.path("received/tuxsculpt.json"));
    assert_eq!(handed["disk"]["target"], "/dev/nvme0n1");
    assert_eq!(handed["apps"]["catalog"], json!(["firefox"]));
    let sent = fs::read(mac.path("received/tuxsculpt")).unwrap();
    assert_eq!(sent, program(183)[..1 << 20]);
    assert_eq!(mac.release.asked_for(), [] as [&str; 0]);

    let folder = "/boot/efi/asahi/extras";
    let command = format!("{folder}/tuxsculpt apply -c {folder}/tuxsculpt.json --yes");
    assert_eq!(reply["then_run"], command);
    assert_eq!(reply["needs"][0]["provide_with"], "tuxsculpt_me");
}

#[test]
fn nothing_starts_without_consent() {
    let mac = Mac::new("Apple M1");
    let (code, reply) = mac.run(&config(&json!({})), &[]);
    assert_eq!((code, codes(&reply)), (5, vec!["needs_confirmation"]));

    let m3 = Mac::new("Apple M3 Max");
    let experimental = config(&json!({ "apple": { "experimental": true } }));
    let (code, reply) = m3.run(&experimental, &["--yes"]);
    assert_eq!((code, codes(&reply)), (5, vec!["needs_confirmation"]));
    let fix = reply["problems"][0]["fix"].as_str().unwrap();
    assert!(fix.contains("--allow-experimental-mac"), "{fix}");
    assert!(!mac.started() && !m3.started() && !m3.path("downloads").exists());
    assert!(mac.release.asked_for().is_empty() && m3.release.asked_for().is_empty());

    let (code, reply) = m3.run(&experimental, &["--yes", "--allow-experimental-mac"]);
    assert_eq!(code, 0, "{reply:#}");
    assert!(m3.started());
}

#[test]
fn what_can_not_work_is_refused_before_the_download() {
    let script = json!({ "post_install": { "scripts": ["setup.sh"] } });
    for (processor, changes, expected, code) in [
        ("Intel(R) Core(TM) i7", json!({}), "wrong_mac", 3),
        ("Apple M4", json!({}), "unsupported_computer", 2),
        ("Apple M3", json!({}), "experimental_mac", 2),
        (
            "Apple M1",
            json!({ "distro": { "name": "arch" } }),
            "needs_fedora",
            2,
        ),
        (
            "Apple M1",
            json!({ "disk": { "target": "image" } }),
            "wrong_target",
            2,
        ),
        ("Apple M1", script, "local_file", 2),
    ] {
        let mac = Mac::new(processor);
        let (found, reply) = mac.run(&config(&changes), &["--yes"]);
        assert_eq!(found, code, "{reply:#}");
        assert!(codes(&reply).contains(&expected), "{reply:#}");
        assert!(!mac.path("downloads").exists(), "{expected}");
    }

    // The program for this Mac doesn't run on Linux, and one for Intel doesn't run there.
    let mac = Mac::new("Apple M1");
    let file = mac.path("program");
    for bytes in [program(62), b"\xcf\xfa\xed\xfe".to_vec()] {
        fs::write(&file, bytes).unwrap();
        let options = ["--yes", "--linux-program", file.to_str().unwrap()];
        let (code, reply) = mac.run(&config(&json!({})), &options);
        assert_eq!((code, codes(&reply)), (2, vec!["wrong_program"]));
    }
}

#[test]
fn failures_say_what_stopped() {
    let mac = Mac::new("Apple M1");
    let output = mac
        .command(&config(&json!({})), &["--yes"])
        .env("INSTALLER_CODE", "1")
        .output()
        .unwrap();
    let (code, answer) = reply(&output);
    assert_eq!((code, codes(&answer)), (4, vec!["asahi_failed"]));

    fs::write(
        mac.path("data.json"),
        json!({ "os_list": [{ "name": "Other" }] }).to_string(),
    )
    .unwrap();
    let (code, answer) = mac.run(&config(&json!({})), &["--yes"]);
    assert_eq!((code, codes(&answer)), (4, vec!["asahi_changed"]));

    mac.program("curl", "echo 'no network' >&2; exit 6");
    let (code, answer) = mac.run(&config(&json!({})), &["--yes"]);
    assert_eq!((code, codes(&answer)), (4, vec!["download_failed"]));
}

#[test]
fn it_only_runs_on_macos() {
    let mac = Mac::new("Apple M1");
    let mut command = mac.command(&config(&json!({})), &["--yes"]);
    let output = command.env_remove("TUXSCULPT_TEST_MACOS").output().unwrap();
    if cfg!(target_os = "macos") {
        return;
    }
    let (code, reply) = reply(&output);
    assert_eq!((code, codes(&reply)), (7, vec!["unsupported_host"]));
}
