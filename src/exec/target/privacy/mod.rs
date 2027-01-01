//! Random names and addresses, and what's forgotten between sessions.

mod apps;
mod tor;

pub(super) use self::tor::firewall_rules;

use super::{
    chroot::Chroot,
    users::{self, home},
};
use crate::{
    catalog::Source,
    config::{
        hardware::NetworkManager,
        security::{AmnesicHome, SESSION_USER, TorLevel},
        system::DistroName,
    },
    exec::Failure,
    readiness::support::sources,
    resolve::Resolved,
};

const UNITS: &str = "/etc/systemd/system";
const HOSTNAME_SCRIPT: &str = include_str!("../../../../assets/privacy/hostname.sh");
const HOSTNAME_UNIT: &str = include_str!("../../../../assets/privacy/hostname.service");
const HOME_UNIT: &str = include_str!("../../../../assets/privacy/home.service");
const SESSION_UNIT: &str = include_str!("../../../../assets/privacy/session-user.service");
const FIREFOX_POLICIES: &str = include_str!("../../../../assets/privacy/firefox.json");
const FIREFOX_FOLDER: &str = "/etc/firefox/policies";
/// The only folder outside its sandbox that Firefox from Flathub reads them from.
const FIREFOX_FLATPAK_FOLDER: &str =
    "/var/lib/flatpak/extension/org.mozilla.firefox.systemconfig/x86_64/stable/policies";

/// Uses another address on each network, also while looking for wireless ones. The last 2 lines are
/// for IPv6, whose addresses and DHCP would otherwise use an ID that stays the same.
const NETWORKMANAGER_ADDRESSES: &str = "# Written by tuxsculpt.
[device-tuxsculpt]
wifi.scan-rand-mac-address=yes

[connection-tuxsculpt]
wifi.cloned-mac-address=random
ethernet.cloned-mac-address=random
connection.stable-id=${CONNECTION}/${BOOT}
ipv6.dhcp-duid=ll
";
/// Only the first file that matches an interface counts, so this repeats how systemd names it.
const NETWORKD_ADDRESSES: &str = "# Written by tuxsculpt.
[Match]
OriginalName=*
Kind=!*

[Link]
NamePolicy=keep kernel database onboard slot path
MACAddressPolicy=random
";
/// networkd would introduce itself with an ID made from `/etc/machine-id`, which never changes.
const NETWORKD_IDENTITY: &str = "# Written by tuxsculpt.
[DHCPv4]
ClientIdentifier=mac

[DHCPv6]
DUIDType=link-layer
";

/// Ends everything that the user started when they sign out, right away, so that nothing keeps
/// their files.
const SIGN_OUT: &str = "# Written by tuxsculpt.
[Login]
KillUserProcesses=yes
KillOnlyUsers=amnesic
UserStopDelaySec=0
";

/// Sets up everything under `privacy`.
pub(super) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let Some(privacy) = &resolved.config.privacy else {
        return Ok(());
    };
    tor::configure(chroot, resolved)?;
    if privacy.randomize_mac == Some(true) {
        randomize_addresses(chroot, resolved)?;
    }
    if privacy.randomize_hostname == Some(true) {
        randomize_hostname(chroot)?;
    }
    if let Some(amnesic) = &privacy.amnesic {
        if amnesic.volatile_journal == Some(true) {
            let settings = "# Written by tuxsculpt.\n[Journal]\nStorage=volatile\n";
            let path = "/etc/systemd/journald.conf.d/10-tuxsculpt.conf";
            chroot.write(path, "0644", settings)?;
        }
        match amnesic.home {
            Some(AmnesicHome::Tmpfs) => {
                chroot.write(
                    &format!("{UNITS}/tuxsculpt-home.service"),
                    "0644",
                    HOME_UNIT,
                )?;
                // Without it, files would be kept and nothing would say so.
                pull_in(chroot, "local-fs.target", "Requires", "tuxsculpt-home")?;
            }
            Some(AmnesicHome::SessionUser) => add_session_user(chroot, resolved.target.distro)?,
            None => {}
        }
    }
    // After the session user, who can use these apps too.
    apps::configure(chroot, resolved)?;
    if resolved.tor_level() != TorLevel::None {
        configure_firefox(chroot, resolved)?;
    }
    Ok(())
}

fn randomize_addresses(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let network = resolved.config.network.as_ref();
    let (path, settings) = match network.and_then(|network| network.manager) {
        Some(NetworkManager::SystemdNetworkd) => {
            let identity = "/etc/systemd/network/20-wired.network.d/tuxsculpt-mac.conf";
            chroot.write(identity, "0644", NETWORKD_IDENTITY)?;
            (
                "/etc/systemd/network/10-tuxsculpt-mac.link",
                NETWORKD_ADDRESSES,
            )
        }
        // The others are refused before the first step.
        _ => (
            "/etc/NetworkManager/conf.d/20-tuxsculpt-mac.conf",
            NETWORKMANAGER_ADDRESSES,
        ),
    };
    chroot.write(path, "0644", settings)
}

