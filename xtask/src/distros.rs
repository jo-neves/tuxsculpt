//! Installs the other distros from the Arch live system in virtual machines, and checks that the
//! new systems start.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    e2e::{
        AGREE, LABEL, PASSWORD, SHARED, USER, build, contains, folder, is_unmounted, new_disk,
        prepare, secrets, share_login, step, write,
    },
    vm::{Firmware, Setup, Vm},
};

const LIVE: &str = "live-distros";
const HOSTNAME: &str = "planted-host";
const PASSPHRASE: &str = "planted-passphrase-2";
const DISK_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MEMORY: &str = "4G";

/// A system to install and start.
struct System {
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    encrypted: bool,
    filesystem: &'static str,
    swap: &'static str,
    network: &'static str,
    loader: &'static str,
    /// Apps from their vendors' repos.
    apps: &'static [&'static str],
    /// Where the kernel comes from, and the repo to allow for it.
    kernel: Option<(&'static str, Option<&'static str>)>,
    /// What shows that the system started that kernel: a part of its version.
    kernel_mark: &'static str,
}

const SYSTEMS: [System; 9] = [
    System {
        name: "debian",
        distro: "debian",
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: "networkmanager",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "debian-luks",
        distro: "debian",
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: "systemd-networkd",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "ubuntu",
        distro: "ubuntu",
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: "networkmanager",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "ubuntu-luks",
        distro: "ubuntu",
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "ext4",
        swap: "zram",
        network: "systemd-networkd",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "fedora",
        distro: "fedora",
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: "networkmanager",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "fedora-luks",
        distro: "fedora",
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: "systemd-networkd",
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "debian-systemd-boot",
        distro: "debian",
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: "systemd-networkd",
        loader: "systemd-boot",
        apps: &["docker", "vscode"],
        kernel: Some(("backports", None)),
        kernel_mark: "bpo",
    },
    System {
        name: "ubuntu-systemd-boot",
        distro: "ubuntu",
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: "networkmanager",
        loader: "systemd-boot",
        apps: &["chrome", "signal", "1password"],
        kernel: None,
        kernel_mark: "",
    },
    System {
        name: "fedora-systemd-boot",
        distro: "fedora",
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: "networkmanager",
        loader: "systemd-boot",
        apps: &["docker", "brave", "vscode"],
        kernel: Some(("kernel-vanilla", Some("kernel-vanilla"))),
        kernel_mark: "vanilla",
    },
];

fn config(system: &System) -> Value {
    let encryption = system
        .encrypted
        .then(|| json!({ "luks": true, "passphrase": { "secret": "e2e_disk" } }));
    let firmware = match system.firmware {
        Firmware::Bios => "bios",
        Firmware::Uefi => "uefi",
    };
    let apps: Vec<&str> = ["neovim"]
        .into_iter()
        .chain(system.apps.iter().copied())
        .collect();
    let kernel = system.kernel.map(|(source, _)| json!({ "source": source }));
    let repos = system
        .kernel
        .and_then(|(_, repo)| repo)
        .map(|repo| json!({ "third_party_repos": [repo] }));
    json!({
        "distro": { "name": system.distro },
        "kernel": kernel,
        "package_management": repos,
        "disk": {
            "target": format!("/dev/disk/by-id/virtio-{}", system.name),
            "filesystem": system.filesystem,
            "swap": { "type": system.swap },
        },
        "encryption": encryption,
        "boot": {
            "loader": system.loader,
            "firmware": firmware,
            "timeout_seconds": 1,
            "kernel_parameters": ["console=tty0", "console=ttyS0"],
        },
        "locale": { "language": "en_US", "timezone": "Europe/Lisbon", "keyboard_layouts": ["pt", "us"], "ntp": true },
        "network": { "hostname": HOSTNAME, "manager": system.network },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
        }] },
        // The virtual card gets Mesa.
        "graphics": { "video_acceleration": true },
        "apps": { "catalog": apps },
        "security": { "firewall": "nftables", "ssh": { "enable": true, "root_login": false } },
    })
}

