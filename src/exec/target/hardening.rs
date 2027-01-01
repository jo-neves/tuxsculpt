//! What watches for attacks, and makes them harder.

use std::fmt::Write as _;

use super::{chroot::Chroot, system};
use crate::{
    config::{
        security::{Firewall, Security},
        system::{DistroName, Init},
    },
    exec::{Failure, succeeded},
};

/// Where Alpine and Gentoo log everything without systemd.
const MESSAGES: &str = "/var/log/messages";
const USB_RULES: &str = "/etc/usbguard/rules.conf";
/// Hides addresses in the kernel, and turns off what attacks often use and programs rarely do.
const KERNEL_SETTINGS: &str = "\
# Written by tuxsculpt.
# Only administrators see the kernel's log and addresses.
kernel.dmesg_restrict = 1
kernel.kptr_restrict = 2
# Programs can't replace the running kernel, or load code into it.
kernel.kexec_load_disabled = 1
kernel.unprivileged_bpf_disabled = 1
net.core.bpf_jit_harden = 2
dev.tty.ldisc_autoload = 0
vm.unprivileged_userfaultfd = 0
# A program can only look into the ones that it started.
kernel.yama.ptrace_scope = 1
fs.suid_dumpable = 0
# Nobody can trick a program into writing to another user's file.
fs.protected_hardlinks = 1
fs.protected_symlinks = 1
fs.protected_fifos = 2
fs.protected_regular = 2
# Other computers can't change where traffic goes.
net.ipv4.conf.all.accept_redirects = 0
net.ipv4.conf.default.accept_redirects = 0
net.ipv4.conf.all.secure_redirects = 0
net.ipv4.conf.default.secure_redirects = 0
net.ipv4.conf.all.send_redirects = 0
net.ipv4.conf.default.send_redirects = 0
net.ipv6.conf.all.accept_redirects = 0
net.ipv6.conf.default.accept_redirects = 0
net.ipv4.tcp_syncookies = 1
net.ipv4.tcp_rfc1337 = 1
";

/// Sets up what the config turns on.
pub(super) fn configure(
    chroot: Chroot,
    (distro, init): (DistroName, Init),
    security: &Security,
) -> Result<(), Failure> {
    if security.hardened_sysctls == Some(true) {
        chroot.write(
            "/etc/sysctl.d/90-tuxsculpt-hardening.conf",
            "0644",
            KERNEL_SETTINGS,
        )?;
    }
    if security.fail2ban == Some(true) {
        let ssh = security.ssh.as_ref();
        let ssh = ssh.filter(|ssh| ssh.enable == Some(true));
        let ssh_port = ssh.map(system::ssh_port);
        let settings = jails((distro, init), security.firewall, ssh_port);
        chroot.write("/etc/fail2ban/jail.d/tuxsculpt.local", "0644", settings)?;
        if distro == DistroName::Gentoo && init != Init::Systemd {
            // Without the file, fail2ban doesn't start, and the log only creates it with its first line.
            chroot.run("touch", ["--", MESSAGES])?;
        }
    }
    if security.usbguard == Some(true) {
        allow_present_devices(chroot)?;
    }
    Ok(())
}

/// Returns the settings that block addresses with the config's own firewall.
fn jails(
    (distro, init): (DistroName, Init),
    firewall: Option<Firewall>,
    ssh_port: Option<u16>,
) -> String {
    let action = match firewall {
        Some(Firewall::Firewalld) => "firewallcmd-rich-rules",
        Some(Firewall::Ufw) => "ufw",
        Some(Firewall::Nftables | Firewall::None) | None => "nftables-multiport",
    };
    let mut text = format!("# Written by tuxsculpt.\n[DEFAULT]\nbanaction = {action}\n");
    if init == Init::Systemd {
        text += "backend = systemd\n";
    }
    let Some(port) = ssh_port else {
        return text;
    };
    let _ = write!(text, "\n[sshd]\nenabled = true\nport = {port}\n");
    if init != Init::Systemd {
        let log = match distro {
            DistroName::Alpine | DistroName::Gentoo => MESSAGES,
            _ => "/var/log/auth.log",
        };
        let _ = writeln!(text, "logpath = {log}");
    }
    text
}

/// Allows the devices that are plugged in now. Otherwise, the keyboard would stop working.
fn allow_present_devices(chroot: Chroot) -> Result<(), Failure> {
    // Someone may have allowed more since.
    if succeeded(chroot.run("test", ["-s", USB_RULES]))? {
        return Ok(());
    }
    let rules = chroot.run("usbguard", ["generate-policy"])?;
    chroot.write(USB_RULES, "0600", rules)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, plan_for};

    fn run(runner: Recorder, security: Value) -> Recorder {
        let security = serde_json::from_value(security).unwrap();
        let system = (DistroName::Debian, Init::Systemd);
        configure(Chroot { runner: &runner }, system, &security).unwrap();
        runner
    }

    #[test]
    fn addresses_are_blocked_with_the_firewall_of_the_config() {
        for (firewall, action) in [
            ("ufw", "ufw"),
            ("firewalld", "firewallcmd-rich-rules"),
            ("none", "nftables-multiport"),
        ] {
            let runner = run(
                Recorder::default(),
                json!({ "fail2ban": true, "firewall": firewall, "ssh": { "enable": true, "port": 2222 } }),
            );
            let jails = runner.find("/etc/fail2ban/jail.d/tuxsculpt.local");
            assert!(jails.has_input(&format!("banaction = {action}\nbackend = systemd\n")));
            assert!(jails.has_input("[sshd]\nenabled = true\nport = 2222\n"));
        }
        let without_ssh = run(Recorder::default(), json!({ "fail2ban": true }));
        assert!(!without_ssh.find("tuxsculpt.local").has_input("[sshd]"));
    }

    #[test]
    fn gentoo_has_the_log_that_fail2ban_reads() {
        let runner = Recorder::default();
        let security =
            serde_json::from_value(json!({ "fail2ban": true, "ssh": { "enable": true } })).unwrap();
        let system = (DistroName::Gentoo, Init::Openrc);
        configure(Chroot { runner: &runner }, system, &security).unwrap();
        let jails = runner.find("/etc/fail2ban/jail.d/tuxsculpt.local");
        assert!(jails.has_input("logpath = /var/log/messages\n"));
        runner.find("touch -- /var/log/messages");
        let plan = plan_for(&json!({
            "distro": { "name": "gentoo" }, "security": { "fail2ban": true },
            "gentoo": { "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] },
        }));
        let plan = serde_json::to_string(&plan).unwrap();
        assert!(plan.contains("\"app-admin/syslog-ng\"") && plan.contains("\"syslog-ng\""));
    }

    #[test]
    fn the_keyboard_keeps_working_with_usbguard() {
        let rule = "allow id 1d6b:0002\n";
        let new = || Recorder::default().answer("generate-policy", rule);
        let runner = run(new().fail("test -s"), json!({ "usbguard": true }));
        let rules = runner.find("--mode 0600 -- /dev/stdin /etc/usbguard/rules.conf");
        assert!(rules.has_input(rule));
        let again = run(new(), json!({ "usbguard": true }));
        assert!(!again.lines().iter().any(|line| line.contains("install")));
    }

    #[test]
    fn the_kernel_gets_stricter_settings() {
        let runner = run(Recorder::default(), json!({ "hardened_sysctls": true }));
        assert!(
            runner
                .find("/etc/sysctl.d/")
                .has_input("kernel.kptr_restrict = 2\n")
        );
    }
}