/// Gives the computer a new name each time it starts, before anything sends it to the network.
fn randomize_hostname(chroot: Chroot) -> Result<(), Failure> {
    let script = "/usr/local/bin/tuxsculpt-hostname";
    chroot.write(script, "0755", HOSTNAME_SCRIPT)?;
    let unit = format!("{UNITS}/tuxsculpt-hostname.service");
    chroot.write(&unit, "0644", HOSTNAME_UNIT)?;
    pull_in(chroot, "sysinit.target", "Wants", "tuxsculpt-hostname")
}

/// Makes a unit start a service. `systemctl enable` would leave a link behind when a change removes
/// the service, and this file is removed with it.
fn pull_in(chroot: Chroot, unit: &str, relation: &str, service: &str) -> Result<(), Failure> {
    let path = format!("{UNITS}/{unit}.d/{service}.conf");
    let settings = format!("# Written by tuxsculpt.\n[Unit]\n{relation}={service}.service\n");
    chroot.write(&path, "0644", settings)
}

/// Adds the user whose files are only in memory, and gone when they sign out.
fn add_session_user(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    if users::exists(chroot, SESSION_USER)? {
        // An earlier config may have made them an administrator, and they lose their password below.
        chroot.run("usermod", ["--groups", "", "--", SESSION_USER])?;
    } else {
        let mut args = vec!["--no-create-home"];
        // Debian's and Ubuntu's `useradd` would give them `sh`.
        if distro.uses_apt() {
            args.extend(["--shell", "/bin/bash"]);
        }
        args.extend(["--comment", "Amnesic session", "--", SESSION_USER]);
        chroot.run("useradd", args)?;
    }
    // Anyone may sign in. There's nothing to protect, and a password would be the same for everyone.
    chroot.run("usermod", ["--password", "", "--", SESSION_USER])?;
    let home = format!("/home/{SESSION_USER}");
    // Belongs to root, so that nothing can be written there when the files can't be kept in memory.
    let args = ["--directory", "--mode", "0700", "--", &home];
    chroot.run("install", args)?;
    let id = chroot.run("id", ["--user", "--", SESSION_USER])?;
    let id: u32 = id.trim().parse().map_err(|_| {
        let message = format!("The user {SESSION_USER} has no ID.");
        Failure::problem("unexpected_output", message)
    })?;
    let service = "tuxsculpt-amnesic";
    chroot.write(&format!("{UNITS}/{service}.service"), "0644", SESSION_UNIT)?;
    chroot.write(
        &format!("{UNITS}/user@{id}.service.d/tuxsculpt.conf"),
        "0644",
        format!(
            "# Written by tuxsculpt.\n[Unit]\nRequires={service}.service\nAfter={service}.service\n"
        ),
    )?;
    chroot.write(
        "/etc/systemd/logind.conf.d/10-tuxsculpt.conf",
        "0644",
        SIGN_OUT,
    )
}