/// Refuses a misspelled name, which would otherwise check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<&'static System>, String> {
    let is_known = |name: &&str| SYSTEMS.iter().any(|system| system.name == *name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no system named \"{name}\"."));
    }
    Ok(SYSTEMS
        .iter()
        .filter(|system| names.is_empty() || names.contains(&system.name))
        .collect())
}

fn disk(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.img"))
}

/// Installs the systems in `names`, or all of them, and checks them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared)
        .map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    share_login(&shared)?;
    let mut disks = Vec::new();
    for system in &systems {
        let text = format!("{:#}\n", config(system));
        write(&shared.join(format!("{}.json", system.name)), &text)?;
        disks.push(disk(&root, system.name));
        new_disk(&disk(&root, system.name), DISK_BYTES)?;
    }
    let setup = Setup {
        name: LIVE,
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: Some(iso),
        shared: Some((&shared, LABEL)),
        disks: &disks,
        has_graphics: false,
        memory: MEMORY,
    };
    step("Starting the live system");
    let mut live = Vm::start(&root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    for system in &systems {
        let name = system.name;
        step(&format!("Installing: {name}"));
        // A BIOS system is installed from this UEFI one too. Its disk has its own bootloader.
        let result = live.run(&format!(
            "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
            secrets()
        ));
        // The folder is a read-only copy, so this goes to the console's log instead.
        if result.is_err() {
            live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
                .map(|log| step(&log))?;
        }
        result?;
        is_unmounted(&mut live)?;
        live.run(&format!("test -d {SHARED}"))?;
    }
    live.power_off()?;
    check(names)
}

/// Starts the systems that the last run installed, and checks them.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    let root = folder();
    for system in chosen(names)? {
        starts(&root, system)?;
        if system.firmware == Firmware::Uefi {
            starts_elsewhere(&root, system)?;
        }
    }
    Ok("Every system works.".to_owned())
}

/// Starts an installed system on a computer whose firmware has never seen it, as after the disk
/// moved to another one, and signs in.
fn starts_elsewhere(root: &Path, system: &System) -> Result<(), String> {
    step(&format!("Starting on another computer: {}", system.name));
    let vm = signs_in(root, system, "elsewhere", None)?;
    vm.power_off()
}

