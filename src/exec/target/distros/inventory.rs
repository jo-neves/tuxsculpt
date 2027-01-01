//! What's installed and turned on, and removing packages, with each distro's own tools.

use std::collections::BTreeSet;

use super::gentoo;
use crate::{
    config::system::DistroName,
    exec::{
        Failure,
        command::Cmd,
        state::Software,
        target::{chroot::Chroot, init},
    },
    resolve::Resolved,
};

/// Doesn't keep packages that others only recommend or suggest.
const APT_STRICT: [&str; 4] = [
    "--option",
    "APT::AutoRemove::RecommendsImportant=false",
    "--option",
    "APT::AutoRemove::SuggestsImportant=false",
];

/// Returns what's installed and turned on now.
pub(in crate::exec) fn software(chroot: Chroot, resolved: &Resolved) -> Result<Software, Failure> {
    let distro = resolved.target.distro;
    Ok(Software {
        packages: chosen_packages(chroot, distro)?,
        services: init::backend(distro, resolved.init)?.enabled(chroot)?,
    })
}

/// Returns the packages that were asked for by name, instead of being installed for another one.
fn chosen_packages(chroot: Chroot, distro: DistroName) -> Result<BTreeSet<String>, Failure> {
    let names = match distro {
        DistroName::Arch => chroot.run("pacman", ["--query", "--quiet", "--explicit"])?,
        DistroName::Debian | DistroName::Ubuntu => chroot.run("apt-mark", ["showmanual"])?,
        DistroName::Fedora => fedora_names(chroot, "--userinstalled")?,
        DistroName::Alpine => chroot.run("cat", ["--", "/etc/apk/world"])?,
        DistroName::Gentoo => chroot.run("cat", ["--", "/var/lib/portage/world"])?,
    };
    Ok(lines(&names))
}

/// Returns every installed package with its version.
pub(in crate::exec) fn versions(chroot: Chroot, distro: DistroName) -> Result<String, Failure> {
    let list = match distro {
        DistroName::Arch => chroot.run("pacman", ["--query"])?,
        DistroName::Debian | DistroName::Ubuntu => chroot.run("dpkg-query", ["--show"])?,
        DistroName::Fedora => chroot.run("rpm", ["--query", "--all"])?,
        DistroName::Alpine => chroot.run("apk", ["info", "--verbose"])?,
        DistroName::Gentoo => gentoo::installed(chroot)?,
    };
    // `rpm` lists them in no useful order.
    Ok(lines(&list).into_iter().collect::<Vec<_>>().join("\n"))
}

/// Removes the packages in `names`, and what was only installed for them. Leaves the ones that others
/// still need, and those in `wanted`.
pub(in crate::exec) fn remove(
    chroot: Chroot,
    distro: DistroName,
    names: &[String],
    wanted: &BTreeSet<&str>,
) -> Result<(), Failure> {
    if distro == DistroName::Arch {
        return remove_from_arch(chroot, names, wanted);
    }
    let is_unwanted = |name: &&String| !wanted.contains(name.as_str());
    let names: Vec<_> = names.iter().filter(is_unwanted).cloned().collect();
    let names = names.as_slice();
    match distro {
        DistroName::Arch => Ok(()),
        DistroName::Debian | DistroName::Ubuntu => {
            let format = "--showformat=${Package} ${db:Status-Status}\\n";
            let all = chroot.run("dpkg-query", ["--show", format])?;
            let installed: BTreeSet<_> = all
                .lines()
                .filter_map(|line| line.strip_suffix(" installed"))
                .collect();
            let gone = present(names, |name| installed.contains(name));
            if gone.is_empty() {
                return Ok(());
            }
            let list = [&["--simulate", "autoremove"][..], &APT_STRICT].concat();
            let unneeded = chroot.run("apt-get", list)?;
            let unneeded: Vec<_> = unneeded
                .lines()
                .filter_map(|line| line.strip_prefix("Remv ")?.split(' ').next())
                .collect();
            let mark = |kind: &'static str, names: &[&str]| {
                run_with(chroot, "apt-mark", &[kind, "--"], names)
            };
            mark("manual", &unneeded)?;
            mark("auto", &gone)?;
            let options = [
                "DEBIAN_FRONTEND=noninteractive",
                "apt-get",
                "autoremove",
                "--yes",
            ];
            let remove = Chroot::command("env", options.into_iter().chain(APT_STRICT));
            let removed = chroot.runner.run(&remove.must_finish());
            mark("auto", &unneeded)?;
            removed.map(|_| ())
        }
        DistroName::Fedora => {
            let installed =
                chroot.run("rpm", ["--query", "--all", "--queryformat", "%{NAME}\\n"])?;
            let installed = lines(&installed);
            let gone = present(names, |name| installed.contains(name));
            if gone.is_empty() {
                return Ok(());
            }
            let unneeded = fedora_names(chroot, "--unneeded")?;
            let unneeded: Vec<_> = unneeded.lines().filter(|line| !line.is_empty()).collect();
            let mark = |kind: &'static str, names: &[&str]| {
                run_with(chroot, "dnf", &["mark", kind, "--assumeyes"], names)
            };
            mark("user", &unneeded)?;
            mark("dependency", &gone)?;
            let remove = Chroot::command("dnf", ["autoremove", "--assumeyes"]);
            let removed = chroot.runner.run(&remove.must_finish());
            mark("dependency", &unneeded)?;
            removed.map(|_| ())
        }
        DistroName::Alpine => {
            let chosen = chosen_packages(chroot, distro)?;
            let gone = present(names, |name| chosen.contains(name));
            run_with(chroot, "apk", &["del", "--"], &gone)
        }
        DistroName::Gentoo => {
            // A name can end with the version to use, which Portage may write in another way.
            let without_slot = |name: &str| name.split(':').next().unwrap_or(name).to_owned();
            let chosen = chosen_packages(chroot, distro)?;
            let chosen: BTreeSet<_> = chosen.iter().map(|name| without_slot(name)).collect();
            let names: Vec<_> = names.iter().map(|name| without_slot(name)).collect();
            let gone = present(&names, |name| chosen.contains(name));
            gentoo::remove_packages(chroot, &gone)
        }
    }
}

