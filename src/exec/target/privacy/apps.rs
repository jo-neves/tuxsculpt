//! Makes chosen apps always use Tor. They run in a group of their own, and the firewall redirects
//! its connections.

use std::collections::{BTreeMap, BTreeSet};

use super::{Chroot, home, tor, users};
use crate::{
    catalog::{Availability, Catalog, Source},
    config::{
        security::{AmnesicHome, SESSION_USER},
        system::DistroName,
    },
    exec::Failure,
    resolve::Resolved,
};

const LAUNCHER: &str = "/usr/local/bin/tuxsculpt-tor";
const LAUNCHER_SCRIPT: &str = include_str!("../../../../assets/privacy/tor-app.sh");
/// Programs here start instead of the ones with the same name in `/usr/bin`.
const COMMANDS: &str = "/usr/local/bin";
const PROGRAMS: &str = "/usr/bin/";
const MENU: &str = "/usr/share/applications/";
const FLATPAK_MENU: &str = "/var/lib/flatpak/exports/share/applications/";
/// Menu entries here replace all others with the same name, also those of Flatpaks.
const OWN_MENU: &str = ".local/share/applications";
/// Lists the links in `/usr/bin` with what they lead to, 1 on each line.
const LINKS: &str = r#"for link in /usr/bin/*; do
  if [ -L "$link" ]; then printf '%s\t%s\n' "${link##*/}" "$(readlink -f "$link")"; fi
done"#;
/// New users get a copy of what's in here.
const NEW_HOME: &str = "/etc/skel";

/// Returns where an app of the config is installed from.
pub(in crate::exec) fn sources(resolved: &Resolved, app: &str) -> Vec<Source> {
    let entry = Catalog::get().entry(&format!("apps.catalog.{app}"));
    match entry.map(|entry| entry.availability(&resolved.target)) {
        Some(Availability::Available(sources)) => sources,
        // Validation refuses the config before.
        Some(Availability::Unavailable(_)) | None => Vec::new(),
    }
}

/// Makes the apps in `tor_apps` start in the group whose connections go through Tor, from the menu
/// and by their commands.
pub(super) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    if !tor::has_apps(resolved) {
        return Ok(());
    }
    chroot.run("groupadd", ["--system", "--force", "--", tor::GROUP])?;
    let privacy = resolved.config.privacy.as_ref();
    let amnesic = privacy.and_then(|privacy| privacy.amnesic.as_ref());
    let session_user = amnesic
        .filter(|amnesic| amnesic.home == Some(AmnesicHome::SessionUser))
        .map(|_| SESSION_USER);
    let accounts = home::accounts(resolved).map(|account| account.name.as_str());
    for user in accounts.chain(session_user) {
        users::join_groups(chroot, user, &[tor::GROUP.to_owned()])?;
    }
    // Arch has no "sg". The others' "newgrp" can't run a command on every release.
    let program = if resolved.target.distro == DistroName::Arch {
        "newgrp"
    } else {
        "sg"
    };
    chroot.write(
        LAUNCHER,
        "0755",
        LAUNCHER_SCRIPT.replace("@PROGRAM@", program),
    )?;
    let apps = privacy.and_then(|privacy| privacy.tor_apps.as_ref());
    for app in apps.into_iter().flatten() {
        route(chroot, resolved, app.as_str())?;
    }
    Ok(())
}

