//! ufw, a simpler front end to Linux's firewall.

use super::chroot::Chroot;
use crate::exec::Failure;

const SETTINGS: &str = "/etc/ufw/ufw.conf";
/// Marks the rules that `tuxsculpt` added, so that it leaves the user's own alone.
const MARK: &str = "tuxsculpt";

/// Blocks every connection from outside, which is ufw's default, except to `port`.
pub(super) fn configure(chroot: Chroot, port: Option<u16>) -> Result<(), Failure> {
    // While it's on, ufw also changes the rules of the running kernel. During an install, that's
    // another system's.
    turn(chroot, "no")?;
    let rules = chroot.run("ufw", ["show", "added"])?;
    for rule in own_rules(&rules) {
        chroot.run("ufw", ["delete", "allow", rule])?;
    }
    if let Some(port) = port {
        let rule = format!("{port}/tcp");
        chroot.run("ufw", ["allow", &rule, "comment", MARK])?;
    }
    turn(chroot, "yes")
}

/// Turns ufw on or off from the next start.
fn turn(chroot: Chroot, answer: &str) -> Result<(), Failure> {
    let change = format!("s/^ENABLED=.*/ENABLED={answer}/");
    chroot
        .run("sed", ["-i", "-e", &change, SETTINGS])
        .map(|_| ())
}

/// Returns what `tuxsculpt` allowed, from the output of `ufw show added`.
fn own_rules(output: &str) -> impl Iterator<Item = &str> {
    output.lines().filter_map(|line| {
        let (rule, comment) = line.strip_prefix("ufw allow ")?.split_once(" comment ")?;
        (comment.trim_matches('\'') == MARK).then_some(rule)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    #[test]
    fn only_its_own_rules_are_replaced() {
        let added = "Added user rules (see 'ufw status' for running firewall):\nufw allow 80/tcp\nufw allow 443/tcp comment 'web'\nufw allow 22/tcp comment 'tuxsculpt'\n";
        let runner = Recorder::default().answer("ufw show added", added);
        configure(Chroot { runner: &runner }, Some(2222)).unwrap();
        let lines = runner.lines();
        let ends = |text: &str| lines.iter().position(|line| line.ends_with(text));
        let off = ends("ENABLED=no/ /etc/ufw/ufw.conf").unwrap();
        let deleted = ends("ufw delete allow 22/tcp").unwrap();
        let allowed = ends("ufw allow 2222/tcp comment tuxsculpt").unwrap();
        let on = ends("ENABLED=yes/ /etc/ufw/ufw.conf").unwrap();
        // It never changes the running kernel's rules, which may be the live system's.
        assert!(
            off < deleted && deleted < allowed && allowed < on,
            "{lines:?}"
        );
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn nothing_is_let_in_without_ssh() {
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, None).unwrap();
        assert!(!runner.lines().concat().contains("ufw allow"));
    }
}