/// Removes apps from Flathub, and the runtimes that only they used.
pub(in crate::exec) fn remove_flatpaks(chroot: Chroot, apps: &[String]) -> Result<(), Failure> {
    let list = ["list", "--system", "--app", "--columns=application"];
    let installed = lines(&chroot.run("flatpak", list)?);
    let gone = present(apps, |name| installed.contains(name));
    let options = ["uninstall", "--system", "--noninteractive"];
    run_with(chroot, "flatpak", &[&options[..], &["--"]].concat(), &gone)?;
    if gone.is_empty() {
        return Ok(());
    }
    run_with(chroot, "flatpak", &options, &["--unused"])
}

/// Arch's catalog entries can be groups, such as "gnome", which stand for their packages.
fn remove_from_arch(
    chroot: Chroot,
    names: &[String],
    wanted: &BTreeSet<&str>,
) -> Result<(), Failure> {
    let installed = lines(&chroot.run("pacman", ["--query", "--quiet"])?);
    let members = |name: &str| -> Result<BTreeSet<String>, Failure> {
        if installed.contains(name) {
            return Ok(BTreeSet::from([name.to_owned()]));
        }
        // It fails for a name that isn't a group either.
        match chroot.run("pacman", ["--query", "--quiet", "--groups", "--", name]) {
            Ok(members) => Ok(lines(&members)),
            Err(Failure::Problem(_)) => Ok(BTreeSet::new()),
            Err(cancelled @ Failure::Cancelled) => Err(cancelled),
        }
    };
    let mut gone = BTreeSet::new();
    for name in names {
        gone.extend(members(name)?);
    }
    for name in wanted {
        for kept in members(name)? {
            gone.remove(&kept);
        }
    }
    let gone: Vec<_> = gone.iter().map(String::as_str).collect();
    run_with(chroot, "pacman", &["--database", "--asdeps", "--"], &gone)?;
    let options = ["--remove", "--recursive", "--unneeded", "--noconfirm", "--"];
    run_with(chroot, "pacman", &options, &gone)
}

/// Runs a program that has to finish for `names`. Does nothing when there are none.
fn run_with(
    chroot: Chroot,
    program: &str,
    options: &[&str],
    names: &[&str],
) -> Result<(), Failure> {
    if names.is_empty() {
        return Ok(());
    }
    let command: Cmd = Chroot::command(program, options.iter().chain(names).copied());
    chroot.runner.run(&command.must_finish()).map(|_| ())
}

fn fedora_names(chroot: Chroot, filter: &str) -> Result<String, Failure> {
    let format = "%{name}\\n";
    chroot.run(
        "dnf",
        ["repoquery", "--quiet", filter, "--queryformat", format],
    )
}

