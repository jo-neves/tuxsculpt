//! Turning services on and off, the way each init system does it. The rest of the installer only
//! names services.

use super::system::Chroot;
use crate::{config::system::Init, exec::Failure};

/// One init system's way of choosing the services that start with the computer.
pub(in crate::exec) trait InitBackend {
    /// Starts services with the computer. Fails when one doesn't exist.
    fn enable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure>;

    /// Stops starting services with the computer. Services that are already off stay off, and
    /// one that doesn't exist is a failure.
    fn disable(&self, chroot: Chroot, services: &[&str]) -> Result<(), Failure>;
}

/// Returns the backend of `init`. The other inits are refused before the first step, so the error
/// here only guards that check.
pub(in crate::exec) fn backend(init: Init) -> Result<&'static dyn InitBackend, Failure> {
    match init {
        Init::Systemd => Ok(&Systemd),
        Init::Openrc => Ok(&Openrc),
        // Another init changes the plan, so the install can't be continued with `--resume`.
        Init::Runit | Init::S6 | Init::Dinit => Err(Failure::in_config(
            "not_supported_yet",
            "Only systemd and OpenRC can be installed so far.".to_owned(),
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
}

/// Turns services on and off with `rc-update`, in the default runlevel.
pub(in crate::exec) struct Openrc;

/// The runlevel of services that start once the system is up.
const DEFAULT_RUNLEVEL: &str = "default";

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
        Self::enable_in(chroot, DEFAULT_RUNLEVEL, services)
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
        let systemd = backend(Init::Systemd).unwrap();
        systemd.enable(chroot(&runner), &["sshd", "cups"]).unwrap();
        systemd.disable(chroot(&runner), &["bluetooth"]).unwrap();
        runner.find("systemctl enable -- sshd cups");
        runner.find("systemctl disable -- bluetooth");
    }

    #[test]
    fn openrc_starts_services_once_the_system_is_up() {
        let runner = Recorder::default();
        let openrc = backend(Init::Openrc).unwrap();
        openrc
            .enable(chroot(&runner), &["sshd", "chronyd"])
            .unwrap();
        runner.find("rc-update add sshd default");
        runner.find("rc-update add chronyd default");
    }

    #[test]
    fn openrc_removes_a_service_from_each_of_its_runlevels() {
        let shown = "            chronyd | boot default\n               sshd | default\n";
        let runner = Recorder::default().answer("rc-update show", shown);
        let openrc = backend(Init::Openrc).unwrap();
        openrc.disable(chroot(&runner), &["chronyd"]).unwrap();
        runner.find("rc-update del chronyd boot");
        runner.find("rc-update del chronyd default");
        assert!(!runner.lines().iter().any(|line| line.contains("del sshd")));
    }

    #[test]
    fn openrc_leaves_a_service_that_is_already_off() {
        let runner = Recorder::default().answer("rc-update show", "  sshd | default\n");
        let openrc = backend(Init::Openrc).unwrap();
        openrc.disable(chroot(&runner), &["chronyd"]).unwrap();
        runner.find("rc-service --exists chronyd");
        assert!(!runner.lines().iter().any(|line| line.contains(" del ")));
    }

    #[test]
    fn openrc_fails_to_turn_off_a_service_that_does_not_exist() {
        let runner = Recorder::default().fail("rc-service --exists nosuch");
        let openrc = backend(Init::Openrc).unwrap();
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
    fn other_inits_are_not_supported_yet() {
        for init in [Init::Runit, Init::S6, Init::Dinit] {
            assert!(backend(init).is_err(), "{init:?}");
        }
    }
}