/// Makes everything that starts an app start it in the group.
fn route(chroot: Chroot, resolved: &Resolved, app: &str) -> Result<(), Failure> {
    let mut entries = BTreeSet::new();
    // What each command runs.
    let mut programs = BTreeMap::new();
    for source in sources(resolved, app) {
        match source {
            Source::Flatpak(id) => {
                entries.insert(format!("{FLATPAK_MENU}{id}.desktop"));
                programs.insert(id.clone(), format!("{PROGRAMS}flatpak run '{id}'"));
            }
            Source::Package(package) | Source::Aur(package) | Source::Repo { package, .. } => {
                let files = files_of(chroot, resolved.target.distro, &package)?;
                let is_entry = |file: &&str| file.starts_with(MENU) && file.ends_with(".desktop");
                entries.extend(files.lines().filter(is_entry).map(str::to_owned));
                let own = files.lines().filter_map(|file| file.strip_prefix(PROGRAMS));
                // Vendors' packages often add their command while installing, so it isn't listed.
                let links = chroot.run("sh", ["-c", LINKS])?;
                let files: BTreeSet<_> = files.lines().collect();
                let links = links.lines().filter_map(|line| line.split_once('\t'));
                let links = links.filter(|(_, target)| files.contains(target));
                let names = own.chain(links.map(|(name, _)| name));
                programs.extend(names.map(|name| (name.to_owned(), format!("'{PROGRAMS}{name}'"))));
            }
            // Refused before the first step.
            _ => {}
        }
    }
    if entries.is_empty() && programs.is_empty() {
        let message =
            format!("Couldn't find what starts \"{app}\", so it would connect without Tor.");
        return Err(Failure::problem("app_not_found", message));
    }
    for (program, command) in programs {
        let script =
            format!("#!/bin/sh\n# Written by tuxsculpt.\nexec {LAUNCHER} {command} \"$@\"\n");
        chroot.write(&format!("{COMMANDS}/{program}"), "0755", script)?;
    }
    for path in entries {
        let entry = menu_entry(&chroot.run("cat", ["--", &path])?);
        let name = path.rsplit('/').next().unwrap_or(&path);
        let copy = format!("{OWN_MENU}/{name}");
        chroot.write(&format!("{NEW_HOME}/{copy}"), "0644", entry.as_str())?;
        for home in home::homes(chroot, resolved) {
            home.write(&copy, entry.as_str())?;
        }
    }
    Ok(())
}

/// Returns the files of an installed package, 1 on each line.
fn files_of(chroot: Chroot, distro: DistroName, package: &str) -> Result<String, Failure> {
    let (program, options): (_, &[&str]) = match distro {
        DistroName::Arch => ("pacman", &["--query", "--list", "--quiet"]),
        DistroName::Debian | DistroName::Ubuntu => ("dpkg", &["--listfiles"]),
        DistroName::Fedora => ("rpm", &["--query", "--list"]),
        // Refused before the first step.
        DistroName::Alpine => ("apk", &["info", "--contents"]),
    };
    let args = options.iter().copied().chain(["--", package]);
    chroot.run(program, args)
}

