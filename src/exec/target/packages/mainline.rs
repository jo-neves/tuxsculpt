//! The unmodified kernels that Ubuntu builds for testing, each in the version that the config wants.

use std::{ffi::OsStr, fmt::Write as _, path::Path};

use crate::{
    config::system::DistroName,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        succeeded,
        target::{chroot::Chroot, distros::apt},
    },
    readiness::support::MAINLINE,
};

const FOLDER: &str = "/var/lib/tuxsculpt/mainline";
/// The key of Ubuntu's kernel team, whose fingerprint is
/// 60AA 7B6F 3043 4AE6 8E56 9963 E50C 6A09 17C6 22B0.
const KEY: &[u8] = include_bytes!("../../../../assets/kernel/ubuntu-mainline.gpg");

/// Returns the version in the names of the packages, which always has 3 numbers.
fn full(version: &str) -> String {
    match version.matches('.').count() {
        1 => format!("{version}.0"),
        _ => version.to_owned(),
    }
}

/// Returns the lines of the list of checksums for the packages to install, which are for every
/// computer. Packages of another version mean that the list is for something else.
fn wanted<'l>(list: &'l str, version: &str) -> Vec<&'l str> {
    let version = format!("-{}-", full(version));
    let lines = list.lines().filter(|line| {
        let Some((sum, name)) = line.split_once("  ") else {
            return false;
        };
        let is_sha256 = sum.len() == 64 && sum.bytes().all(|byte| byte.is_ascii_hexdigit());
        let is_package =
            Path::new(name).extension() == Some(OsStr::new("deb")) && !name.contains('/');
        is_sha256 && is_package && name.contains(&version) && !name.contains("lowlatency")
    });
    lines.collect()
}

fn download(chroot: Chroot, url: &str, name: &str) -> Result<(), Failure> {
    let file = format!("{TARGET}{FOLDER}/{name}");
    let args = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--output",
        &file,
        "--",
        url,
    ];
    // With this computer's curl, because the new system may not have one.
    run_with_retries(chroot.runner, &Cmd::new("curl", args)).map(|_| ())
}

/// Downloads the kernel, refuses it unless Ubuntu's kernel team signed it, and installs it. Other
/// versions go afterwards, because the boot menu starts the newest one.
pub(in crate::exec::target) fn install(chroot: Chroot, version: &str) -> Result<(), Failure> {
    chroot.run("mkdir", ["--parents", "--", FOLDER])?;
    let installed = install_from(chroot, version);
    // Also after a failure, because it's large.
    let removed = chroot.run("rm", ["--recursive", "--force", "--", FOLDER]);
    installed?;
    removed?;
    remove(chroot, DistroName::Ubuntu, Some(version))
}

fn install_from(chroot: Chroot, version: &str) -> Result<(), Failure> {
    let folder = format!("{MAINLINE}v{version}/amd64");
    for name in ["CHECKSUMS", "CHECKSUMS.gpg"] {
        download(chroot, &format!("{folder}/{name}"), name)?;
    }
    let (key, list) = (format!("{FOLDER}/key.gpg"), format!("{FOLDER}/CHECKSUMS"));
    chroot.write(&key, "0644", KEY)?;
    let signature = format!("{list}.gpg");
    let not_signed = || {
        let message =
            format!("Linux {version} isn't signed by Ubuntu's kernel team, so it wasn't used.");
        Failure::problem("wrong_signature", message)
    };
    if !succeeded(chroot.run("gpgv", ["--keyring", &key, "--", &signature, &list]))? {
        return Err(not_signed());
    }
    let list = chroot.run("cat", ["--", &list])?;
    let lines = wanted(&list, version);
    let names: Vec<_> = lines
        .iter()
        .filter_map(|line| line.split_once("  "))
        .map(|(_, name)| name)
        .collect();
    if !names.iter().any(|name| name.starts_with("linux-image-")) {
        let message = format!("Ubuntu didn't build Linux {version} for this processor.");
        return Err(Failure::in_config("kernel_not_downloaded", message));
    }
    for name in &names {
        download(chroot, &format!("{folder}/{name}"), name)?;
    }
    let mut sums = String::new();
    for (sum, name) in lines.iter().filter_map(|line| line.split_once("  ")) {
        // Writing to a string can't fail.
        let _ = writeln!(sums, "{sum}  {FOLDER}/{name}");
    }
    let check = Chroot::command("sha256sum", ["-c", "-"]).input(sums);
    if !succeeded(chroot.runner.run(&check))? {
        return Err(not_signed());
    }
    let files: Vec<_> = names
        .iter()
        .map(|name| format!("{FOLDER}/{name}"))
        .collect();
    apt::install_packages(chroot, &files)
}

