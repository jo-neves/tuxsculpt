//! Snap and Homebrew, which don't work the way the distros' own package managers do.

use crate::{
    config::system::DistroName,
    exec::{
        Failure,
        command::run_with_retries,
        succeeded,
        target::{chroot::Chroot, users::home},
    },
    resolve::Resolved,
};

const SNAP_SCRIPT: &str = "/usr/local/lib/tuxsculpt/install-snaps";
const SNAP_SERVICE: &str = "tuxsculpt-snaps.service";
const SNAP_UNIT: &str = "\
# Written by tuxsculpt.
[Unit]
Description=Install apps from the Snap Store
Wants=network-online.target
After=network-online.target snapd.seeded.service

[Service]
Type=oneshot
ExecStart=/usr/local/lib/tuxsculpt/install-snaps
Restart=on-failure
RestartSec=30
RestartSteps=5
RestartMaxDelaySec=1h

[Install]
WantedBy=multi-user.target
";
const HOMEBREW: &str = "/home/linuxbrew/.linuxbrew";
const BREW: &str = "/home/linuxbrew/.linuxbrew/bin/brew";
/// Only for the user it belongs to, because that user can change what it runs.
const HOMEBREW_PATHS: &str = "\
# Written by tuxsculpt.
if [ -O /home/linuxbrew/.linuxbrew/bin/brew ]; then
    eval \"$(/home/linuxbrew/.linuxbrew/bin/brew shellenv)\"
fi
";

/// Returns whether commands run on a system that has started, instead of one that's being installed.
/// `arch-chroot` shares this computer's `/run`, so what systemd keeps there says nothing.
fn has_started(chroot: Chroot) -> Result<bool, Failure> {
    let is_chroot = succeeded(chroot.run("systemd-detect-virt", ["--quiet", "--chroot"]))?;
    Ok(!is_chroot)
}

/// Makes the folder that apps without a sandbox expect. Debian's and Ubuntu's package has it.
pub(super) fn link_snap_folder(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    if distro.uses_apt() {
        return Ok(());
    }
    let options = ["--symbolic", "--force", "--no-dereference", "--"];
    let args = options.into_iter().chain(["/var/lib/snapd/snap", "/snap"]);
    chroot.run("ln", args).map(|_| ())
}

/// Installs apps from the Snap Store now, or at the first start, because Snap only works on a system
/// that runs.
pub(in crate::exec::target) fn install_snaps(
    chroot: Chroot,
    distro: DistroName,
    names: &[String],
) -> Result<(), Failure> {
    link_snap_folder(chroot, distro)?;
    // Its package leaves that to the user on some distros.
    chroot.run("systemctl", ["enable", "--", "snapd.socket"])?;
    if !has_started(chroot)? {
        chroot.write(SNAP_SCRIPT, "0755", snap_script(names))?;
        chroot.write(
            &format!("/etc/systemd/system/{SNAP_SERVICE}"),
            "0644",
            SNAP_UNIT,
        )?;
        return chroot
            .run("systemctl", ["enable", "--", SNAP_SERVICE])
            .map(|_| ());
    }
    chroot.run("systemctl", ["start", "--", "snapd.socket"])?;
    run_with_retries(
        chroot.runner,
        &Chroot::command("snap", ["wait", "system", "seed.loaded"]),
    )?;
    for name in names {
        let is_there = succeeded(chroot.run("snap", ["list", name.as_str()]))?;
        // Some only work without a sandbox, and Snap refuses them unless it's told.
        if is_there || succeeded(chroot.run("snap", ["install", name.as_str()]))? {
            continue;
        }
        let command = Chroot::command("snap", ["install", "--classic", name]);
        run_with_retries(chroot.runner, &command)?;
    }
    Ok(())
}

fn snap_script(names: &[String]) -> String {
    let names: Vec<_> = names
        .iter()
        .map(|name| format!("'{}'", name.replace('\'', "'\\''")))
        .collect();
    format!(
        "#!/bin/sh\n# Written by tuxsculpt. Installs these apps at the first start, because Snap only works then.\n\
         set -e\n\
         snap wait system seed.loaded\n\
         for app in {}; do\n\
         \x20   # Some only work without a sandbox, and Snap refuses them unless it's told.\n\
         \x20   snap list \"$app\" || snap install \"$app\" || snap install --classic \"$app\"\n\
         done\n\
         systemctl disable {SNAP_SERVICE}\n",
        names.join(" ")
    )
}

/// Removes apps of the Snap Store.
pub(in crate::exec) fn remove_snaps(chroot: Chroot, names: &[String]) -> Result<(), Failure> {
    for name in names {
        if succeeded(chroot.run("snap", ["list", name.as_str()]))? {
            chroot.run("snap", ["remove", name.as_str()])?;
        }
    }
    Ok(())
}

