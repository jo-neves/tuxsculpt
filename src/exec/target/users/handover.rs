//! Hands the system over to Ansible and Nix: a playbook of what was installed, and Home Manager.

use std::fmt::Write as _;

use super::home::{self, Home};
use crate::{
    config::{
        software::{Ansible, Nix},
        system::DistroName,
    },
    exec::{Failure, command::run_with_retries, succeeded, target::chroot::Chroot},
    plan::{Action, Manager, Plan},
    resolve::Resolved,
};

/// The release of Home Manager and Nixpkgs that new `home.nix` files start with.
const RELEASE: &str = "26.11";
const HOME_MANAGER: &str = include_str!("../../../../assets/config_management/home-manager.sh");
const FLAKE: &str = include_str!("../../../../assets/config_management/flake.nix");
const HOME: &str = include_str!("../../../../assets/config_management/home.nix");
const NIX_SETTINGS: &str = "/etc/nix/nix.conf";
/// What Home Manager needs. Nix still calls both experimental.
const NIX_FEATURES: &str = "extra-experimental-features = nix-command flakes";
/// Some distros only let its members use Nix.
const NIX_GROUP: &str = "nix-users";
const INVENTORY: &str = "# Written by tuxsculpt. The computers that the playbook sets up.\nlocalhost ansible_connection=local\n";
const PLAYBOOK_START: &str = "\
# Written by tuxsculpt, from the config that installed this system. Change it as you like: tuxsculpt
# doesn't update it when you change the system.
#
# See what it would change:
#   cd ~/ansible && ansible-playbook --inventory inventory.ini --ask-become-pass --check playbook.yml
- name: Set up this computer
  hosts: localhost
  become: true
  tasks:
";

/// Sets up what the config chose. `plan` has everything on the system.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
    plan: &Plan,
) -> Result<(), Failure> {
    let Some(tools) = &resolved.config.config_management else {
        return Ok(());
    };
    if let Some(ansible) = &tools.ansible {
        write_playbook(chroot, resolved, plan, ansible)?;
    }
    tools
        .nix
        .as_ref()
        .map_or(Ok(()), |nix| configure_nix(chroot, resolved, nix))
}

/// Writes a starter playbook for everyone who can run it, which takes an administrator.
fn write_playbook(
    chroot: Chroot,
    resolved: &Resolved,
    plan: &Plan,
    ansible: &Ansible,
) -> Result<(), Failure> {
    if ansible.scaffold != Some(true) {
        return Ok(());
    }
    let playbook = playbook(plan, resolved);
    for account in home::accounts(resolved).filter(|account| account.admin == Some(true)) {
        let user = account.name.as_str();
        let home = Home { chroot, user };
        home.start_file("ansible/inventory.ini", INVENTORY)?;
        home.start_file("ansible/playbook.yml", playbook.as_str())?;
    }
    Ok(())
}

/// Returns a playbook with the packages, apps and services of `plan`.
fn playbook(plan: &Plan, resolved: &Resolved) -> String {
    let distro = resolved.target.distro;
    let actions = || plan.steps.iter().map(|step| &step.action);
    let packages = |wanted: Manager| -> Vec<&str> {
        let lists = actions().filter_map(|action| match action {
            Action::InstallPackages { manager, packages } if *manager == wanted => Some(packages),
            _ => None,
        });
        unique(lists.flatten())
    };
    let mut services = unique(
        actions()
            .filter_map(|action| match action {
                Action::EnableServices { services } => Some(services),
                _ => None,
            })
            .flatten(),
    );
    if resolved.needs_ollama_service() {
        // tuxsculpt wrote its unit, which the playbook doesn't have.
        services.retain(|service| *service != "ollama");
    }
    let releases = actions().filter_map(|action| match action {
        Action::InstallRelease { url, .. } => Some(url),
        _ => None,
    });
    // apt's "package/release" is the only kind of name that Ansible doesn't know. Every name on
    // Gentoo has a "/", after its category.
    let (others, native): (Vec<_>, Vec<_>) = packages(Manager::Native)
        .into_iter()
        .partition(|name| distro != DistroName::Gentoo && name.contains('/'));
    let left_out = [others, packages(Manager::Aur), unique(releases)].concat();

    let mut text = PLAYBOOK_START.to_owned();
    if !left_out.is_empty() {
        let names = left_out.join(", ");
        let _ = writeln!(
            text,
            "    # Not included, because Ansible can't install them by itself: {names}"
        );
    }
    let apps = packages(Manager::Flatpak);
    let tasks = [
        (
            "Install packages",
            "ansible.builtin.package",
            native,
            "state: present",
        ),
        (
            "Install apps from Flathub",
            "community.general.flatpak",
            apps,
            "state: present",
        ),
    ];
    for (name, module, items, state) in tasks {
        if items.is_empty() {
            continue;
        }
        let _ = write!(
            text,
            "    - name: {name}\n      {module}:\n        {state}\n        name:\n"
        );
        list(&mut text, &items, 10);
    }
    if !services.is_empty() {
        text.push_str(
            "    - name: Turn on services\n      ansible.builtin.service:\n        name: \"{{ item }}\"\n        enabled: true\n      loop:\n",
        );
        list(&mut text, &services, 8);
    }
    text
}