/// Removes the kernels that [`install`] installed, except the one with the version `kept`.
pub(in crate::exec::target) fn remove(
    chroot: Chroot,
    distro: DistroName,
    kept: Option<&str>,
) -> Result<(), Failure> {
    if !distro.uses_apt() {
        return Ok(());
    }
    let all = chroot.run("dpkg-query", ["--show", "--showformat=${Package}\\n"])?;
    let kept = kept.map(|version| format!("-{}-", full(version)));
    let is_kept = |name: &str| kept.as_ref().is_some_and(|kept| name.contains(kept));
    let names: Vec<_> = all
        .lines()
        .filter(|name| is_mainline(name) && !is_kept(name))
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    // Otherwise the kernel that's running stays, and the boot menu may prefer it.
    let refuse = |answer: bool| {
        let answer = format!("linux-base linux-base/removing-running-kernel boolean {answer}\n");
        let command = Chroot::command("debconf-set-selections", [""; 0]).input(answer);
        chroot.runner.run(&command).map(|_| ())
    };
    refuse(false)?;
    let args = [
        "DEBIAN_FRONTEND=noninteractive",
        "apt-get",
        "purge",
        "--yes",
        "--",
    ];
    let purge = Chroot::command("env", args.into_iter().chain(names)).must_finish();
    let purged = chroot.runner.run(&purge);
    refuse(true)?;
    purged.map(|_| ())
}

/// Returns whether a package has a version such as `6.18.0-061800`, which Ubuntu's own kernels don't.
fn is_mainline(name: &str) -> bool {
    let is_kernel = ["linux-image-unsigned-", "linux-modules-", "linux-headers-"]
        .iter()
        .any(|start| name.starts_with(start));
    is_kernel
        && name
            .split('-')
            .any(|part| part.len() == 6 && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    const SUM: &str = "bd80b54b10ec9a90eeda23be6c52675be2932fb1a8c3dda63262dbacdebb5eb2";

    fn list() -> String {
        format!(
            "# Checksums-Sha1:\n300677630da186b7b8d68974c4c7fddd9bcfdf15  linux-image-unsigned-6.18.0-061800-generic_amd64.deb\n\
             # Checksums-Sha256:\n{SUM}  linux-image-unsigned-6.18.0-061800-generic_amd64.deb\n{SUM}  linux-headers-6.18.0-061800_all.deb\n"
        )
    }

    #[test]
    fn only_a_signed_kernel_is_installed() {
        let runner = Recorder::default().answer("cat -- ", &list());
        install(Chroot { runner: &runner }, "6.18").unwrap();
        runner.find(
            "https://kernel.ubuntu.com/mainline/v6.18/amd64/linux-headers-6.18.0-061800_all.deb",
        );
        assert!(
            runner
                .find("sha256sum")
                .has_input(&format!("{SUM}  {FOLDER}/linux-image"))
        );
        runner.find("apt-get");

        let runner = Recorder::default().answer("cat -- ", &list()).fail("gpgv");
        let Err(Failure::Problem(problem)) = install(Chroot { runner: &runner }, "6.18") else {
            panic!("it was installed");
        };
        assert_eq!(problem.code, "wrong_signature");
        assert!(!runner.lines().iter().any(|line| line.contains("apt-get")));
        runner.find(&format!("rm --recursive --force -- {FOLDER}"));
    }

    #[test]
    fn a_signed_list_of_another_version_is_refused() {
        let runner = Recorder::default().answer("cat -- ", &list());
        assert!(install(Chroot { runner: &runner }, "6.19.1").is_err());
        assert!(!runner.lines().iter().any(|line| line.contains("apt-get")));
    }

    #[test]
    fn only_the_wanted_version_stays() {
        let installed = "linux-image-unsigned-6.17.0-061700-generic\nlinux-image-unsigned-6.18.0-061800-generic\nlinux-generic\n";
        let removed = |kept| {
            let runner = Recorder::default().answer("dpkg-query", installed);
            remove(Chroot { runner: &runner }, DistroName::Ubuntu, kept).unwrap();
            runner.find("apt-get purge").to_string()
        };
        assert!(removed(Some("6.18")).ends_with("-- linux-image-unsigned-6.17.0-061700-generic"));
        assert!(removed(None).contains("6.18.0") && !removed(None).contains("linux-generic"));
    }

    #[test]
    fn ubuntus_own_kernels_stay() {
        assert!(is_mainline("linux-modules-6.18.0-061800-generic"));
        assert!(is_mainline("linux-headers-6.18.0-061800"));
        assert!(!is_mainline("linux-image-unsigned-7.0.0-48-generic"));
        assert!(!is_mainline("linux-generic"));
    }
}