/// Returns the user that Homebrew belongs to, or will belong to. It refuses to run as root.
fn homebrew_user(chroot: Chroot, resolved: &Resolved) -> Result<String, Failure> {
    if succeeded(chroot.run("test", ["-x", BREW]))? {
        let owner = chroot.run("stat", ["--format=%U", "--", BREW])?;
        return Ok(owner.trim().to_owned());
    }
    let admin = home::accounts(resolved).find(|account| account.admin == Some(true));
    let admin = admin.map(|account| account.name.as_str().to_owned());
    admin.ok_or_else(|| {
        // Validation asks for one.
        let message = "Homebrew needs a user who is an administrator.".to_owned();
        Failure::in_config("needs_user", message)
    })
}

fn run_as(chroot: Chroot, user: &str, program: &str, args: &[&str]) -> Result<(), Failure> {
    let home = home::Home { chroot, user }.path();
    let command = Chroot::command_as(user, &home, &home, program, args.iter().copied());
    run_with_retries(chroot.runner, &command).map(|_| ())
}

/// Runs Homebrew's installer as the first administrator. The folder is there already, so the
/// installer doesn't need root access.
pub(in crate::exec::target) fn install_homebrew(
    chroot: Chroot,
    resolved: &Resolved,
    url: &str,
) -> Result<(), Failure> {
    const INSTALL: &str = "set -e; script=\"$(curl --fail --silent --show-error --location --proto '=https' -- \"$1\")\"; exec bash -c \"$script\"";
    chroot.write(
        "/etc/profile.d/tuxsculpt-homebrew.sh",
        "0644",
        HOMEBREW_PATHS,
    )?;
    if succeeded(chroot.run("test", ["-x", BREW]))? {
        return Ok(());
    }
    let user = &homebrew_user(chroot, resolved)?;
    let folder = [
        "--directory",
        "--owner",
        user,
        "--group",
        user,
        "--mode",
        "0755",
        "--",
    ];
    let folders = ["/home/linuxbrew", HOMEBREW];
    chroot.run("install", folder.into_iter().chain(folders))?;
    run_as(
        chroot,
        user,
        "env",
        &["NONINTERACTIVE=1", "bash", "-c", INSTALL, "bash", url],
    )
}

/// Installs packages with Homebrew.
pub(in crate::exec::target) fn install_with_homebrew(
    chroot: Chroot,
    resolved: &Resolved,
    names: &[String],
) -> Result<(), Failure> {
    let names = names.iter().map(String::as_str);
    let args: Vec<_> = ["install", "--"].into_iter().chain(names).collect();
    run_as(chroot, &homebrew_user(chroot, resolved)?, BREW, &args)
}

/// Removes packages that Homebrew installed. Homebrew itself stays, like everything that tools for a
/// user keep in `/home`.
pub(in crate::exec) fn remove_from_homebrew(
    chroot: Chroot,
    resolved: &Resolved,
    names: &[String],
) -> Result<(), Failure> {
    if !succeeded(chroot.run("test", ["-x", BREW]))? {
        return Ok(());
    }
    let names = names.iter().map(String::as_str);
    let args: Vec<_> = ["uninstall", "--force", "--"]
        .into_iter()
        .chain(names)
        .collect();
    run_as(chroot, &homebrew_user(chroot, resolved)?, BREW, &args)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    const IS_CHROOT: &str = "systemd-detect-virt --quiet --chroot";

    #[test]
    fn a_new_system_installs_snaps_when_it_starts() {
        let runner = Recorder::default();
        let names = ["firefox".to_owned(), "it's".to_owned()];
        install_snaps(Chroot { runner: &runner }, DistroName::Ubuntu, &names).unwrap();
        assert!(
            runner
                .find(SNAP_SCRIPT)
                .has_input("for app in 'firefox' 'it'\\''s'; do\n")
        );
        runner.find("systemctl enable -- tuxsculpt-snaps.service");
        assert!(
            !runner
                .lines()
                .iter()
                .any(|line| line.contains(" snap install"))
        );
    }

    #[test]
    fn a_running_system_installs_snaps_now() {
        let runner = Recorder::default()
            .fail(IS_CHROOT)
            .fail("snap list")
            .fail("snap install code");
        install_snaps(
            Chroot { runner: &runner },
            DistroName::Fedora,
            &["code".to_owned()],
        )
        .unwrap();
        runner.find("ln --symbolic --force --no-dereference -- /var/lib/snapd/snap /snap");
        runner.find("snap install --classic code");
    }

    #[test]
    fn homebrew_belongs_to_an_administrator() {
        let resolved = resolved(&json!({ "package_management": { "homebrew": true } }));
        let runner = Recorder::default().fail("test -x");
        install_homebrew(
            Chroot { runner: &runner },
            &resolved,
            "https://example.com/install.sh",
        )
        .unwrap();
        runner.find("install --directory --owner ana --group ana --mode 0755 -- /home/linuxbrew /home/linuxbrew/.linuxbrew");
        let installer = runner.find("https://example.com/install.sh").to_string();
        assert!(installer.contains("runuser --user ana") && installer.contains("NONINTERACTIVE=1"));

        let there = Recorder::default();
        install_homebrew(
            Chroot { runner: &there },
            &resolved,
            "https://example.com/install.sh",
        )
        .unwrap();
        assert!(!there.lines().iter().any(|line| line.contains("install.sh")));
    }
}
