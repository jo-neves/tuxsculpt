//! Packages that don't come from the distro's main repos, and the package managers' settings.

use super::chroot::Chroot;
use crate::{
    config::software::{AurHelper, PackageManagement},
    exec::{
        Failure,
        command::{Cmd, run_with_retries},
        succeeded,
    },
};

const PACMAN_SETTINGS: &str = "/etc/pacman.conf";
const MIRRORS: &str = "Include = /etc/pacman.d/mirrorlist\n";
const FLATHUB: [&str; 2] = ["flathub", "https://dl.flathub.org/repo/flathub.flatpakrepo"];
/// Builds packages from the AUR, because `makepkg` refuses to run as root. Removed afterwards.
const BUILDER: &str = "tuxsculpt-build";
const BUILDER_HOME: &str = "/var/lib/tuxsculpt/build";
const BUILDER_RULE: &str = "/etc/sudoers.d/90-tuxsculpt-build";

/// Adds a package repo that isn't on by default.
pub(in crate::exec) fn add_repo(chroot: Chroot, repo: &str) -> Result<(), Failure> {
    if repo == "multilib" {
        return add_pacman_repo(chroot, repo, MIRRORS);
    }
    if repo == "i386" {
        // The package lists are updated before the next install.
        let command = Chroot::command("dpkg", ["--add-architecture", "i386"]);
        return chroot.runner.run(&command).map(|_| ());
    }
    let [name, address] = FLATHUB;
    let args = [
        "remote-add",
        "--system",
        "--if-not-exists",
        "--",
        name,
        address,
    ];
    run_with_retries(chroot.runner, &Chroot::command("flatpak", args)).map(|_| ())
}

/// Sets the package manager's own options.
pub(in crate::exec) fn configure(
    chroot: Chroot,
    options: &PackageManagement,
) -> Result<(), Failure> {
    let Some(downloads) = options.parallel_downloads else {
        return Ok(());
    };
    change_pacman_settings(chroot, |settings| {
        with_parallel_downloads(settings, downloads.get())
    })
}

/// Rewrites pacman's config with `change` applied.
fn change_pacman_settings(chroot: Chroot, change: impl Fn(&str) -> String) -> Result<(), Failure> {
    let settings = chroot.run("cat", ["--", PACMAN_SETTINGS])?;
    chroot.write(PACMAN_SETTINGS, "0644", change(&settings))
}

/// Adds a repo to pacman's config, after Arch's own. `servers` has the lines with its addresses.
pub(super) fn add_pacman_repo(chroot: Chroot, id: &str, servers: &str) -> Result<(), Failure> {
    change_pacman_settings(chroot, |settings| with_repo(settings, id, servers))
}

/// Returns the settings with a repo on. Arch's own go before every other one, because pacman lets a
/// repo replace the packages of those after it.
fn with_repo(settings: &str, id: &str, servers: &str) -> String {
    let section = format!("[{id}]");
    if settings.lines().any(|line| line.trim() == section) {
        return settings.to_owned();
    }
    let last_own = settings
        .rfind(&format!("\n{MIRRORS}"))
        .filter(|_| servers == MIRRORS);
    let end = last_own.map_or(settings.len(), |start| start + 1 + MIRRORS.len());
    let (before, after) = settings.split_at(end);
    format!("{}\n\n{section}\n{servers}{after}", before.trim_end())
}

/// Returns the settings with `count` as the only number of parallel downloads.
fn with_parallel_downloads(settings: &str, count: u8) -> String {
    let is_old = |line: &&str| {
        line.trim_start_matches(['#', ' '])
            .starts_with("ParallelDownloads")
    };
    let others: Vec<_> = settings.lines().filter(|line| !is_old(line)).collect();
    let text = others.join("\n") + "\n";
    text.replacen(
        "[options]\n",
        &format!("[options]\nParallelDownloads = {count}\n"),
        1,
    )
}

/// Installs apps from Flathub for every user.
pub(in crate::exec) fn install_flatpaks(chroot: Chroot, apps: &[String]) -> Result<(), Failure> {
    let [remote, _] = FLATHUB;
    let options = [
        "install",
        "--system",
        "--noninteractive",
        "--or-update",
        "--",
        remote,
    ];
    let args = options.into_iter().chain(apps.iter().map(String::as_str));
    run_with_retries(chroot.runner, &Chroot::command("flatpak", args)).map(|_| ())
}

