//! Installs Linux on Macs with Apple's own processor. Only Asahi's installer can do that, and it runs
//! in macOS. This starts it with a single choice, the smallest Fedora, and with the config as an
//! extra file, so that `tuxsculpt` can finish the setup on the first start.

mod server;

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde_json::Value;

use self::server::Server;
use crate::{
    config::{Config, text::DiskTarget},
    detect::{Hardware, macos},
    diagnostic::Diagnostic,
    release::Release,
};

/// The only internal disk of these Macs, as Linux names it.
pub(crate) const DISK: &str = "/dev/nvme0n1";
/// Where Linux finds the extra files.
pub(crate) const EXTRAS: &str = "/boot/efi/asahi/extras";
pub(crate) const CONFIG_FILE: &str = "tuxsculpt.json";
pub(crate) const PROGRAM_FILE: &str = "tuxsculpt";

/// Where <https://alx.sh>, Asahi's own way to start the installer, gets everything.
const INSTALLER: &str = "https://cdn.asahilinux.org/installer";
const SYSTEMS: &str =
    "https://github.com/AsahiLinux/asahi-installer-data/raw/prod/data/installer_data.json";
const SYSTEMS_FILE: &str = "installer_data.json";
/// What its script tells the installer.
const ENVIRONMENT: [(&str, &str); 7] = [
    ("INSTALLER_BASE", INSTALLER),
    ("INSTALLER_DATA", SYSTEMS),
    ("INSTALLER_DATA_ALT", "https://alx.sh/installer_data.json"),
    ("REPO_BASE", "https://cdn.asahilinux.org"),
    ("REPORT", "https://stats.asahilinux.org/report"),
    ("REPORT_TAG", "alx-prod"),
    ("LC_ALL", "en_US.UTF-8"),
];

/// What the new system gets.
pub(crate) struct Handover {
    /// The config, as JSON.
    pub(crate) config: String,
    /// `tuxsculpt` for Linux on this Mac.
    pub(crate) program: Vec<u8>,
}

/// Returns this Mac's hardware as Linux would see it.
pub(crate) fn this_mac() -> Result<Hardware, Diagnostic> {
    let ask = |program: &str, args: &[&str]| {
        output(program, args).map_err(|reason| {
            let message = format!("Couldn't find out which Mac this is. {reason}");
            Diagnostic::general("hardware_unknown", message)
        })
    };
    let processor = ask("sysctl", &["-n", "machdep.cpu.brand_string"])?;
    if !processor.starts_with("Apple") {
        let message = "This Mac has an Intel processor, so Asahi's installer doesn't work on it.";
        return Err(Diagnostic::general("wrong_mac", message.to_owned())
            .fix("Start it from tuxsculpt's live ISO, and use \"tuxsculpt apply\"."));
    }
    let memory = ask("sysctl", &["-n", "hw.memsize"])?;
    let disk = ask("diskutil", &["info", "disk0"])?;
    macos::apple_silicon(processor.trim(), &memory, &disk, DISK).ok_or_else(|| {
        let message = "Couldn't find out how large this Mac's disk is.".to_owned();
        Diagnostic::general("hardware_unknown", message)
    })
}

/// Fills in the disk, which is the same on all of these Macs. Fails when the config is for another disk.
pub(crate) fn for_this_mac(mut config: Config) -> Result<Config, Diagnostic> {
    let disk = config.disk.get_or_insert_default();
    let target = disk.target.as_ref().map(DiskTarget::as_str);
    if target.is_some_and(|target| target != DISK) {
        let message = "Asahi's installer only installs on this Mac's own disk.".to_owned();
        return Err(Diagnostic::error("wrong_target", "disk.target", message)
            .fix(format!("Set it to \"{DISK}\", or remove it.")));
    }
    disk.target = Some(DISK.to_owned().try_into().map_err(|_| {
        Diagnostic::error(
            "wrong_target",
            "disk.target",
            format!("{DISK} isn't a disk."),
        )
    })?);
    Ok(config)
}

/// Reads the program to put on the new system.
pub(crate) fn read_program(path: &Path) -> Result<Vec<u8>, Diagnostic> {
    let name = path.display().to_string();
    let bytes = fs::read(path).map_err(|error| {
        let message = format!("Couldn't read {name}: {error}.");
        Diagnostic::general("wrong_program", message)
    })?;
    check_program(bytes, &name)
}

/// Downloads the program to put on the new system.
pub(crate) fn download_program() -> Result<Vec<u8>, Diagnostic> {
    let bytes = Release::this_one("--linux-program").linux_arm_program()?;
    check_program(bytes, "The downloaded tuxsculpt")
}

/// Returns a program if it can run on the new system. `name` is what to call it.
fn check_program(bytes: Vec<u8>, name: &str) -> Result<Vec<u8>, Diagnostic> {
    /// ELF's number for 64-bit ARM.
    const ARM: [u8; 2] = [183, 0];
    if bytes.starts_with(b"\x7fELF") && bytes.get(18..20) == Some(&ARM[..]) {
        return Ok(bytes);
    }
    let message = format!("{name} isn't a program for Linux on ARM.");
    Err(Diagnostic::general("wrong_program", message)
        .fix("Use \"--linux-program\" with the \"aarch64\" version of tuxsculpt for Linux."))
}