/// Turns off Firefox's telemetry, and what could show the computer's own address.
fn configure_firefox(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    if !resolved.has("apps.catalog.firefox") {
        return Ok(());
    }
    let sources = sources(resolved, "firefox");
    let is_flatpak = matches!(sources.first(), Some(Source::Flatpak(_)));
    let folder = if is_flatpak {
        FIREFOX_FLATPAK_FOLDER
    } else {
        FIREFOX_FOLDER
    };
    let path = format!("{folder}/policies.json");
    chroot.write(&path, "0644", FIREFOX_POLICIES)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn run_with(runner: Recorder, privacy: &Value, others: &Value) -> Recorder {
        let mut config = json!({ "distro": { "name": "debian" }, "privacy": privacy });
        json_patch::merge(&mut config, others);
        configure(Chroot { runner: &runner }, &resolved(&config)).unwrap();
        runner
    }

    fn run(privacy: &Value, others: &Value) -> Recorder {
        run_with(Recorder::default(), privacy, others)
    }

    #[test]
    fn each_network_sees_another_hardware_address() {
        let runner = run(
            &json!({ "randomize_mac": true }),
            &json!({ "network": { "manager": "networkmanager" } }),
        );
        let settings = runner.find("/etc/NetworkManager/conf.d/20-tuxsculpt-mac.conf");
        for line in [
            "wifi.scan-rand-mac-address=yes\n",
            "wifi.cloned-mac-address=random\n",
            "ethernet.cloned-mac-address=random\n",
            "connection.stable-id=${CONNECTION}/${BOOT}\n",
            "ipv6.dhcp-duid=ll\n",
        ] {
            assert!(settings.has_input(line), "{line}");
        }
        let runner = run(
            &json!({ "randomize_mac": true }),
            &json!({ "network": { "manager": "systemd-networkd" } }),
        );
        let identity = runner.find("20-wired.network.d/tuxsculpt-mac.conf");
        assert!(identity.has_input("[DHCPv4]\nClientIdentifier=mac\n"));
        assert!(identity.has_input("[DHCPv6]\nDUIDType=link-layer\n"));
        let link = runner.find("/etc/systemd/network/10-tuxsculpt-mac.link");
        // Without the names, the interfaces would be called "eth0" and so on.
        assert!(link.has_input(
            "NamePolicy=keep kernel database onboard slot path\nMACAddressPolicy=random\n"
        ));
    }

    #[test]
    fn the_name_changes_before_the_network_starts() {
        let runner = run(&json!({ "randomize_hostname": true }), &json!({}));
        assert!(
            runner
                .find("0755 -- /dev/stdin /usr/local/bin/tuxsculpt-hostname")
                .has_input("/proc/sys/kernel/hostname")
        );
        let unit = runner.find("/etc/systemd/system/tuxsculpt-hostname.service");
        assert!(unit.has_input("Before=network-pre.target "));
        let wanted = runner.find("/etc/systemd/system/sysinit.target.d/tuxsculpt-hostname.conf");
        assert!(wanted.has_input("[Unit]\nWants=tuxsculpt-hostname.service\n"));
    }

    #[test]
    fn logs_stay_in_memory() {
        let runner = run(
            &json!({ "amnesic": { "volatile_journal": true } }),
            &json!({}),
        );
        let settings = runner.find("/etc/systemd/journald.conf.d/10-tuxsculpt.conf");
        assert!(settings.has_input("[Journal]\nStorage=volatile\n"));
    }

    #[test]
    fn changes_in_home_folders_stay_in_memory() {
        let runner = run(&json!({ "amnesic": { "home": "tmpfs" } }), &json!({}));
        let unit = runner.find("/etc/systemd/system/tuxsculpt-home.service");
        assert!(unit.has_input("lowerdir=/home,upperdir=/run/tuxsculpt-home/changes"));
        // Otherwise files would be kept without anyone noticing.
        let required = runner.find("/etc/systemd/system/local-fs.target.d/tuxsculpt-home.conf");
        assert!(required.has_input("[Unit]\nRequires=tuxsculpt-home.service\n"));
        assert!(!runner.lines().concat().contains("useradd"));
    }

    #[test]
    fn the_session_user_only_has_files_in_memory() {
        let runner = Recorder::default().fail("id --user -- amnesic");
        let privacy = json!({ "amnesic": { "home": "session-user" } });
        let config = json!({ "distro": { "name": "debian" }, "privacy": privacy });
        // The first question is whether the user exists.
        let result = configure(Chroot { runner: &runner }, &resolved(&config));
        assert!(result.is_err(), "the new user has no ID here");
        runner.find("useradd --no-create-home --shell /bin/bash --comment");

        let runner = Recorder::default().answer("id --user -- amnesic", "1001\n");
        let runner = run_with(runner, &privacy, &json!({}));
        assert!(!runner.lines().concat().contains("useradd"));
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text));
        let left_groups = position("usermod --groups \"\" -- amnesic");
        let lost_password = position("usermod --password \"\" -- amnesic");
        assert!(
            left_groups.is_some() && left_groups < lost_password,
            "{lines:?}"
        );
        runner.find("install --directory --mode 0700 -- /home/amnesic");
        let unit = runner.find("/etc/systemd/system/tuxsculpt-amnesic.service");
        assert!(
            unit.has_input("StopWhenUnneeded=yes\n")
                && unit.has_input("ExecStop=umount --lazy /home/amnesic\n")
        );
        let session = runner.find("/etc/systemd/system/user@1001.service.d/tuxsculpt.conf");
        assert!(
            session
                .has_input("Requires=tuxsculpt-amnesic.service\nAfter=tuxsculpt-amnesic.service\n")
        );
        let sign_out = runner.find("/etc/systemd/logind.conf.d/10-tuxsculpt.conf");
        assert!(sign_out.has_input("KillUserProcesses=yes\nKillOnlyUsers=amnesic\n"));
    }

    #[test]
    fn firefox_sends_no_telemetry_when_tor_is_on() {
        let firefox = |distro: &str| json!({ "distro": { "name": distro }, "apps": { "catalog": ["firefox"] } });
        let tor = json!({ "tor": "tor-available" });
        let policies = run(&tor, &firefox("debian")).find("/etc/firefox/policies/policies.json");
        let (_, _, text) = policies.parts();
        let policies: Value = serde_json::from_slice(text).unwrap();
        assert_eq!(policies["policies"]["DisableTelemetry"], true);
        assert_eq!(
            policies["policies"]["Preferences"]["media.peerconnection.enabled"]["Value"],
            false
        );
        // It comes from Flathub there, and can't read the other folder.
        run(&tor, &firefox("ubuntu"))
            .find("/var/lib/flatpak/extension/org.mozilla.firefox.systemconfig/");

        let runner = run(&json!({ "randomize_mac": false }), &firefox("debian"));
        assert_eq!(runner.lines(), [""; 0]);
    }
}
