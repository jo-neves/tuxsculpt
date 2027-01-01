//! Finds printers on the network.

use crate::{
    config::{hardware::Printing, system::DistroName},
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

const NAMES: &str = "/etc/nsswitch.conf";
/// Looks up names that end in ".local", and leaves the rest to what comes after it.
const LOCAL_NAMES: &str = "mdns_minimal [NOTFOUND=return]";

/// Returns whether the config wants to find printers on the network.
pub(in crate::exec::target) fn finds_printers(resolved: &Resolved) -> bool {
    let printing = resolved.config.printing.as_ref();
    printing.and_then(|printing: &Printing| printing.discovery) == Some(true)
}

/// Lets the computer find printers, and look up their addresses.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    if !finds_printers(resolved) {
        return Ok(());
    }
    // The packages of the others do it themselves.
    if matches!(
        resolved.target.distro,
        DistroName::Arch | DistroName::Gentoo
    ) {
        let current = chroot.run("cat", ["--", NAMES])?;
        if let Some(changed) = with_local_names(&current) {
            chroot.write(NAMES, "0644", changed)?;
        }
    }
    Ok(())
}

/// Returns the settings for looking up names with printers' names in them. `None` when they're
/// there already.
fn with_local_names(settings: &str) -> Option<String> {
    let line = settings.lines().find(|line| line.starts_with("hosts:"))?;
    let names = line.trim_start_matches("hosts:");
    if names.contains("mdns") {
        return None;
    }
    let words: Vec<_> = names.split_whitespace().collect();
    // These would say that there's no such name.
    let position = words
        .iter()
        .position(|word| matches!(*word, "resolve" | "dns"));
    let (before, after) = words.split_at(position.unwrap_or(words.len()));
    let line_after = [before, &[LOCAL_NAMES], after].concat().join(" ");
    Some(settings.replacen(line, &format!("hosts: {line_after}"), 1))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    const ARCH: &str = "passwd: files systemd\nhosts: mymachines resolve [!UNAVAIL=return] files myhostname dns\nnetworks: files\n";

    fn run(changes: &Value) -> Recorder {
        let runner = Recorder::default().answer(NAMES, ARCH);
        configure(Chroot { runner: &runner }, &resolved(changes)).unwrap();
        runner
    }

    #[test]
    fn printers_are_looked_up_before_the_internet() {
        let changed = with_local_names(ARCH).unwrap();
        assert_eq!(
            changed,
            "passwd: files systemd\nhosts: mymachines mdns_minimal [NOTFOUND=return] resolve [!UNAVAIL=return] files myhostname dns\nnetworks: files\n"
        );
        assert_eq!(with_local_names(&changed), None);
    }

    #[test]
    fn arch_and_gentoo_need_the_names_set() {
        let discovery = json!({ "cups": true, "discovery": true });
        run(&json!({ "printing": discovery })).find("/dev/stdin /etc/nsswitch.conf");
        let gentoo = json!({ "distro": { "name": "gentoo" }, "printing": discovery });
        run(&gentoo).find("/dev/stdin /etc/nsswitch.conf");
        let debian = json!({ "distro": { "name": "debian" }, "printing": discovery });
        assert_eq!(run(&debian).lines(), [""; 0]);
        assert_eq!(
            run(&json!({ "printing": { "cups": true } })).lines(),
            [""; 0]
        );
    }
}