/// Downloads Asahi's installer and runs it in this terminal, where it asks its own questions.
pub(crate) fn install(handover: Handover) -> Result<(), Diagnostic> {
    let folder = tempfile::tempdir().map_err(|error| {
        let message = format!("Couldn't create a temporary folder: {error}.");
        Diagnostic::general("folder_not_usable", message)
    })?;
    let folder = folder.path();
    let version = download(&format!("{INSTALLER}/latest"), &folder.join("latest"))
        .and_then(|file| read(&file))?;
    let version = version.trim();
    // It becomes a part of an address and a file name.
    let is_plain = |char: char| char.is_ascii_alphanumeric() || ".-_".contains(char);
    if version.is_empty() || !version.chars().all(is_plain) {
        return Err(changed("its version has an unknown format"));
    }
    let archive = format!("installer-{version}.tar.gz");
    let archive = download(&format!("{INSTALLER}/{archive}"), &folder.join(&archive))?;
    let systems = download(SYSTEMS, &folder.join(SYSTEMS_FILE))?;
    let unpack: [&OsStr; 4] = [
        "-xzf".as_ref(),
        archive.as_ref(),
        "-C".as_ref(),
        folder.as_ref(),
    ];
    output("tar", &unpack).map_err(|reason| {
        Diagnostic::general(
            "download_failed",
            format!("Couldn't unpack Asahi's installer. {reason}"),
        )
        .fix("Try again.")
    })?;

    let files = vec![
        (CONFIG_FILE, handover.config.into_bytes()),
        (PROGRAM_FILE, handover.program),
    ];
    let server = Server::start(files).map_err(|error| {
        let message = format!("Couldn't offer the config to Asahi's installer: {error}.");
        Diagnostic::general("folder_not_usable", message)
    })?;
    let offered = serde_json::from_str(&read(&systems)?).ok();
    let offered = offered.and_then(|data| with_extras(data, server.addresses()));
    let Some(offered) = offered else {
        return Err(changed("it doesn't offer the smallest Fedora anymore"));
    };
    fs::write(&systems, offered.to_string()).map_err(|error| {
        let message = format!("Couldn't write {}: {error}.", systems.display());
        Diagnostic::general("folder_not_usable", message)
    })?;

    let status = Command::new("caffeinate")
        .args(["-dis", "sudo", "-E", "./install.sh"])
        .current_dir(folder)
        .envs(ENVIRONMENT)
        // A proxy can't reach the extra files, which are the only ones without HTTPS.
        .env_remove("http_proxy")
        .env_remove("HTTP_PROXY")
        // Results go to standard output, and what it says isn't one.
        .stdout(std::io::stderr())
        .status();
    let reason = match status {
        Ok(status) if status.success() => return Ok(()),
        Ok(status) => status.to_string(),
        Err(error) => error.to_string(),
    };
    let message = format!("Asahi's installer stopped before it finished ({reason}).");
    Err(Diagnostic::general("asahi_failed", message)
        .fix("Read what it said last. Then run this again: the installer can repair or remove what it started."))
}

/// Returns Asahi's list with only the smallest Fedora, which also gets the files at `addresses`.
fn with_extras(mut data: Value, addresses: &[String]) -> Option<Value> {
    let systems = data.get_mut("os_list")?.as_array_mut()?;
    systems.retain(|system| {
        let name = system["name"].as_str().unwrap_or_default();
        name.starts_with("Fedora") && name.ends_with("Minimal")
    });
    let [system] = systems.as_mut_slice() else {
        return None;
    };
    let mut extras = system["extras"].as_array().cloned().unwrap_or_default();
    extras.extend(addresses.iter().cloned().map(Value::from));
    system["extras"] = Value::from(extras);
    Some(data)
}

fn changed(what: &str) -> Diagnostic {
    let message = format!("This version of tuxsculpt can't use Asahi's current installer: {what}.");
    Diagnostic::general("asahi_changed", message).fix("Update tuxsculpt.")
}

/// Downloads a file with macOS's own program, which knows the network settings.
fn download(address: &str, file: &Path) -> Result<PathBuf, Diagnostic> {
    let options = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        // Waits twice as long after each failure.
        "--retry",
        "5",
        "--output",
    ];
    let args = options.iter().map(OsStr::new);
    let args: Vec<_> = args.chain([file.as_ref(), address.as_ref()]).collect();
    output("curl", &args).map_err(|reason| {
        let message = format!("Couldn't download {address}. {reason}");
        Diagnostic::general("download_failed", message)
            .fix("Check the internet connection, then try again.")
    })?;
    Ok(file.to_owned())
}

fn read(file: &Path) -> Result<String, Diagnostic> {
    fs::read_to_string(file).map_err(|error| {
        let message = format!("Couldn't read {}: {error}.", file.display());
        Diagnostic::general("download_failed", message).fix("Try again.")
    })
}

/// Runs a program and returns what it prints, or why it failed.
fn output(program: &str, args: &[impl AsRef<OsStr>]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Couldn't run {program}: {error}."))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!("{program} said: {}", said.trim()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extras_that_the_system_already_has_are_kept() {
        let minimal = "Fedora Asahi Remix 46 Minimal";
        let list = |systems: Value| json!({ "os_list": systems, "other": 1 });
        let data = list(json!([
            { "name": "Fedora Asahi Remix 46 Server" },
            { "name": minimal, "extras": ["https://example.com/a.rpm"] },
        ]));
        let expected = list(json!([
            { "name": minimal, "extras": ["https://example.com/a.rpm", "http://x/b"] },
        ]));
        assert_eq!(
            with_extras(data, &["http://x/b".to_owned()]),
            Some(expected)
        );
        // Without knowing which one is meant, none is.
        let two = list(json!([{ "name": minimal }, { "name": "Fedora 47 Minimal" }]));
        assert_eq!(with_extras(two, &[]), None);
        assert_eq!(with_extras(json!([]), &[]), None);
    }
}