/// Returns a menu entry that starts the same program through Tor.
fn menu_entry(text: &str) -> String {
    text.lines()
        .map(|line| match line.split_once('=') {
            Some(("Exec", command)) => format!("Exec={LAUNCHER} {command}\n"),
            // D-Bus would start the program itself.
            Some(("DBusActivatable", _)) => "DBusActivatable=false\n".to_owned(),
            _ => format!("{line}\n"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn app(distro: &str, app: &str) -> Resolved {
        resolved(&json!({
            "distro": { "name": distro },
            "apps": { "catalog": [app] },
            "privacy": { "tor": "tor-apps", "tor_apps": [app] },
        }))
    }

    const FILES: &str = "/usr/bin\n/usr/bin/mpv\n/usr/share/applications\n/usr/share/applications/mpv.desktop\n/usr/share/doc/mpv\n";

    fn recorder() -> Recorder {
        Recorder::default()
            .answer("dpkg --listfiles", FILES)
            .answer(
                "cat -- /usr/share/applications/mpv.desktop",
                "[Desktop Entry]\nExec=mpv -- %U\n",
            )
    }

    #[test]
    fn commands_and_menu_entries_start_the_app_through_tor() {
        let runner = recorder();
        configure(Chroot { runner: &runner }, &app("debian", "mpv")).unwrap();
        runner.find("dpkg --listfiles -- mpv");
        let command = runner.find("0755 -- /dev/stdin /usr/local/bin/mpv");
        assert!(command.has_input("exec /usr/local/bin/tuxsculpt-tor '/usr/bin/mpv' \"$@\"\n"));
        for path in [
            "/etc/skel/.local/share/applications/mpv.desktop",
            "--owner ana --group ana --mode 0644 -- /dev/stdin /home/ana/.local/share/applications/mpv.desktop",
        ] {
            assert!(
                runner
                    .find(path)
                    .has_input("Exec=/usr/local/bin/tuxsculpt-tor mpv -- %U\n")
            );
        }
    }

    /// Such as VS Code's on Debian.
    #[test]
    fn commands_that_a_package_adds_while_installing_use_tor() {
        let runner = recorder().answer(
            "readlink",
            "player\t/usr/bin/mpv\nother\t/usr/bin/something\n",
        );
        configure(Chroot { runner: &runner }, &app("debian", "mpv")).unwrap();
        let command = runner.find("/dev/stdin /usr/local/bin/player");
        assert!(command.has_input("exec /usr/local/bin/tuxsculpt-tor '/usr/bin/player' \"$@\"\n"));
        assert!(!runner.lines().concat().contains("/usr/local/bin/other"));
    }

    #[test]
    fn every_user_can_start_programs_in_the_group() {
        let runner = recorder();
        configure(Chroot { runner: &runner }, &app("debian", "mpv")).unwrap();
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text));
        let created = position("groupadd --system --force -- tuxsculpt-tor");
        let joined = position("usermod --append --groups tuxsculpt-tor -- ana");
        assert!(created.is_some() && created < joined, "{lines:?}");
        assert!(
            runner
                .find(&format!("0755 -- /dev/stdin {LAUNCHER}"))
                .has_input("exec sg tuxsculpt-tor -c")
        );
    }

    #[test]
    fn arch_changes_the_group_with_another_program() {
        let runner = Recorder::default()
            .answer("pacman --query --list --quiet -- mpv", FILES)
            .answer("cat --", "Exec=mpv\n");
        configure(Chroot { runner: &runner }, &app("arch", "mpv")).unwrap();
        assert!(
            runner
                .find(LAUNCHER)
                .has_input("exec newgrp tuxsculpt-tor -c")
        );
    }

    #[test]
    fn flatpaks_start_through_tor_from_the_menu() {
        let entry = "/var/lib/flatpak/exports/share/applications/md.obsidian.Obsidian.desktop";
        let runner = Recorder::default().answer(
            "cat -- /var/lib/flatpak/exports/share/applications/md.obsidian.Obsidian.desktop",
            "Exec=/usr/bin/flatpak run md.obsidian.Obsidian\nDBusActivatable=true\n",
        );
        configure(Chroot { runner: &runner }, &app("debian", "obsidian")).unwrap();
        runner.find(entry);
        let command = runner.find("/dev/stdin /usr/local/bin/md.obsidian.Obsidian");
        assert!(command.has_input(
            "exec /usr/local/bin/tuxsculpt-tor /usr/bin/flatpak run 'md.obsidian.Obsidian' \"$@\"\n"
        ));
        let copy = runner.find("/home/ana/.local/share/applications/md.obsidian.Obsidian.desktop");
        assert!(copy.has_input(
            "Exec=/usr/local/bin/tuxsculpt-tor /usr/bin/flatpak run md.obsidian.Obsidian\nDBusActivatable=false\n"
        ));
    }

    /// It would connect without Tor, and nothing would say so.
    #[test]
    fn an_app_that_nothing_starts_is_a_problem() {
        let runner = Recorder::default().answer("dpkg --listfiles", "/usr/share/doc/mpv\n");
        let result = configure(Chroot { runner: &runner }, &app("debian", "mpv"));
        assert!(result.is_err());
    }

    #[test]
    fn nothing_happens_without_apps() {
        let runner = Recorder::default();
        let config = resolved(&json!({ "privacy": { "tor": "tor-apps" } }));
        configure(Chroot { runner: &runner }, &config).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn every_action_of_a_menu_entry_uses_tor() {
        let entry =
            "[Desktop Entry]\nName=X\nTryExec=x\nExec=x %U\n\n[Desktop Action new]\nExec=x --new\n";
        let expected = "[Desktop Entry]\nName=X\nTryExec=x\nExec=/usr/local/bin/tuxsculpt-tor x %U\n\n[Desktop Action new]\nExec=/usr/local/bin/tuxsculpt-tor x --new\n";
        assert_eq!(menu_entry(entry), expected);
    }
}
