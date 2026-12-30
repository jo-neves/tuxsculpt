//! `tuxsculpt self-update`, with a copy of the program and a release on this computer.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;
use tempfile::TempDir;

use self::release::Release;

#[path = "common/release.rs"]
mod release;

const ARCHIVE: &str = "tuxsculpt-x86_64-unknown-linux-musl.tar.gz";
const NEW: &[u8] = b"the new program";

/// A copy of the program in `folder` of a new home folder.
struct Installed {
    home: TempDir,
    program: PathBuf,
}

impl Installed {
    fn new(folder: &str) -> Self {
        // On the same disk as the program, which is too large to copy for each test.
        let home = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let program = home.path().join(folder).join("tuxsculpt");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::hard_link(env!("CARGO_BIN_EXE_tuxsculpt"), &program).unwrap();
        Self { home, program }
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.home.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn update(&self, release: &Release) -> (i32, Value) {
        let output = Command::new(&self.program)
            .args(["self-update", "--json"])
            .env("TUXSCULPT_TEST_RELEASE", &release.address)
            .env("TUXSCULPT_TEST_RELEASE_KEY", &release.key)
            .output()
            .unwrap();
        let reply = serde_json::from_slice(&output.stdout);
        let reply = reply.unwrap_or_else(|_| panic!("{output:?}"));
        (output.status.code().unwrap(), reply)
    }

    fn is_new(&self) -> bool {
        fs::read(&self.program).unwrap() == NEW
    }
}

fn archive() -> Vec<u8> {
    let zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(zip);
    let mut header = tar::Header::new_gnu();
    header.set_size(NEW.len() as u64);
    header.set_cksum();
    let name = Path::new("tuxsculpt-x86_64-unknown-linux-musl/tuxsculpt");
    archive.append_data(&mut header, name, NEW).unwrap();
    archive.into_inner().unwrap().finish().unwrap()
}

fn release(version: &str) -> Release {
    Release::new(version, &[(ARCHIVE, &archive())])
}

#[test]
fn the_program_is_replaced_by_the_newest_one() {
    let installed = Installed::new("bin");
    let (code, reply) = installed.update(&release("99.0.0"));
    assert_eq!(code, 0, "{reply:#}");
    assert_eq!(reply["updated"], true);
    assert_eq!(reply["version"], "99.0.0");
    assert_eq!(reply["from"], env!("CARGO_PKG_VERSION"));
    assert!(installed.is_new());
    let mode = fs::metadata(&installed.program).unwrap().permissions();
    assert_eq!(mode.mode() & 0o111, 0o111);
    let folder = installed.program.parent().unwrap();
    assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
}

#[test]
fn only_a_newer_version_is_installed() {
    for version in [env!("CARGO_PKG_VERSION"), "0.9.0", "1.0.0-rc.1"] {
        let installed = Installed::new("bin");
        let release = release(version);
        let (code, reply) = installed.update(&release);
        assert_eq!((code, &reply["updated"]), (0, &Value::Bool(false)));
        assert_eq!(reply["version"], env!("CARGO_PKG_VERSION"));
        assert!(!installed.is_new());
        assert!(!release.asked_for().contains(&ARCHIVE.to_owned()));
    }
}

#[test]
fn a_changed_program_is_never_installed() {
    let installed = Installed::new("bin");
    let release = release("99.0.0");
    release.replace(ARCHIVE, b"bad");
    let (code, reply) = installed.update(&release);
    assert_eq!(code, 3);
    assert_eq!(reply["problems"][0]["code"], "wrong_signature");
    assert!(!installed.is_new());
}

#[test]
fn what_another_tool_installed_is_updated_with_that_tool() {
    let metadata = "lib/python3.14/site-packages/tuxsculpt-1.0.0.dist-info/METADATA";
    for (folder, file, command) in [
        ("bin", ".crates.toml", "cargo install tuxsculpt --locked"),
        (
            "lib/node_modules/@tuxsculpt/linux-x64/bin",
            "x",
            "npm install --global tuxsculpt@latest",
        ),
        (
            "venv/bin",
            &format!("venv/{metadata}"),
            "pip install --upgrade tuxsculpt",
        ),
        ("uv/tools/tuxsculpt/bin", "x", "uv tool upgrade tuxsculpt"),
        ("pipx/venvs/tuxsculpt/bin", "x", "pipx upgrade tuxsculpt"),
    ] {
        let installed = Installed::new(folder);
        installed.write(
            file,
            "[v1]\n\"tuxsculpt 1.0.0 (registry)\" = [\"tuxsculpt\"]\n",
        );
        let release = release("99.0.0");
        let (code, reply) = installed.update(&release);
        assert_eq!(code, 3, "{folder}: {reply:#}");
        let problem = &reply["problems"][0];
        assert_eq!(problem["code"], "installed_by_other_tool");
        assert!(
            problem["fix"].as_str().unwrap().contains(command),
            "{problem}"
        );
        assert!(!installed.is_new());
        assert_eq!(release.asked_for(), [] as [&str; 0]);
    }
}

#[test]
fn cargo_only_updates_what_it_installed() {
    let installed = Installed::new("bin");
    installed.write(
        ".crates.toml",
        "[v1]\n\"ripgrep 15.0.0 (registry)\" = [\"rg\"]\n",
    );
    assert_eq!(installed.update(&release("99.0.0")).0, 0);
    assert!(installed.is_new());
}