/// Starts an installed system on the computer `computer`, or a new one, signs in and unlocks
/// sudo.
fn signs_in(
    root: &Path,
    system: &System,
    prefix: &str,
    computer: Option<&str>,
) -> Result<Vm, String> {
    let name = system.name;
    let setup = Setup {
        name: &format!("{prefix}-{name}"),
        firmware: system.firmware,
        same_computer_as: computer,
        iso: None,
        shared: None,
        disks: &[disk(root, name)],
        has_graphics: false,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    if system.encrypted {
        // Debian's and Ubuntu's words, then the ones of systemd, which Fedora uses.
        vm.expect(&["unlock disk", "nter passphrase"], Duration::from_mins(3))?;
        vm.send(&format!("{PASSPHRASE}\n"))?;
    }
    vm.log_in(USER, Some(PASSWORD))?;
    // Turning the machine off needs it too.
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    Ok(vm)
}

/// Starts an installed system, signs in and checks it.
fn starts(root: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    step(&format!("Checking the installed system: {name}"));
    let computer = (system.firmware == Firmware::Uefi).then_some(LIVE);
    let mut vm = signs_in(root, system, "start", computer)?;
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    let (keyboard, ssh, updates) = if system.distro == "fedora" {
        ("/etc/vconsole.conf", "sshd", "sudo dnf makecache")
    } else {
        ("/etc/default/keyboard", "ssh", "sudo apt-get update")
    };
    for check in [
        &format!(". /etc/os-release && test \"$ID\" = {}", system.distro),
        // Signing in gives a session, which desktops and `systemctl --user` need.
        "test -d \"$XDG_RUNTIME_DIR\" && loginctl show-session \"$XDG_SESSION_ID\"",
        &format!("test \"$(hostnamectl hostname)\" = {HOSTNAME}"),
        "test \"$(readlink /etc/localtime)\" = /usr/share/zoneinfo/Europe/Lisbon",
        "locale | grep LANG=en_US.UTF-8",
        // `locale` shows LANG even when the language wasn't generated.
        "locale -a | grep -qix en_US.utf8",
        &format!("grep -q 'XKBLAYOUT=\"\\?pt,us' {keyboard}"),
        "nvim --version",
        &format!("systemctl is-active {ssh}"),
        &format!(
            "systemctl is-active {}",
            if system.network == "networkmanager" {
                "NetworkManager"
            } else {
                "systemd-networkd"
            }
        ),
        "sudo nft list ruleset | grep 'tcp dport 22'",
        "timeout 60 sh -c 'until getent hosts debian.org; do sleep 2; done'",
        "sudo sshd -T | grep -i 'permitrootlogin no'",
        "test \"$(sudo stat -c %a /var/lib/tuxsculpt/state.json)\" = 600",
        "test ! -e /usr/sbin/policy-rc.d",
        updates,
    ] {
        vm.run(check)?;
    }
    let installed = if system.distro == "fedora" {
        "rpm -q mesa-dri-drivers mesa-vulkan-drivers libva-intel-media-driver"
    } else {
        "dpkg -s libgl1-mesa-dri mesa-vulkan-drivers intel-media-va-driver"
    };
    vm.run(installed)?;
    if system.distro == "fedora" {
        vm.run("test \"$(getenforce)\" = Enforcing")?;
    }
    if system.encrypted {
        vm.run("lsblk --noheadings --output TYPE | grep crypt")?;
    }
    for check in app_checks(system) {
        vm.run(&check)?;
    }
    if !system.kernel_mark.is_empty() {
        // Debian's kernel names don't say they're from backports, but their package versions do.
        let running = if system.distro == "fedora" {
            "uname -r"
        } else {
            "dpkg-query --show --showformat '${Version}' linux-image-$(uname -r)"
        };
        vm.run(&format!("{running} | grep {}", system.kernel_mark))?;
    }
    if system.loader == "systemd-boot" {
        // The running kernel came from the distro's own folder on the EFI partition, where
        // kernel updates go too.
        vm.run(&format!(
            "sudo grep -q console=ttyS0 /boot/efi/loader/entries/{}-$(uname -r).conf",
            system.distro
        ))?;
        vm.run("sudo bootctl status | grep -i 'product: systemd-boot'")?;
    }
    vm.power_off()
}

/// Returns the commands that show the vendors' apps were installed from their repos, and work.
fn app_checks(system: &System) -> Vec<String> {
    let package = |name: &str| {
        if system.distro == "fedora" {
            format!("rpm -q {name}")
        } else {
            format!("dpkg -s {name} | grep -q 'Status: install ok installed'")
        }
    };
    let mut checks = Vec::new();
    for app in system.apps {
        match *app {
            "docker" => {
                checks.push(package("docker-ce"));
                checks.push("sudo docker info --format '{{.ServerVersion}}'".to_owned());
            }
            "vscode" => checks.push(package("code")),
            "chrome" => checks.push("google-chrome-stable --version".to_owned()),
            "brave" => checks.push(package("brave-browser")),
            "signal" => checks.push(package("signal-desktop")),
            "1password" => checks.push(package("1password")),
            other => checks.push(format!("false 'no check for {other}'")),
        }
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert_eq!(chosen(&["debian"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
        assert!(chosen(&["debain"]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            let parsed: Result<tuxsculpt::config::Config, _> =
                serde_json::from_value(config(system));
            assert!(parsed.is_ok(), "{}: {parsed:?}", system.name);
        }
    }
}