/// Adds a YAML list. JSON's text is also YAML's, and keeps names like "yes" as text.
fn list(text: &mut String, items: &[&str], indent: usize) {
    for item in items {
        let item = serde_json::Value::from(*item);
        let _ = writeln!(text, "{:indent$}- {item}", "");
    }
}

fn unique<'a>(names: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    let mut found: Vec<&str> = Vec::new();
    for name in names {
        if !found.contains(&name.as_str()) {
            found.push(name);
        }
    }
    found
}

/// Lets every user install packages with Nix, and starts Home Manager for them when it's chosen.
fn configure_nix(chroot: Chroot, resolved: &Resolved, nix: &Nix) -> Result<(), Failure> {
    let users: Vec<_> = home::accounts(resolved)
        .map(|account| account.name.as_str())
        .collect();
    if succeeded(chroot.run("getent", ["group", NIX_GROUP]))? {
        for user in &users {
            chroot.run("usermod", ["--append", "--groups", NIX_GROUP, "--", user])?;
        }
    }
    if resolved.target.distro == DistroName::Arch {
        // Arch's package leaves this to Nix, whose first "nix run" fails without it.
        let options = ["--directory", "--mode=1775", "--group=nixbld", "--"];
        chroot.run("install", options.into_iter().chain(["/nix/store"]))?;
    }
    if nix.home_manager != Some(true) || users.is_empty() {
        return Ok(());
    }
    let settings = chroot.run("cat", ["--", NIX_SETTINGS])?;
    if !settings.lines().any(|line| line == NIX_FEATURES) {
        let settings = format!("{}\n{NIX_FEATURES}\n", settings.trim_end());
        chroot.write(NIX_SETTINGS, "0644", settings.trim_start())?;
    }
    let processor = if resolved.is_apple_silicon() {
        "aarch64"
    } else {
        "x86_64"
    };
    for user in &users {
        let home = Home { chroot, user };
        for (file, template) in [("flake.nix", FLAKE), ("home.nix", HOME)] {
            let text = template
                .replace("{{user}}", user)
                .replace("{{processor}}", processor)
                .replace("{{release}}", RELEASE);
            home.start_file(&format!(".config/home-manager/{file}"), text)?;
        }
    }
    let args = ["-s", "--", RELEASE].into_iter().chain(users);
    let switch = Chroot::command("sh", args).input(HOME_MANAGER);
    run_with_retries(chroot.runner, &switch).map(|_| ())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        config::system::Firmware,
        exec::testing::{self, Recorder, config, plan_for, resolved},
        resolve::resolve,
    };

    fn run(changes: &Value, runner: &Recorder) {
        configure(Chroot { runner }, &resolved(changes), &plan_for(changes)).unwrap();
    }

    #[test]
    fn the_playbook_has_what_was_installed() {
        let config = json!({
            "users": { "accounts": [
                { "name": "ana", "admin": true, "password": { "secret": "ana" } },
                { "name": "rui", "password": { "secret": "rui" } },
            ] },
            "security": { "ssh": { "enable": true } },
            "apps": {
                "catalog": ["neovim"],
                "custom": { "aur": ["octopi"], "flatpak": ["org.gnome.clocks"] },
            },
            "config_management": { "ansible": { "install": true, "scaffold": true } },
        });
        let runner = Recorder::default().fail("test -e");
        run(&config, &runner);
        let playbook = runner.find("/dev/stdin /home/ana/ansible/playbook.yml");
        for part in [
            "ansible.builtin.package:\n        state: present\n        name:\n          - \"",
            "          - \"neovim\"\n",
            "community.general.flatpak:\n        state: present\n        name:\n          - \"org.gnome.clocks\"\n",
            "      loop:\n        - \"",
            "        - \"sshd\"\n",
            "# Not included, because Ansible can't install them by itself: octopi\n",
        ] {
            assert!(playbook.has_input(part), "{part}");
        }
        assert!(
            runner
                .find("/dev/stdin /home/ana/ansible/inventory.ini")
                .has_input("localhost ansible_connection=local\n")
        );
        // Only administrators can run it.
        assert!(!runner.lines().concat().contains("/home/rui"));
    }

    #[test]
    fn names_with_a_release_are_left_out_of_the_playbook() {
        let config = json!({ "distro": { "name": "debian" }, "kernel": { "source": "backports" } });
        let playbook = playbook(&plan_for(&config), &resolved(&config));
        assert!(!playbook.contains("- \"linux-image-amd64/"), "{playbook}");
        assert!(
            playbook.contains("by itself: linux-image-amd64/trixie-backports"),
            "{playbook}"
        );
    }

    #[test]
    fn downloads_and_their_services_are_left_out_of_the_playbook() {
        let config = json!({ "distro": { "name": "debian" }, "apps": { "catalog": ["ollama", "deadbeef"] } });
        let playbook = playbook(&plan_for(&config), &resolved(&config));
        assert!(!playbook.contains("- \"ollama\""), "{playbook}");
        for url in [
            "https://github.com/ollama/ollama",
            "https://deadbeef.sourceforge.io/",
        ] {
            let left_out = playbook.lines().find(|line| line.contains("Not included"));
            assert!(left_out.unwrap().contains(url), "{playbook}");
        }
    }

    #[test]
    fn the_playbook_has_gentoo_s_packages_with_their_category() {
        let config = json!({
            "distro": { "name": "gentoo" },
            "gentoo": { "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] },
            "apps": { "catalog": ["neovim"] },
        });
        let playbook = playbook(&plan_for(&config), &resolved(&config));
        assert!(
            playbook.contains("- \"app-editors/neovim\"\n"),
            "{playbook}"
        );
        assert!(!playbook.contains("Not included"), "{playbook}");
    }

    #[test]
    fn installing_ansible_alone_writes_nothing() {
        let runner = Recorder::default();
        let config = json!({ "config_management": { "ansible": { "install": true } } });
        run(&config, &runner);
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn everyone_gets_nix_where_a_group_guards_it() {
        let config = json!({ "config_management": { "nix": { "install": true } } });
        let runner = Recorder::default();
        run(&config, &runner);
        runner.find("usermod --append --groups nix-users -- ana");
        assert!(!runner.lines().concat().contains("home-manager"));
        let runner = Recorder::default().fail("getent group");
        run(&config, &runner);
        assert!(!runner.lines().concat().contains("usermod"));
    }

    #[test]
    fn home_manager_starts_from_a_file_of_the_user() {
        let config =
            json!({ "config_management": { "nix": { "install": true, "home_manager": true } } });
        let runner = Recorder::default()
            .answer("cat -- /etc/nix/nix.conf", "sandbox = true\n")
            .fail("test -e");
        run(&config, &runner);
        runner.find("install --directory --mode=1775 --group=nixbld -- /nix/store");
        let settings = runner.find("/dev/stdin /etc/nix/nix.conf");
        assert!(settings.has_input(&format!("sandbox = true\n{NIX_FEATURES}\n")));
        let home = runner.find("/dev/stdin /home/ana/.config/home-manager/home.nix");
        assert!(home.has_input("home.username = \"ana\";"));
        let flake = runner.find("/dev/stdin /home/ana/.config/home-manager/flake.nix");
        assert!(flake.has_input("homeConfigurations.\"ana\"") && !flake.has_input("{{"));
        assert!(
            runner
                .find("sh -s -- 26.11 ana")
                .has_input("switch --flake")
        );
    }

    #[test]
    fn home_manager_gets_packages_for_the_processor() {
        let changes = json!({
            "distro": { "name": "fedora" },
            "config_management": { "nix": { "install": true, "home_manager": true } },
        });
        let config = config(&changes);
        for (hardware, processor) in [
            (testing::apple_silicon(), "aarch64-linux;"),
            (testing::windows_computer(Firmware::Uefi), "x86_64-linux;"),
        ] {
            let resolved = resolve(&config, Some(&hardware)).unwrap();
            let runner = Recorder::default().fail("test -e");
            configure(Chroot { runner: &runner }, &resolved, &plan_for(&changes)).unwrap();
            let flake = runner.find("/dev/stdin /home/ana/.config/home-manager/flake.nix");
            assert!(flake.has_input(processor), "{processor}");
        }
    }

    #[test]
    fn files_that_the_users_have_stay_theirs() {
        let config = json!({
            "users": { "accounts": [{ "name": "ana", "admin": true, "password": { "secret": "ana" } }] },
            "config_management": {
                "ansible": { "install": true, "scaffold": true },
                "nix": { "install": true, "home_manager": true },
            },
        });
        let runner = Recorder::default();
        run(&config, &runner);
        assert!(!runner.lines().concat().contains("/dev/stdin /home/ana"));
    }

    #[test]
    fn nix_settings_are_only_changed_once() {
        let config =
            json!({ "config_management": { "nix": { "install": true, "home_manager": true } } });
        let runner = Recorder::default().answer("cat -- /etc/nix/nix.conf", NIX_FEATURES);
        run(&config, &runner);
        assert!(!runner.lines().concat().contains("/dev/stdin /etc/nix"));
    }
}