/// Installs packages from the Arch User Repository. A helper finds and builds what they depend on,
/// and stays on the system only when the config asks for it.
pub(in crate::exec) fn install_from_aur(
    chroot: Chroot,
    packages: &[String],
    chosen: Option<AurHelper>,
) -> Result<(), Failure> {
    let helper = match chosen {
        Some(AurHelper::Paru) => "paru",
        Some(AurHelper::Yay | AurHelper::None) | None => "yay",
    };
    // A prebuilt or development package of the helper conflicts with it, so it takes its place.
    let variants = [format!("{helper}-bin"), format!("{helper}-git")];
    let variant = packages.iter().find(|package| variants.contains(package));
    let source = variant.map_or(helper, String::as_str);
    let is_wanted = variant.is_some()
        || packages.iter().any(|package| package == helper)
        || matches!(chosen, Some(AurHelper::Paru | AurHelper::Yay));
    let packages: Vec<_> = packages
        .iter()
        .map(String::as_str)
        .filter(|package| *package != helper && *package != source)
        .collect();
    // An earlier phase may have installed it, or a variant of it that provides it. Only a variant
    // that is asked for has to be there by name.
    let is_present = if variant.is_some() {
        succeeded(chroot.run("pacman", ["--query", "--", source]))?
    } else {
        succeeded(chroot.run("pacman", ["--deptest", "--", helper]))?
    };
    create_builder(chroot)?;
    let built = build(chroot, helper, (!is_present).then_some(source), &packages);
    // Also after a failure, because this user can install anything without a password.
    let removed = remove_builder(chroot);
    // One that was there before belongs to an earlier phase, which decided whether it stays.
    // Also after a failure, because a resumed install would take a helper left here for such a one.
    let dropped = if is_present || is_wanted {
        Ok(())
    } else {
        remove_helper(chroot, helper)
    };
    built.and(removed).and(dropped)
}

/// Removes the helper, if it got installed. It must finish, also when the install is cancelled.
fn remove_helper(chroot: Chroot, helper: &str) -> Result<(), Failure> {
    let query = Chroot::command("pacman", ["--query", "--", helper]).must_finish();
    if !succeeded(chroot.runner.run(&query))? {
        return Ok(());
    }
    let remove = Chroot::command(
        "pacman",
        [
            "--remove",
            "--recursive",
            "--nosave",
            "--noconfirm",
            "--",
            helper,
        ],
    );
    chroot.runner.run(&remove.must_finish()).map(|_| ())
}

/// Creates the build user, which may run `pacman` without a password.
fn create_builder(chroot: Chroot) -> Result<(), Failure> {
    // An interrupted install may have left it.
    remove_builder(chroot)?;
    let args = [
        "--system",
        "--create-home",
        "--home-dir",
        BUILDER_HOME,
        "--",
        BUILDER,
    ];
    chroot.run("useradd", args)?;
    let rule = format!("{BUILDER} ALL=(root) NOPASSWD: /usr/bin/pacman\n");
    chroot.write(BUILDER_RULE, "0440", rule)
}

/// Removes the build user and its right to run `pacman`. Its commands must finish, because a
/// cancelled install would otherwise stop them and leave that right behind.
fn remove_builder(chroot: Chroot) -> Result<(), Failure> {
    let run = |program, args: &[&str]| {
        let command = Chroot::command(program, args.iter().copied()).must_finish();
        chroot.runner.run(&command)
    };
    run("rm", &["--force", "--", BUILDER_RULE])?;
    if !succeeded(run("id", &["--user", "--", BUILDER]))? {
        return Ok(());
    }
    run("userdel", &["--", BUILDER])?;
    run("rm", &["--recursive", "--force", "--", BUILDER_HOME]).map(|_| ())
}

