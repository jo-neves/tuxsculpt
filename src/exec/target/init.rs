//! Turning services on and off, the way each init system does it. The rest of the installer only
//! names services.

use std::collections::BTreeSet;

use super::chroot::Chroot;
use crate::{
    config::system::{DistroName, Init},
    exec::{Failure, succeeded},
};

/// One init system's way of choosing the services that start with the computer.
pub(in crate::exec) trait InitBackend {
    /// Starts services with the computer. Fails when one doesn't exist.
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure>;

    /// Stops starting services with the computer. Services that are already off stay off, and
    /// one that doesn't exist is a failure.
    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure>;

    /// Returns the services that start with the computer.
    fn enabled(&self, chroot: Chroot) -> Result<BTreeSet<String>, Failure>;
}

/// Returns whether `service` is one of the `enabled` ones. systemd's have the kind in their name.
pub(in crate::exec) fn is_enabled(enabled: &BTreeSet<String>, service: &str) -> bool {
    enabled.contains(service) || enabled.contains(&format!("{service}.service"))
}

/// Returns the services in an output with 1 on each line, before `end`.
fn listed(output: &str, end: char) -> BTreeSet<String> {
    let names = output.lines().filter_map(|line| line.split(end).next());
    let names = names.map(str::trim).filter(|name| !name.is_empty());
    names.map(str::to_owned).collect()
}

/// Returns the services in any of `OpenRC`'s runlevels.
fn in_runlevels(chroot: Chroot) -> Result<BTreeSet<String>, Failure> {
    let output = chroot.run("rc-update", ["show"])?;
    Ok(listed(&output, '|'))
}

/// Returns the backend of `init` on `distro`. The others are refused before the first step, so the
/// error here only guards that check.
pub(in crate::exec) fn backend(
    distro: DistroName,
    init: Init,
) -> Result<&'static dyn InitBackend, Failure> {
    match (distro, init) {
        (_, Init::Systemd) => Ok(&Systemd),
        (DistroName::Alpine | DistroName::Gentoo, Init::Openrc) => Ok(&Openrc),
        (DistroName::Debian, Init::Openrc) => Ok(&InitScripts),
        (DistroName::Debian, Init::Runit) => Ok(&Runit),
        // Another init changes the plan, so the install can't be continued with `--resume`.
        _ => Err(Failure::in_config(
            "not_supported_yet",
            format!("This init system can't be installed on {distro} yet."),
        )),
    }
}

/// Turns on `services`, which only systemd has. Under another init the config asks for something
/// that can't be set up, rather than for a `systemctl` call that fails in the new system.
pub(in crate::exec) fn enable_systemd_only(
    chroot: Chroot,
    init: Init,
    services: &[&str],
) -> Result<(), Failure> {
    if init != Init::Systemd {
        return Err(Failure::in_config(
            "not_supported_yet",
            format!("{} only works with systemd so far.", services.join(", ")),
        ));
    }
    Systemd.enable(chroot, services)
}

/// Turns services on and off with `systemctl`.
pub(in crate::exec) struct Systemd;

impl InitBackend for Systemd {
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        let args = ["enable", "--"].into_iter().chain(services.iter().copied());
        chroot.run("systemctl", args).map(|_| ())
    }

    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        let args = ["disable", "--"]
            .into_iter()
            .chain(services.iter().copied());
        chroot.run("systemctl", args).map(|_| ())
    }

    fn enabled(&self, chroot: Chroot) -> Result<BTreeSet<String>, Failure> {
        let list = [
            "list-unit-files",
            "--state=enabled",
            "--no-legend",
            "--plain",
        ];
        Ok(listed(&chroot.run("systemctl", list)?, ' '))
    }
}

/// Turns services on and off with `rc-update`, in the runlevel where each one belongs.
pub(in crate::exec) struct Openrc;

/// The runlevel of services that start once the system is up.
const DEFAULT_RUNLEVEL: &str = "default";
/// Alpine's own service for wired connections, which it starts together with the system.
const WIRED: &str = "networking";

