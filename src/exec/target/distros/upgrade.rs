//! Upgrades the running system to another release of its distro, with the distro's own tools.

use std::{fs, path::Path};

use super::{alpine, apt, fedora, gentoo};
use crate::{
    config::system::DistroName,
    exec::{
        Failure,
        target::{chroot::Chroot, system},
    },
    resolve::Resolved,
};

/// Installs the updates of every package.
pub(in crate::exec) fn update(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    match distro {
        DistroName::Arch => system::install_packages(chroot, &[]),
        DistroName::Debian | DistroName::Ubuntu => apt::update(chroot),
        DistroName::Fedora => fedora::update(chroot),
        DistroName::Alpine => alpine::update(chroot),
        DistroName::Gentoo => gentoo::update(chroot),
    }
}

/// Points the distro's own repos at the release in `resolved`. dnf does it by itself.
pub(in crate::exec) fn write_repos(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    match resolved.target.distro {
        DistroName::Debian | DistroName::Ubuntu => apt::write_sources(chroot, resolved),
        DistroName::Alpine => alpine::write_repos(chroot, resolved),
        DistroName::Arch | DistroName::Fedora | DistroName::Gentoo => Ok(()),
    }
}

/// Gets the upgrade ready as far as the distro can without installing any of it.
pub(in crate::exec) fn prepare(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let release = &resolved.target.release;
    match resolved.target.distro {
        DistroName::Arch | DistroName::Gentoo => Ok(()),
        DistroName::Debian => apt::download_upgrade(chroot),
        DistroName::Ubuntu => apt::prepare_ubuntu_upgrade(chroot, release),
        DistroName::Fedora => fedora::download_upgrade(chroot, release),
        DistroName::Alpine => alpine::check_upgrade(chroot),
    }
}

/// Installs the upgrade. Fedora only does it during the next restart.
pub(in crate::exec) fn install(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    match distro {
        DistroName::Arch | DistroName::Gentoo => Ok(()),
        DistroName::Debian | DistroName::Ubuntu => apt::upgrade(chroot),
        DistroName::Fedora => fedora::upgrade_at_restart(chroot),
        DistroName::Alpine => alpine::upgrade(chroot),
    }
}

/// Returns whether the system in `root` says that it's `release`. Alpine adds a third number.
pub(in crate::exec) fn is_installed(root: &Path, release: &str) -> bool {
    let files = ["etc/os-release", "usr/lib/os-release"];
    let text = files
        .iter()
        .find_map(|file| fs::read_to_string(root.join(file)).ok());
    let text = text.unwrap_or_default();
    let version = text
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .map(|version| version.trim().trim_matches(['"', '\'']));
    version.is_some_and(|version| {
        version
            .strip_prefix(release)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    #[test]
    fn each_distro_uses_its_own_tool() {
        for (distro, release, prepares, installs) in [
            (
                "debian",
                "13",
                &["apt-get update", "--download-only"][..],
                &[
                    "dpkg",
                    "apt-get upgrade --yes",
                    "--without-new-pkgs",
                    "apt-get full-upgrade --yes",
                ][..],
            ),
            (
                "ubuntu",
                "26.04",
                &[
                    "ubuntu-release-upgrader-core",
                    "/etc/update-manager/release-upgrades",
                    "do-release-upgrade --check-dist-upgrade-only",
                ],
                &["apt-get full-upgrade --yes"],
            ),
            (
                "fedora",
                "45",
                &["dnf system-upgrade download --assumeyes --releasever=45"],
                &["DNF_SYSTEM_UPGRADE_NO_REBOOT=1 dnf offline reboot --assumeyes"],
            ),
            (
                "alpine",
                "3.25",
                &["apk update", "apk upgrade --available --simulate"],
                &["apk add --upgrade -- apk-tools", "apk upgrade --available"],
            ),
        ] {
            let resolved = resolved(&json!({ "distro": { "name": distro, "release": release } }));
            let recorder = Recorder::default();
            let chroot = Chroot { runner: &recorder };
            prepare(chroot, &resolved).unwrap();
            for command in prepares {
                recorder.find(command);
            }
            let recorder = Recorder::default();
            let chroot = Chroot { runner: &recorder };
            install(chroot, resolved.target.distro).unwrap();
            for command in installs {
                recorder.find(command);
            }
        }
    }

    /// As in an install. Debian would otherwise turn on a mail server.
    #[test]
    fn an_upgrade_adds_no_recommended_packages() {
        let recorder = Recorder::default();
        let chroot = Chroot { runner: &recorder };
        update(chroot, DistroName::Debian).unwrap();
        install(chroot, DistroName::Debian).unwrap();
        let lines = recorder.lines();
        let mut upgrades = lines.iter().filter(|line| line.contains("upgrade --yes"));
        assert!(
            upgrades.all(|line| line.contains("--no-install-recommends")),
            "{lines:#?}"
        );
    }

    #[test]
    fn ubuntu_only_goes_to_a_release_with_short_support_when_asked() {
        for (release, prompt) in [("26.04", "Prompt=lts\n"), ("26.10", "Prompt=normal\n")] {
            let recorder = Recorder::default();
            apt::prepare_ubuntu_upgrade(Chroot { runner: &recorder }, release).unwrap();
            assert!(
                recorder.find("release-upgrades").has_input(prompt),
                "{release}"
            );
        }
    }

    #[test]
    fn the_installed_release_is_the_one_that_the_system_says() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("etc")).unwrap();
        assert!(!is_installed(root.path(), "13"));
        for (version, release, expected) in [
            ("\"13\"", "13", true),
            ("\"13\"", "1", false),
            ("3.25.1", "3.25", true),
            ("3.24.4", "3.25", false),
            ("45", "45", true),
        ] {
            let text = format!("NAME=x\nVERSION_ID={version}\n");
            fs::write(root.path().join("etc/os-release"), text).unwrap();
            assert_eq!(is_installed(root.path(), release), expected, "{version}");
        }
    }
}