fn present(names: &[String], is_there: impl Fn(&str) -> bool) -> Vec<&str> {
    let names = names.iter().map(String::as_str);
    names.filter(|name| is_there(name)).collect()
}

fn lines(text: &str) -> BTreeSet<String> {
    let lines = text.lines().map(str::trim);
    lines
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn removed(runner: &Recorder, distro: DistroName, gone: &[&str], wanted: &[&str]) {
        let wanted = wanted.iter().copied().collect();
        remove(Chroot { runner }, distro, &names(gone), &wanted).unwrap();
    }

    #[test]
    fn arch_removes_the_packages_of_a_group_and_keeps_wanted_ones() {
        let runner = Recorder::default()
            .answer("--groups -- xfce4", "thunar\nxfwm4\n")
            .answer("pacman --query --quiet", "vlc\nthunar\nxfwm4\n");
        removed(
            &runner,
            DistroName::Arch,
            &["xfce4", "vlc", "gone"],
            &["thunar"],
        );
        runner.find("pacman --database --asdeps -- vlc xfwm4");
        let remove = runner.find("pacman --remove --recursive --unneeded --noconfirm -- vlc xfwm4");
        assert!(!remove.can_be_stopped());
    }

    #[test]
    fn packages_that_were_already_unneeded_stay() {
        let runner = Recorder::default()
            .answer(
                "dpkg-query",
                "vlc installed\nold installed\nhalf config-files\n",
            )
            .answer("--simulate autoremove", "Remv old [1.0]\n");
        removed(&runner, DistroName::Debian, &["vlc", "half"], &[]);
        let lines = runner.lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        assert!(at("apt-mark manual -- old") < at("apt-mark auto -- vlc"));
        assert!(at("apt-get autoremove --yes") < at("apt-mark auto -- old"));

        let runner = Recorder::default()
            .answer("rpm", "vlc\nold\n")
            .answer("--unneeded", "old\n");
        removed(&runner, DistroName::Fedora, &["vlc"], &[]);
        // dnf refuses them together, and only looks at installed packages for this anyway.
        let asked = runner.find("--unneeded").to_string();
        assert!(!asked.contains("--installed"), "{asked}");
        runner.find("dnf mark user --assumeyes old");
        runner.find("dnf mark dependency --assumeyes vlc");
        runner.find("dnf autoremove --assumeyes");
    }

    #[test]
    fn nothing_is_removed_that_is_not_there() {
        for distro in DistroName::ALL {
            let runner = Recorder::default();
            removed(&runner, distro, &["vlc"], &[]);
            let lines = runner.lines().concat();
            for change in ["--remove", "autoremove --", "apk del", "mark"] {
                assert!(!lines.contains(change), "{distro}: {lines}");
            }
        }
        let runner = Recorder::default().answer("/etc/apk/world", "busybox\nvlc\n");
        removed(&runner, DistroName::Alpine, &["vlc", "gone"], &[]);
        assert!(runner.lines().last().unwrap().ends_with("apk del -- vlc"));
    }

    #[test]
    fn gentoo_s_versions_do_not_matter_for_what_is_removed() {
        let world = "app-editors/neovim\nx11-drivers/nvidia-drivers:0\n";
        let runner = Recorder::default().answer("/var/lib/portage/world", world);
        let gone = ["x11-drivers/nvidia-drivers:0/580", "app-editors/vim"];
        removed(&runner, DistroName::Gentoo, &gone, &[]);
        let deselect = runner.find("--deselect=y").to_string();
        assert!(
            deselect.ends_with("-- x11-drivers/nvidia-drivers"),
            "{deselect}"
        );
    }

    #[test]
    fn wanted_packages_stay_on_every_distro() {
        for distro in DistroName::ALL {
            let runner = Recorder::default()
                .answer("dpkg-query", "grep installed\n")
                .answer("rpm", "grep\n")
                .answer("pacman --query", "grep\n")
                .answer("/etc/apk/world", "grep\n");
            removed(&runner, distro, &["grep"], &["grep"]);
            let lines = runner.lines().concat();
            for change in ["--remove", "autoremove --", "apk del", "mark"] {
                assert!(!lines.contains(change), "{distro}: {lines}");
            }
        }
    }

    #[test]
    fn unused_runtimes_go_with_the_last_app() {
        let runner = Recorder::default().answer("flatpak list", "org.a\n");
        remove_flatpaks(Chroot { runner: &runner }, &names(&["org.a", "org.b"])).unwrap();
        runner.find("uninstall --system --noninteractive -- org.a");
        runner.find("uninstall --system --noninteractive --unused");
    }
}
