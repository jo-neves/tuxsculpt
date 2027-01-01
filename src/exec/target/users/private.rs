//! Home folders that only open with their user's password, through fscrypt.

use super::home_folder;
use crate::{
    config::system::DistroName,
    exec::{Failure, succeeded, target::chroot::Chroot},
};

const SETTINGS: &str = "/etc/fscrypt.conf";
/// Opens the home folder when its user signs in, and keeps its key in step with their password.
/// Debian's and Ubuntu's package sets this up by itself.
const ARCH_SIGN_IN: &str = r"set -eu
grep -q '^auth.*pam_fscrypt.so' /etc/pam.d/system-login ||
    sed -i '/^auth.*include.*system-auth/a auth optional pam_fscrypt.so' /etc/pam.d/system-login
grep -q '^session.*pam_fscrypt.so' /etc/pam.d/system-login ||
    sed -i '/^session.*include.*system-auth/a session [success=1 default=ignore] pam_succeed_if.so service = systemd-user quiet\nsession optional pam_fscrypt.so' /etc/pam.d/system-login
grep -q pam_fscrypt.so /etc/pam.d/passwd || echo 'password optional pam_fscrypt.so' >> /etc/pam.d/passwd
";

/// Encrypts the home folder of a new user, or opens it when an earlier run did.
pub(in crate::exec::target) fn encrypt(
    chroot: Chroot,
    user: &str,
    password: &str,
    distro: DistroName,
) -> Result<(), Failure> {
    let home = home_folder(user);
    let plain = format!("{home}.tuxsculpt-plain");
    // An earlier run that stopped halfway left the files there.
    let has_plain = succeeded(chroot.run("test", ["-d", &plain]))?;
    if succeeded(chroot.run("fscrypt", ["status", "--", &home]))? {
        open(chroot, user, password)?;
        return if has_plain {
            move_back(chroot, &plain, &home)
        } else {
            Ok(())
        };
    }
    if !succeeded(chroot.run("test", ["-e", SETTINGS]))? {
        chroot.run("fscrypt", ["setup", "--quiet"])?;
    }
    // A /home with its own partition has its own keys. It fails when that isn't one.
    succeeded(chroot.run("fscrypt", ["setup", "--quiet", "/home"]))?;
    if distro == DistroName::Arch {
        chroot.run("sh", ["-c", ARCH_SIGN_IN])?;
    }
    // Only an empty folder can be encrypted, and this one has a new user's first files.
    if !has_plain {
        chroot.run("mv", ["--no-target-directory", "--", &home, &plain])?;
    } else if succeeded(chroot.run("test", ["-d", &home]))? {
        let newer = format!("{home}/.");
        chroot.run("cp", ["--archive", "--", &newer, &plain])?;
        chroot.run("rm", ["--recursive", "--force", "--", &home])?;
    }
    let mode = [
        "--directory",
        "--mode",
        "0700",
        "--owner",
        user,
        "--group",
        user,
    ];
    chroot.run("install", mode.into_iter().chain(["--", &home]))?;
    let owner = format!("--user={user}");
    let args = [
        "encrypt",
        "--quiet",
        "--source=pam_passphrase",
        &owner,
        &home,
    ];
    chroot.run_with_input("fscrypt", args, format!("{password}\n"))?;
    move_back(chroot, &plain, &home)
}

/// Moves a user's first files to their encrypted folder.
fn move_back(chroot: Chroot, plain: &str, home: &str) -> Result<(), Failure> {
    let contents = format!("{plain}/.");
    chroot.run("cp", ["--archive", "--", &contents, home])?;
    chroot
        .run("rm", ["--recursive", "--force", "--", plain])
        .map(|_| ())
}

/// Opens the home folder, so that later steps can write to it after an interrupted install.
pub(in crate::exec::target) fn open(
    chroot: Chroot,
    user: &str,
    password: &str,
) -> Result<(), Failure> {
    let home = home_folder(user);
    let status = chroot.run("fscrypt", ["status", "--", &home])?;
    if status.contains("Unlocked: Yes") {
        return Ok(());
    }
    let owner = format!("--user={user}");
    let args = ["unlock", "--quiet", &owner, "--", &home];
    chroot
        .run_with_input("fscrypt", args, format!("{password}\n"))
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    #[test]
    fn a_new_home_is_encrypted_while_it_is_empty() {
        let runner = Recorder::default()
            .fail("fscrypt status")
            .fail("test -d")
            .fail("test -e /etc/fscrypt.conf");
        encrypt(
            Chroot { runner: &runner },
            "ana",
            "correct horse",
            DistroName::Arch,
        )
        .unwrap();
        let encrypt = runner.find("fscrypt encrypt");
        assert!(encrypt.has_input("correct horse\n"));
        let lines = runner.lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        assert!(at("mv --no-target") < at("fscrypt encrypt"));
        assert!(at("fscrypt encrypt") < at("cp --archive"));
        assert!(at("cp --archive") < at("rm --recursive"));
        assert!(!lines.concat().contains("correct horse"));
    }

    #[test]
    fn a_locked_home_is_opened_again() {
        let runner = Recorder::default()
            .answer("fscrypt status", "Unlocked: No\n")
            .fail("test -d");
        encrypt(
            Chroot { runner: &runner },
            "ana",
            "correct horse",
            DistroName::Debian,
        )
        .unwrap();
        runner.find("fscrypt unlock --quiet --user=ana -- /home/ana");
        assert!(!runner.lines().concat().contains("mv "));
    }

    #[test]
    fn an_interrupted_run_keeps_the_first_files() {
        let run = |runner: Recorder| {
            let chroot = Chroot { runner: &runner };
            encrypt(chroot, "ana", "correct horse", DistroName::Debian).unwrap();
            runner
        };
        let back = "cp --archive -- /home/ana.tuxsculpt-plain/. /home/ana";
        // It stopped after the folder was encrypted, and then before.
        run(Recorder::default().answer("fscrypt status", "Unlocked: Yes\n")).find(back);
        let before = run(Recorder::default().fail("fscrypt status"));
        assert!(!before.lines().concat().contains("mv "));
        before.find("cp --archive -- /home/ana/. /home/ana.tuxsculpt-plain");
        before.find("fscrypt encrypt");
        before.find(back);
    }
}