/// Builds `source`, the package that provides the `helper` program, unless it's `None` because the
/// helper is there already. Then installs `packages`.
fn build(
    chroot: Chroot,
    helper: &str,
    source: Option<&str>,
    packages: &[&str],
) -> Result<(), Failure> {
    let as_builder = |folder: &str, program: &str, args: &[&str]| -> Cmd {
        Chroot::command_as(BUILDER, BUILDER_HOME, folder, program, args.iter().copied())
    };
    if let Some(source) = source {
        let address = format!("https://aur.archlinux.org/{source}.git");
        let folder = format!("{BUILDER_HOME}/{source}");
        let clone = as_builder(BUILDER_HOME, "git", &["clone", "--depth=1", "--", &address]);
        run_with_retries(chroot.runner, &clone)?;
        let options = ["--syncdeps", "--rmdeps", "--install", "--noconfirm"];
        // They install packages too, so stopping them could leave one half installed.
        let make = as_builder(&folder, "makepkg", &options).must_finish();
        chroot.runner.run(&make)?;
    }
    if packages.is_empty() {
        return Ok(());
    }
    let options = ["--sync", "--noconfirm", "--needed", "--removemake", "--"];
    let args = [options.as_slice(), packages].concat();
    let install = as_builder(BUILDER_HOME, helper, &args).must_finish();
    run_with_retries(chroot.runner, &install).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    const SETTINGS: &str = "[options]\nHoldPkg = pacman\n#ParallelDownloads = 5\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n\n#[multilib]\n#Include = /etc/pacman.d/mirrorlist\n";

    fn names(packages: &[&str]) -> Vec<String> {
        packages.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn multilib_is_added_once() {
        let once = with_repo(SETTINGS, "multilib", MIRRORS);
        assert!(once.contains("\n\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n"));
        assert_eq!(with_repo(&once, "multilib", MIRRORS), once);
    }

    #[test]
    fn arch_s_own_repos_stay_before_the_others() {
        let other = with_repo(SETTINGS, "cachyos", "Server = https://example.org\n");
        let both = with_repo(&other, "multilib", MIRRORS);
        let at = |section: &str| both.find(&format!("\n{section}\n")).unwrap();
        assert!(at("[core]") < at("[multilib]") && at("[multilib]") < at("[cachyos]"));
        assert!(
            both.ends_with("\n\n[cachyos]\nServer = https://example.org\n"),
            "{both}"
        );
    }

    #[test]
    fn parallel_downloads_replace_the_old_number() {
        let settings = with_parallel_downloads(SETTINGS, 8);
        assert!(
            settings.starts_with("[options]\nParallelDownloads = 8\n"),
            "{settings}"
        );
        assert_eq!(settings.matches("ParallelDownloads").count(), 1);
        assert!(settings.contains("[core]"));
        assert_eq!(with_parallel_downloads(&settings, 8), settings);
    }

    #[test]
    fn i386_packages_are_turned_on_before_they_are_installed() {
        let runner = Recorder::default();
        add_repo(Chroot { runner: &runner }, "i386").unwrap();
        runner.find("dpkg --add-architecture i386");
        assert!(!runner.lines().concat().contains("flatpak"));
    }

    #[test]
    fn flathub_and_its_apps_are_for_every_user() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        add_repo(chroot, "flathub").unwrap();
        runner
            .find("flatpak remote-add --system --if-not-exists -- flathub https://dl.flathub.org");
        install_flatpaks(chroot, &names(&["org.example.App"])).unwrap();
        runner.find(
            "flatpak install --system --noninteractive --or-update -- flathub org.example.App",
        );
    }

    #[test]
    fn aur_packages_are_never_built_as_root() {
        let runner = Recorder::default()
            .fail("id --user")
            .fail("pacman --deptest");
        install_from_aur(Chroot { runner: &runner }, &names(&["eww"]), None).unwrap();
        for line in runner.lines() {
            let builds = line.contains("makepkg") || line.contains(" yay --sync");
            assert!(
                !builds || line.contains("runuser --user tuxsculpt-build"),
                "{line}"
            );
        }
        assert!(!runner.find("makepkg").can_be_stopped());
        runner.find("yay --sync --noconfirm --needed --removemake -- eww");
        // Nobody asked for it.
        runner.find("pacman --remove --recursive --nosave --noconfirm -- yay");
    }

    #[test]
    fn the_builder_is_removed_even_after_a_failure() {
        let runner = Recorder::default().fail("makepkg").fail("pacman --deptest");
        let result = install_from_aur(Chroot { runner: &runner }, &names(&["eww"]), None);
        assert!(result.is_err());
        let lines = runner.lines();
        let last = |text: &str| lines.iter().rposition(|line| line.contains(text));
        assert!(
            last("userdel -- tuxsculpt-build") > last("makepkg"),
            "{lines:#?}"
        );
        assert!(last(&format!("rm --force -- {BUILDER_RULE}")) > last("makepkg"));
    }

    #[test]
    fn removing_the_builder_cannot_be_stopped() {
        let runner = Recorder::default();
        remove_builder(Chroot { runner: &runner }).unwrap();
        for command in runner.commands.borrow().iter() {
            assert!(!command.can_be_stopped(), "{command}");
        }
    }

    #[test]
    fn a_variant_of_the_helper_takes_its_place() {
        let runner = Recorder::default().fail("id --user").fail("pacman --query");
        let packages = names(&["yay-bin", "eww"]);
        install_from_aur(Chroot { runner: &runner }, &packages, None).unwrap();
        runner.find("https://aur.archlinux.org/yay-bin.git");
        runner.find("yay --sync --noconfirm --needed --removemake -- eww");
        assert!(!runner.lines().concat().contains("pacman --remove"));
    }

    #[test]
    fn a_chosen_helper_stays_and_is_not_built_twice() {
        let runner = Recorder::default().fail("id --user");
        let packages = names(&["paru", "eww"]);
        install_from_aur(Chroot { runner: &runner }, &packages, Some(AurHelper::Paru)).unwrap();
        runner.find("paru --sync --noconfirm --needed --removemake -- eww");
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("makepkg") && !lines.contains("pacman --remove"),
            "{lines}"
        );
    }

    #[test]
    fn a_helper_that_isnt_wanted_is_removed_after_a_failure() {
        let runner = Recorder::default()
            .fail("id --user")
            .fail("pacman --deptest")
            .fail("yay --sync");
        let result = install_from_aur(Chroot { runner: &runner }, &names(&["eww"]), None);
        assert!(result.is_err());
        runner.find("pacman --remove --recursive --nosave --noconfirm -- yay");
    }

    #[test]
    fn a_helper_from_an_earlier_phase_is_neither_built_again_nor_removed() {
        // `yay-bin` from an earlier phase provides `yay`, but isn't named `yay`.
        let runner = Recorder::default().fail("id --user").fail("pacman --query");
        install_from_aur(Chroot { runner: &runner }, &names(&["eww"]), None).unwrap();
        runner.find("pacman --deptest -- yay");
        runner.find("yay --sync --noconfirm --needed --removemake -- eww");
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("makepkg") && !lines.contains("pacman --remove"),
            "{lines}"
        );
    }
}
