//! Installs to a second disk from Windows, inside WSL.

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Stdio},
};

use super::{handover::Handover, windows};
use crate::{
    config::{storage::Filesystem, system::KernelBase},
    detect::{self, Disk},
    diagnostic::Diagnostic,
    programs,
    resolve::Resolved,
};

/// The name of the toolbox in WSL. It's removed afterwards.
const NAME: &str = "tuxsculpt-toolbox";
/// The log of an install, in the toolbox.
const LOG: &str = "/run/tuxsculpt/tuxsculpt.log";
/// The release's file with the toolbox for WSL.
pub(crate) const ARCHIVE: &str = "toolbox-wsl.tar.gz";

/// Returns a command for WSL that answers in UTF-8. It uses UTF-16 otherwise.
fn wsl(args: &[&str]) -> Command {
    let mut command = Command::new("wsl.exe");
    command.args(args).env("WSL_UTF8", "1");
    command
}

fn run(args: &[&str]) -> Result<String, String> {
    programs::run(&mut wsl(args), "WSL", None)
}

fn failed(doing: &str, reason: &str) -> Diagnostic {
    Diagnostic::general("wsl_failed", format!("Couldn't {doing}. {reason}"))
}

/// Finds what keeps the install from running in WSL.
pub(super) fn problems(resolved: &Resolved, target: &Disk) -> Result<Vec<Diagnostic>, Diagnostic> {
    let restart = "Use \"--via reboot\" instead.";
    let mut found = Vec::new();
    let refuse = |message: &str| {
        Diagnostic::error("not_in_wsl", "disk.target", message.to_owned()).fix(restart)
    };
    // Not by a partition's GUID, because an MBR disk has none.
    if target.path == format!("/dev/PhysicalDrive{}", windows::system()?.disk) {
        found.push(refuse("WSL can't use the disk that Windows is on."));
    }
    if target.removable {
        found.push(refuse("WSL can't use USB disks and SD cards."));
    }
    if resolved.filesystem == Filesystem::Zfs {
        found.push(refuse("WSL has no ZFS."));
    }
    let kernel = resolved.compiled_kernel();
    if kernel.is_some_and(|kernel| kernel.base() == KernelBase::Localmodconfig) {
        // The devices there are Windows' virtual ones.
        found.push(refuse(
            "WSL can't see which drivers this computer uses, so \"localmodconfig\" doesn't work there.",
        ));
    }
    if run(&["--version"]).is_err() {
        // Only the version from the Store can attach disks on Windows 10 too, and has this option.
        let message = "This needs WSL, and it isn't installed or too old.".to_owned();
        found.push(Diagnostic::general("needs_wsl", message).fix(
            "Run \"wsl --install --no-distribution\", or \"wsl --update\" if you have it, and restart Windows. Or use \"--via reboot\" instead.",
        ));
    }
    Ok(found)
}

/// Runs the toolbox in `archive` with the handover. The disk goes back to Windows afterwards. Returns
/// the exit code of the install, which prints its results itself.
pub(crate) fn install(
    archive: &Path,
    target: &Disk,
    handover: &Handover,
    options: &[&str],
) -> Result<u8, Diagnostic> {
    let folder = tempfile::tempdir()
        .map_err(|error| failed("create a folder for WSL", &format!("{error}.")))?;
    let drive = target.path.replace("/dev/", r"\\.\");
    // Left by an install that was interrupted.
    let _ = run(&["--unregister", NAME]);
    let (folder, archive) = (
        folder.path().display().to_string(),
        archive.display().to_string(),
    );
    run(&["--import", NAME, &folder, &archive, "--version", "2"])
        .map_err(|reason| failed("add the toolbox to WSL", &reason))?;
    let result = run(&["--mount", &drive, "--bare"])
        .map_err(|reason| failed("give the disk to WSL", &reason))
        .and_then(|_| {
            let installed = in_toolbox(handover, options);
            if !matches!(installed, Ok(0)) {
                keep_log();
            }
            // The install is over, so this doesn't change its result.
            if let Err(error) = run(&["--unmount", &drive]) {
                eprintln!(
                    "Couldn't take the disk back from WSL: {error} Run \"wsl --unmount {drive}\", or restart Windows."
                );
            }
            installed
        });
    if let Err(error) = run(&["--unregister", NAME]) {
        tracing::warn!(error, "Couldn't remove the toolbox from WSL");
    }
    result
}

fn in_toolbox(handover: &Handover, options: &[&str]) -> Result<u8, Diagnostic> {
    let stopped = |error: std::io::Error| failed("run the toolbox in WSL", &format!("{error}."));
    let enter = [
        "--distribution",
        NAME,
        "--user",
        "root",
        "--cd",
        "/",
        "--exec",
    ];
    // It prepares the keys of the distros, and starts what names the disks.
    let start = ["/usr/local/lib/tuxsculpt/wsl", "continue", "--from", "-"];
    let mut child = wsl(&enter)
        .args(start)
        .args(options)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(stopped)?;
    if let Some(mut input) = child.stdin.take() {
        // Only through this pipe, so that no secret is in a file. A toolbox that stops before it reads
        // everything says why itself, and its exit code counts.
        if let Err(error) = input.write_all(handover.to_json().as_bytes()) {
            tracing::warn!(%error, "The toolbox didn't read everything");
        }
    }
    let status = child.wait().map_err(stopped)?;
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    code.ok_or_else(|| failed("run the toolbox in WSL", "It was stopped."))
}

/// Copies the log of a failed install, because it's removed with the toolbox.
fn keep_log() {
    let folder = super::folder();
    let path = folder.join("wsl-install.log");
    let read = [
        "--distribution",
        NAME,
        "--user",
        "root",
        "--exec",
        "cat",
        LOG,
    ];
    let kept = run(&read).and_then(|log| {
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(&path, log))
            .map_err(|error| error.to_string())
    });
    match kept {
        Ok(()) => eprintln!("The log is in {}.", path.display()),
        // It may have stopped before there was a log.
        Err(error) => tracing::warn!(error, "Couldn't copy the log from WSL"),
    }
}

/// Adds the new system on `disk` to the firmware's boot menu, after Windows.
pub(crate) fn add_to_boot_menu(disk: &str, name: &str) -> Result<(), Diagnostic> {
    let hardware = detect::detect().map_err(|reason| failed("find the new system", &reason))?;
    let esp = hardware.disk(disk).and_then(|disk| {
        let mut partitions = disk.partitions.iter();
        partitions.find(|partition| partition.filesystem.as_deref() == Some("vfat"))
    });
    let guid = esp
        .and_then(super::guid)
        .ok_or_else(|| failed("find the new system", "It has no EFI partition."))?;
    windows::add_system(guid, name)
}