impl Openrc {
    /// Starts services in a runlevel other than the default one, such as those that the rest of the
    /// system needs. Fails when one doesn't exist.
    pub(super) fn enable_in(
        chroot: Chroot,
        runlevel: &str,
        services: &[&str],
    ) -> Result<(), Failure> {
        for service in services {
            chroot.run("rc-update", ["add", service, runlevel])?;
        }
        Ok(())
    }
}

impl InitBackend for Openrc {
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        services.iter().try_for_each(|&service| {
            let runlevel = if service == WIRED {
                "boot"
            } else {
                DEFAULT_RUNLEVEL
            };
            Self::enable_in(chroot, runlevel, &[service])
        })
    }

    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        // `rc-update --all del` fails even when it removed the service, so each runlevel that
        // has it is named.
        let enabled = chroot.run("rc-update", ["show", "--all"])?;
        for service in services {
            chroot.run("rc-service", ["--exists", service])?;
            for runlevel in runlevels_of(&enabled, service) {
                chroot.run("rc-update", ["del", service, runlevel])?;
            }
        }
        Ok(())
    }

    fn enabled(&self, chroot: Chroot) -> Result<BTreeSet<String>, Failure> {
        in_runlevels(chroot)
    }
}

/// Turns Debian's init scripts on and off. Its tool keeps `OpenRC`'s runlevels in step, and fails
/// for a service without a script.
pub(in crate::exec) struct InitScripts;

impl InitScripts {
    fn update(chroot: Chroot, services: &[&str], action: &str) -> Result<(), Failure> {
        for service in services {
            chroot.run("update-rc.d", [service, action])?;
        }
        Ok(())
    }
}

impl InitBackend for InitScripts {
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        Self::update(chroot, services, "enable")
    }

    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        Self::update(chroot, services, "disable")
    }

    fn enabled(&self, chroot: Chroot) -> Result<BTreeSet<String>, Failure> {
        in_runlevels(chroot)
    }
}

/// Turns services on and off for Debian's runit. It has its own version of a few services, and
/// starts the init scripts of the others. When it has its own, it ignores the script.
pub(in crate::exec) struct Runit;

impl Runit {
    /// Returns the folder of runit's own version of a service, if it has one.
    fn own_service(chroot: Chroot, service: &str) -> Result<Option<String>, Failure> {
        let folder = format!("/etc/sv/{service}");
        let exists = succeeded(chroot.run("test", ["-d", &folder]))?;
        Ok(exists.then_some(folder))
    }

    /// Starts a service that runit has itself.
    pub(super) fn add(chroot: Chroot, folder: &str) -> Result<(), Failure> {
        chroot.run("update-service", ["--add", folder]).map(|_| ())
    }

    /// Turns off a service that runit has itself.
    pub(super) fn remove(chroot: Chroot, service: &str) -> Result<(), Failure> {
        // Removing one that's already off fails.
        let link = format!("/etc/service/{service}");
        if !succeeded(chroot.run("test", ["-L", &link]))? {
            return Ok(());
        }
        let folder = format!("/etc/sv/{service}");
        chroot
            .run("update-service", ["--remove", &folder])
            .map(|_| ())
    }
}

impl InitBackend for Runit {
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        for service in services {
            match Self::own_service(chroot, service)? {
                Some(folder) => Self::add(chroot, &folder)?,
                None => InitScripts.enable(chroot, &[service])?,
            }
        }
        Ok(())
    }

    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure> {
        for service in services {
            if Self::own_service(chroot, service)?.is_some() {
                Self::remove(chroot, service)?;
                // Some of its own, such as those of the consoles, have no init script.
                let script = format!("/etc/init.d/{service}");
                if !succeeded(chroot.run("test", ["-e", &script]))? {
                    continue;
                }
            }
            InitScripts.disable(chroot, &[service])?;
        }
        Ok(())
    }

    fn enabled(&self, chroot: Chroot) -> Result<BTreeSet<String>, Failure> {
        // The scripts that start in runlevel 2 are links such as `S01cron`.
        let list = "ls /etc/service; ls /etc/rc2.d | sed -n 's/^S[0-9][0-9]//p'";
        Ok(listed(&chroot.run("sh", ["-c", list])?, ' '))
    }
}

/// Returns the runlevels that `service` is in, from the output of `rc-update show --all`.
fn runlevels_of<'a>(enabled: &'a str, service: &str) -> Vec<&'a str> {
    let line = enabled.lines().find_map(|line| {
        let (name, runlevels) = line.split_once('|')?;
        (name.trim() == service).then_some(runlevels)
    });
    line.map_or_else(Vec::new, |runlevels| runlevels.split_whitespace().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    fn chroot(runner: &Recorder) -> Chroot<'_> {
        Chroot { runner }
    }

    #[test]
    fn systemd_turns_services_on_and_off_with_systemctl() {
        let runner = Recorder::default();
        let systemd = backend(DistroName::Arch, Init::Systemd).unwrap();
        systemd.enable(chroot(&runner), &["sshd", "cups"]).unwrap();
        systemd.disable(chroot(&runner), &["bluetooth"]).unwrap();
        runner.find("systemctl enable -- sshd cups");
        runner.find("systemctl disable -- bluetooth");
    }

    #[test]
    fn openrc_starts_services_once_the_system_is_up() {
        let runner = Recorder::default();
        let openrc = backend(DistroName::Alpine, Init::Openrc).unwrap();
        openrc
            .enable(chroot(&runner), &["sshd", "chronyd"])
            .unwrap();
        runner.find("rc-update add sshd default");
        runner.find("rc-update add chronyd default");
    }

    #[test]
    fn openrc_connects_before_the_services_that_need_it() {
        let runner = Recorder::default();
        let openrc = backend(DistroName::Alpine, Init::Openrc).unwrap();
        openrc
            .enable(chroot(&runner), &["networking", "sshd"])
            .unwrap();
        runner.find("rc-update add networking boot");
        runner.find("rc-update add sshd default");
    }

    #[test]
    fn openrc_removes_a_service_from_each_of_its_runlevels() {
        let shown = "            chronyd | boot default\n               sshd | default\n";
        let runner = Recorder::default().answer("rc-update show", shown);
        let openrc = backend(DistroName::Alpine, Init::Openrc).unwrap();
        openrc.disable(chroot(&runner), &["chronyd"]).unwrap();
        runner.find("rc-update del chronyd boot");
        runner.find("rc-update del chronyd default");
        assert!(!runner.lines().iter().any(|line| line.contains("del sshd")));
    }

    #[test]
    fn openrc_leaves_a_service_that_is_already_off() {
        let runner = Recorder::default().answer("rc-update show", "  sshd | default\n");
        let openrc = backend(DistroName::Alpine, Init::Openrc).unwrap();
        openrc.disable(chroot(&runner), &["chronyd"]).unwrap();
        runner.find("rc-service --exists chronyd");
        assert!(!runner.lines().iter().any(|line| line.contains(" del ")));
    }

    #[test]
    fn openrc_fails_to_turn_off_a_service_that_does_not_exist() {
        let runner = Recorder::default().fail("rc-service --exists nosuch");
        let openrc = backend(DistroName::Alpine, Init::Openrc).unwrap();
        assert!(openrc.disable(chroot(&runner), &["nosuch"]).is_err());
    }

    #[test]
    fn a_name_is_not_matched_by_its_prefix() {
        assert_eq!(
            runlevels_of("  sshd-keygen | boot\n", "sshd"),
            Vec::<&str>::new()
        );
        assert_eq!(runlevels_of("  sshd | boot\n", "sshd"), vec!["boot"]);
    }

    #[test]
    fn a_systemd_only_service_is_refused_under_another_init() {
        let runner = Recorder::default();
        assert!(enable_systemd_only(chroot(&runner), Init::Openrc, &["systemd-resolved"]).is_err());
        assert_eq!(runner.lines(), Vec::<String>::new());
        enable_systemd_only(chroot(&runner), Init::Systemd, &["systemd-resolved"]).unwrap();
        runner.find("systemctl enable -- systemd-resolved");
    }

    #[test]
    fn debian_turns_init_scripts_on_and_off_with_its_own_tool() {
        for init in [Init::Openrc, Init::Runit] {
            // Only runit has services of its own, and these aren't among them.
            let runner = Recorder::default().fail("test -d /etc/sv/");
            let scripts = backend(DistroName::Debian, init).unwrap();
            scripts.enable(chroot(&runner), &["ssh", "cron"]).unwrap();
            scripts.disable(chroot(&runner), &["cups"]).unwrap();
            runner.find("update-rc.d ssh enable");
            runner.find("update-rc.d cron enable");
            runner.find("update-rc.d cups disable");
            let lines = runner.lines().join("\n");
            assert!(!lines.contains("rc-update"), "{init:?}: {lines}");
        }
    }

    #[test]
    fn debian_fails_when_a_service_has_no_init_script() {
        let runner = Recorder::default()
            .fail("test -d /etc/sv/nosuch")
            .fail("update-rc.d nosuch");
        let scripts = backend(DistroName::Debian, Init::Runit).unwrap();
        assert!(scripts.enable(chroot(&runner), &["nosuch"]).is_err());
        assert!(scripts.disable(chroot(&runner), &["nosuch"]).is_err());
    }

    #[test]
    fn runit_turns_on_its_own_service_instead_of_the_init_script() {
        // runit never starts the init script of a service that it has itself.
        let runner = Recorder::default();
        let runit = backend(DistroName::Debian, Init::Runit).unwrap();
        runit.enable(chroot(&runner), &["ssh"]).unwrap();
        runner.find("update-service --add /etc/sv/ssh");
        assert!(!runner.lines().concat().contains("update-rc.d"));
    }

    #[test]
    fn runit_turns_off_both_its_own_service_and_the_init_script() {
        let runner = Recorder::default();
        let runit = backend(DistroName::Debian, Init::Runit).unwrap();
        runit.disable(chroot(&runner), &["ssh"]).unwrap();
        runner.find("update-service --remove /etc/sv/ssh");
        runner.find("update-rc.d ssh disable");
    }

    #[test]
    fn runit_turns_off_its_own_service_without_an_init_script() {
        let runner = Recorder::default().fail("test -e /etc/init.d/getty-tty6");
        let runit = backend(DistroName::Debian, Init::Runit).unwrap();
        runit.disable(chroot(&runner), &["getty-tty6"]).unwrap();
        runner.find("update-service --remove /etc/sv/getty-tty6");
        // It fails for a service without a script.
        assert!(!runner.lines().concat().contains("update-rc.d"));
    }

    #[test]
    fn runit_leaves_a_service_that_is_already_off() {
        let runner = Recorder::default().fail("test -L /etc/service/ssh");
        let runit = backend(DistroName::Debian, Init::Runit).unwrap();
        runit.disable(chroot(&runner), &["ssh"]).unwrap();
        assert!(!runner.lines().concat().contains("--remove"));
    }

    #[test]
    fn other_inits_are_not_supported_yet() {
        for (distro, init) in [
            (DistroName::Alpine, Init::Runit),
            (DistroName::Alpine, Init::S6),
            (DistroName::Arch, Init::Openrc),
            (DistroName::Arch, Init::Dinit),
            (DistroName::Debian, Init::S6),
        ] {
            assert!(backend(distro, init).is_err(), "{distro} {init:?}");
        }
    }

    #[test]
    fn each_init_system_lists_what_is_on() {
        let lists: [(&dyn InitBackend, &str); 3] = [
            (
                &Systemd,
                "sshd.service enabled disabled\ncups.socket enabled -\n",
            ),
            (
                &Openrc,
                "            sshd | default\n     cups.socket | boot default\n",
            ),
            (&Runit, "sshd\ncups.socket\n"),
        ];
        for (backend, output) in lists {
            let runner = Recorder::default().answer("", output);
            let enabled = backend.enabled(Chroot { runner: &runner }).unwrap();
            assert_eq!(enabled.len(), 2);
            assert!(is_enabled(&enabled, "sshd") && is_enabled(&enabled, "cups.socket"));
            assert!(!is_enabled(&enabled, "cups"));
        }
    }
}
