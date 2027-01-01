//! Installs the other distros from the Arch live system in virtual machines, and checks that the
//! new systems start.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    AGREE, INSTALL_LIMIT, LABEL, PASSWORD, SHARED, USER, build, contains, dev_envs, folder,
    is_unmounted, new_disk, prepare, secrets, share_login, step,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm},
    write,
};

const LIVE: &str = "live-distros";
const HOSTNAME: &str = "planted-host";
const PASSPHRASE: &str = "planted-passphrase-2";
const DISK_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const LARGE_DISK_BYTES: u64 = 48 * 1024 * 1024 * 1024;
const MEMORY: &str = "4G";
/// Shows the end of the log, and what still uses the new system's disk.
pub(crate) const WHAT_WENT_WRONG: &str = "tail -c 6000 /run/tuxsculpt/tuxsculpt.log; dmsetup info; lsblk; \
     for mounts in $(grep -l tuxsculpt /proc/[0-9]*/mountinfo 2> /dev/null); do \
     echo \"$mounts $(tr '\\0' ' ' < ${mounts%mountinfo}cmdline)\"; done";
/// The disk that images are built on.
const IMAGES: &str = "distro-images";

/// The system whose install is cancelled while Portage compiles. Gentoo has few ready-made packages
/// for it.
const CANCELLED: &str = "gentoo-hardened";
/// The system that compiles every package. It takes hours, so it only runs when it's named.
const COMPILED: &str = "gentoo-compiled";
const COMPILED_LIMIT: Duration = Duration::from_hours(12);
/// Fails if Portage installed a package that Gentoo compiled, or left one from the base system.
const NOTHING_READY_MADE: &str = "sudo cat /var/log/emerge.log > log.txt; ! grep ') Merging Binary ' log.txt && \
     test \"$(find /var/db/pkg -mindepth 2 -maxdepth 2 -type d | wc -l)\" -le \"$(grep -c ') Compiling/' log.txt)\"";
/// Fails if Portage finished the same version of a package twice.
const COMPILED_ONCE: &str = "test -z \"$(sudo sed -n 's/.*::: completed emerge ([^)]*) \\([^ ]*\\) .*/\\1/p' \
     /var/log/emerge.log | sort | uniq -d | tee /dev/stderr)\"";

/// A system to install and start.
struct System {
    name: &'static str,
    distro: &'static str,
    /// `None` is the distro's own.
    init: Option<&'static str>,
    firmware: Firmware,
    encrypted: bool,
    filesystem: &'static str,
    swap: &'static str,
    /// Without one, Alpine's own scripts connect.
    network: Option<&'static str>,
    loader: &'static str,
    /// Apps from their vendors' repos.
    apps: &'static [&'static str],
    /// Where the kernel comes from, and the repo to allow for it.
    kernel: Option<(&'static str, Option<&'static str>)>,
    /// What shows that the system started that kernel: a part of its version.
    kernel_mark: &'static str,
    /// Builds a disk image, and starts a computer from a copy of it.
    is_image: bool,
    /// The preset it starts from, which is then checked too. It also gets Ansible, and Nix where
    /// that works.
    preset: Option<&'static str>,
    /// The version manager to install every programming environment with. It also sets up Git.
    dev_envs: Option<&'static str>,
}

const SYSTEMS: [System; 25] = [
    System {
        name: "fedora-limine",
        distro: "fedora",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "ext4",
        swap: "zram",
        network: Some("networkmanager"),
        loader: "limine",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian",
        distro: "debian",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian-luks",
        distro: "debian",
        init: None,
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: Some("systemd-networkd"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "ubuntu",
        distro: "ubuntu",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "ubuntu-luks",
        distro: "ubuntu",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "ext4",
        swap: "zram",
        network: Some("systemd-networkd"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "fedora",
        distro: "fedora",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "fedora-luks",
        distro: "fedora",
        init: None,
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: Some("systemd-networkd"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian-systemd-boot",
        distro: "debian",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: Some("systemd-networkd"),
        loader: "systemd-boot",
        apps: &["docker", "vscode"],
        kernel: Some(("backports", None)),
        kernel_mark: "bpo",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "ubuntu-systemd-boot",
        distro: "ubuntu",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "systemd-boot",
        apps: &["chrome", "signal", "1password"],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "fedora-systemd-boot",
        distro: "fedora",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: Some("networkmanager"),
        loader: "systemd-boot",
        apps: &["docker", "brave", "vscode"],
        kernel: Some(("kernel-vanilla", Some("kernel-vanilla"))),
        kernel_mark: "vanilla",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "alpine",
        distro: "alpine",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "zram",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &["docker"],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "alpine-luks",
        distro: "alpine",
        init: None,
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "partition",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "alpine-image",
        distro: "alpine",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: true,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian-openrc",
        distro: "debian",
        init: Some("openrc"),
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "partition",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &["docker"],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian-runit",
        distro: "debian",
        init: Some("runit"),
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &["docker"],
        kernel: None,
        kernel_mark: "",
        is_image: true,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "debian-server",
        distro: "debian",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("systemd-networkd"),
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: Some("debian-server"),
        dev_envs: None,
    },
    System {
        name: "alpine-server",
        distro: "alpine",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: Some("alpine-server"),
        dev_envs: None,
    },
    System {
        name: "debian-dev",
        distro: "debian",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &[
            "claude-code",
            "codex",
            "docker-desktop",
            "helm",
            "k9s",
            "kind",
            "kubectl",
            "lazydocker",
            "lazygit",
            "opencode",
            "yazi",
            "zellij",
        ],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: Some("dev-workstation"),
        dev_envs: Some("mise"),
    },
    System {
        name: "fedora-dev",
        distro: "fedora",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: Some("networkmanager"),
        loader: "grub",
        apps: &[
            "claude-code",
            "docker-desktop",
            "helm",
            "k9s",
            "kind",
            "kubectl",
            "lazygit",
        ],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: Some("dev-workstation"),
        dev_envs: Some("native"),
    },
    System {
        name: "alpine-dev",
        distro: "alpine",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: None,
        loader: "grub",
        apps: &["lazygit", "yazi", "zellij"],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: Some("none"),
    },
    System {
        name: "gentoo",
        distro: "gentoo",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: Some("build-your-own"),
        dev_envs: None,
    },
    System {
        name: "gentoo-systemd",
        distro: "gentoo",
        init: Some("systemd"),
        firmware: Firmware::Uefi,
        encrypted: true,
        filesystem: "btrfs",
        swap: "zram",
        network: Some("systemd-networkd"),
        loader: "systemd-boot",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "gentoo-musl",
        distro: "gentoo",
        init: None,
        firmware: Firmware::Bios,
        encrypted: false,
        filesystem: "ext4",
        swap: "partition",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: "gentoo-hardened",
        distro: "gentoo",
        init: None,
        firmware: Firmware::Bios,
        encrypted: true,
        filesystem: "btrfs",
        swap: "partition",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
    System {
        name: COMPILED,
        distro: "gentoo",
        init: None,
        firmware: Firmware::Uefi,
        encrypted: false,
        filesystem: "ext4",
        swap: "file",
        network: None,
        loader: "grub",
        apps: &[],
        kernel: None,
        kernel_mark: "",
        is_image: false,
        preset: None,
        dev_envs: None,
    },
];

impl System {
    /// Returns whether it starts from a preset for servers.
    fn is_server(&self) -> bool {
        self.preset.is_some() && self.dev_envs.is_none() && !self.is_gentoo()
    }

    /// Programming environments need more room, and so does compiling a compiler.
    fn disk_bytes(&self) -> u64 {
        if self.dev_envs.is_some() || self.name == COMPILED {
            return LARGE_DISK_BYTES;
        }
        DISK_BYTES
    }

    fn is_alpine(&self) -> bool {
        self.distro == "alpine"
    }

    fn is_gentoo(&self) -> bool {
        self.distro == "gentoo"
    }

    /// Returns whether `OpenRC` starts it.
    fn has_openrc(&self) -> bool {
        self.is_alpine() || (self.is_gentoo() && self.init.is_none())
    }
}

fn config(system: &System) -> Value {
    let encryption = system
        .encrypted
        .then(|| json!({ "luks": true, "encrypted_swap": system.swap == "partition", "passphrase": { "secret": "e2e_disk" } }));
    let firmware = match system.firmware {
        Firmware::Bios => "bios",
        Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => "uefi",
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
    let target = if system.is_image {
        "image".to_owned()
    } else {
        format!("/dev/disk/by-id/virtio-{}", system.name)
    };
    let image = system
        .is_image
        .then(|| json!({ "path": image(system), "format": "raw", "size": "14G" }));
    // The virtual card gets Mesa. Alpine's and Gentoo's are checked with their desktops.
    let graphics =
        (!system.is_alpine() && !system.is_gentoo()).then(|| json!({ "video_acceleration": true }));
    // Alpine's own shell doesn't tell the console when it's ready. Its keymaps have other names.
    let shell = system.is_alpine().then_some("bash");
    let keymap = system.is_alpine().then_some("pt");
    let security = if system.is_server() {
        json!({})
    } else {
        json!({ "firewall": "nftables", "ssh": { "enable": true, "root_login": false } })
    };
    let tools = system.is_server().then(|| {
        let nix = (!system.is_alpine()).then(|| json!({ "install": true, "home_manager": true }));
        json!({ "ansible": { "install": true, "scaffold": true }, "nix": nix })
    });
    json!({
        "extends": system.preset,
        "distro": { "name": system.distro },
        "init": system.init.or(system.has_openrc().then_some("openrc")),
        "kernel": kernel,
        "package_management": repos,
        "disk": {
            "target": target,
            "image": image,
            "filesystem": system.filesystem,
            "swap": { "type": system.swap },
        },
        "encryption": encryption,
        "boot": {
            "loader": system.loader,
            "firmware": firmware,
            "timeout_seconds": 1,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "locale": { "language": "en_US", "timezone": "Europe/Lisbon", "console_keymap": keymap, "keyboard_layouts": ["pt", "us"], "ntp": true },
        "network": { "hostname": HOSTNAME, "manager": system.network },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
            "login_shell": shell,
        }] },
        "graphics": graphics,
        "apps": { "catalog": apps, "git": system.dev_envs.map(|_| dev_envs::git()) },
        "dev_envs": system.dev_envs.map(|manager| dev_envs::config(system.distro, manager)),
        "security": security,
        "config_management": tools,
        "system_libs": (system.name == "gentoo-musl").then(|| json!({ "libc": "musl" })),
        "gentoo": system.is_gentoo().then(|| json!({
            "hardened": system.name == "gentoo-hardened",
            "packages": (system.name == COMPILED).then_some("compile"),
            "accept_licenses": ["@BINARY-REDISTRIBUTABLE"],
        })),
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
        .filter(|system| match names {
            [] => system.name != COMPILED,
            names => names.contains(&system.name),
        })
        .collect())
}

/// Returns where the live system builds an image.
fn image(system: &System) -> String {
    format!("/root/{IMAGES}/{}.raw", system.name)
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
        new_disk(&disk(&root, system.name), system.disk_bytes())?;
    }
    let builds_images = systems.iter().any(|system| system.is_image);
    if builds_images {
        disks.push(disk(&root, IMAGES));
        new_disk(&disk(&root, IMAGES), DISK_BYTES)?;
    }
    let setup = Setup {
        name: LIVE,
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: Some(iso),
        network_start: None,
        shared: Some((&shared, LABEL)),
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        disks: &disks,
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    };
    step("Starting the live system");
    let mut live = Vm::start(&root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    if builds_images {
        live.run(&format!(
            "mkfs.ext4 -q /dev/disk/by-id/virtio-{IMAGES} && mkdir {IMAGES} && \
             mount /dev/disk/by-id/virtio-{IMAGES} {IMAGES}"
        ))?;
    }
    for system in &systems {
        let name = system.name;
        step(&format!("Installing: {name}"));
        // A BIOS system is installed from this UEFI one too. Its disk has its own bootloader.
        let command = format!(
            "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
            secrets()
        );
        let result = if system.name == CANCELLED {
            cancels_and_continues(&mut live, &command)
        } else {
            let limit = if name == COMPILED {
                COMPILED_LIMIT
            } else {
                INSTALL_LIMIT
            };
            live.run_within(&command, limit).map(|_| ())
        };
        // The folder is a read-only copy, so this goes to the console's log instead.
        if result.is_err() {
            // Keeps the install's own error if the log can't be read either.
            if let Ok(log) = live.run(WHAT_WENT_WRONG) {
                step(&log);
            }
        }
        result?;
        is_unmounted(&mut live)?;
        live.run(&format!("test -d {SHARED}"))?;
        if system.is_image {
            let image = image(system);
            live.run(&format!(
                "dd if={image} of=/dev/disk/by-id/virtio-{name} bs=4M conv=sparse status=none && rm {image}"
            ))?;
        }
    }
    if builds_images {
        live.run(&format!("umount {IMAGES}"))?;
    }
    live.power_off()?;
    check(names)
}

/// Cancels an install while Portage compiles a package, and continues it.
fn cancels_and_continues(live: &mut Vm, install: &str) -> Result<(), String> {
    live.run(&format!(
        "{{ {install} > /tmp/cancelled.txt 2>&1 & }} 2> /dev/null"
    ))?;
    let compiles = "until pgrep -x 'cc1|cc1plus' > /dev/null; do kill -0 %1 || break; sleep 1; done; pgrep -x 'cc1|cc1plus' > /dev/null";
    let started = live.run_within(compiles, INSTALL_LIMIT);
    if started.is_err() {
        return started.map(|_| ());
    }
    step("Cancelling while a package is compiled");
    // The second signal also stops the step.
    live.run_with_code(
        "kill -TERM %1; sleep 1; kill -TERM %1; wait %1 2> /dev/null",
        8,
    )?;
    live.run("! pgrep -x 'emerge|cc1|cc1plus'")?;
    is_unmounted(live)?;
    live.run_within(&format!("{install} --resume"), INSTALL_LIMIT)
        .map(|_| ())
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
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        disks: &[disk(root, name)],
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    if system.encrypted {
        vm.unlock(PASSPHRASE, Duration::from_mins(3))?;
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
    // An image is for other computers, so their firmware doesn't know it.
    let computer = (system.firmware == Firmware::Uefi && !system.is_image).then_some(LIVE);
    let mut vm = signs_in(root, system, "start", computer)?;
    if system.is_gentoo() {
        gentoo_works(&mut vm, system)?;
        return vm.power_off();
    }
    if system.is_alpine() {
        alpine_works(&mut vm, system)?;
        return vm.power_off();
    }
    if system.init.is_some() {
        debian_works_without_systemd(&mut vm, system)?;
        return vm.power_off();
    }
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    let (keyboard, ssh, updates) = if system.distro == "fedora" {
        ("/etc/vconsole.conf", "sshd", "sudo dnf makecache")
    } else {
        ("/etc/default/keyboard", "ssh", "sudo apt-get update")
    };
    let firewall = if system.is_server() {
        "sudo ufw status | grep -E '^22/tcp +ALLOW'"
    } else {
        "sudo nft list ruleset | grep 'tcp dport 22'"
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
            if system.network == Some("networkmanager") {
                "NetworkManager"
            } else {
                "systemd-networkd"
            }
        ),
        firewall,
        LOOKS_UP_NAMES,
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
    for check in app_checks(system).into_iter().chain(preset_checks(system)) {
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
    if system.loader == "limine" {
        vm.run("sudo grep -q \"/$(uname -r)/\" /boot/efi/EFI/limine/limine.conf")?;
    }
    vm.power_off()
}

/// Checks an installed Alpine, which has other tools than the systems with systemd.
fn alpine_works(vm: &mut Vm, system: &System) -> Result<(), String> {
    // Signing in is only possible once every service was started.
    vm.run("for level in sysinit boot default; do rc-status $level; done > services.txt; cat services.txt; ! grep -E 'stopped|crashed|inactive' services.txt")?;
    let network = system.network.unwrap_or("networking");
    let swap = match system.swap {
        "zram" => "zram0",
        "partition" => "dm-",
        _ => "/swapfile",
    };
    for check in [
        ". /etc/os-release && test \"$ID\" = alpine",
        &format!("test \"$(hostname)\" = {HOSTNAME} && getent hosts {HOSTNAME}"),
        "test \"$(readlink /etc/localtime)\" = /usr/share/zoneinfo/Europe/Lisbon",
        "test \"$LANG\" = en_US.UTF-8",
        "grep -q '\"pt,us\"' /etc/X11/xorg.conf.d/00-keyboard.conf",
        "rc-service loadkmap status",
        "nvim --version",
        "rc-service sshd status",
        "rc-service chronyd status",
        &format!("rc-service {network} status"),
        &format!("grep {swap} /proc/swaps"),
        "sudo nft list ruleset | grep 'tcp dport 22'",
        LOOKS_UP_NAMES,
        "sudo sshd -T | grep -i 'permitrootlogin no'",
        "test \"$(sudo stat -c %a /var/lib/tuxsculpt/state.json)\" = 600",
        "test -s /etc/machine-id",
        // Nobody can sign in as root.
        "sudo grep '^root:!' /etc/shadow",
        "sudo apk update && sudo apk fix && sudo apk audit --system",
    ] {
        vm.run(check)?;
    }
    if system.encrypted {
        vm.run("sudo cryptsetup status root | grep LUKS")?;
    }
    for check in app_checks(system).into_iter().chain(preset_checks(system)) {
        vm.run(&check)?;
    }
    Ok(())
}

/// Checks an installed Gentoo, with `OpenRC` or systemd.
fn gentoo_works(vm: &mut Vm, system: &System) -> Result<(), String> {
    let has_openrc = system.has_openrc();
    let is_musl = system.name == "gentoo-musl";
    let running = if has_openrc {
        // Signing in is only possible once every service was started.
        "for level in sysinit boot default; do rc-status $level; done > services.txt; cat services.txt; ! grep -E 'stopped|crashed|inactive' services.txt"
    } else {
        "sudo systemctl is-system-running --wait || { systemctl --failed; false; }"
    };
    let is_active = |openrc: &str, systemd: &str| {
        if has_openrc {
            format!("rc-service {openrc} status")
        } else {
            format!("systemctl is-active {systemd}")
        }
    };
    let swap = match system.swap {
        "zram" => "zram0",
        "partition" if system.encrypted => "dm-",
        "partition" => "vda",
        _ => "/swapfile",
    };
    for check in [
        running,
        ". /etc/os-release && test \"$ID\" = gentoo",
        &format!("test \"$(uname -n)\" = {HOSTNAME} && getent hosts {HOSTNAME}"),
        "test \"$(readlink -f /etc/localtime)\" = /usr/share/zoneinfo/Europe/Lisbon",
        "test \"$LANG\" = en_US.UTF-8",
        "nvim --version",
        &is_active("sshd", "sshd"),
        &is_active(
            if system.network.is_none() {
                "dhcpcd"
            } else {
                "NetworkManager"
            },
            "systemd-networkd",
        ),
        &format!("grep {swap} /proc/swaps"),
        "sudo nft list ruleset | grep 'tcp dport 22'",
        LOOKS_UP_NAMES,
        "sudo sshd -T | grep -i 'permitrootlogin no'",
        "test \"$(sudo stat -c %a /var/lib/tuxsculpt/state.json)\" = 600",
        "test -s /etc/machine-id",
        // Nobody can sign in as root.
        "sudo grep '^root:!' /etc/shadow",
        // Every package that something needs is there, and nothing waits for an update. gettext may be
        // installed again: Portage leaves the base system's alone until GRUB needs it to run.
        "emerge --pretend --quiet --update --deep --changed-use @world > left.txt 2>&1; cat left.txt; ! grep -E '^\\[(ebuild|binary|blocks)' left.txt | grep -vE '^\\[binary +Rg +\\] sys-devel/gettext-'",
    ] {
        vm.run(check)?;
    }
    if system.name == CANCELLED {
        vm.run(COMPILED_ONCE)?;
    }
    if system.name == COMPILED {
        vm.run(NOTHING_READY_MADE)?;
    }
    if !is_musl {
        vm.run("locale -a | grep -qix en_US.utf8")?;
    }
    let profile = match system.name {
        "gentoo-musl" => "/musl",
        "gentoo-hardened" => "/hardened",
        "gentoo-systemd" => "/systemd",
        _ => "/23.0",
    };
    vm.run(&format!(
        "readlink /etc/portage/make.profile | grep '{profile}$'"
    ))?;
    if system.encrypted {
        vm.run("lsblk --noheadings --output TYPE | grep crypt")?;
    }
    if system.loader == "systemd-boot" {
        vm.run("sudo bootctl status | grep -i 'product: systemd-boot'")?;
    }
    Ok(())
}

/// Checks an installed Debian with another init than systemd.
fn debian_works_without_systemd(vm: &mut Vm, system: &System) -> Result<(), String> {
    let is_runit = system.init == Some("runit");
    let swap = if system.swap == "partition" {
        "dm-"
    } else {
        "/swapfile"
    };
    let init = if is_runit { "runit" } else { "init" };
    // runit has its own service for SSH. The rest are init scripts on both.
    let ssh = if is_runit {
        "sudo sv status /etc/service/ssh | grep '^run:'"
    } else {
        "sudo rc-status default | grep -E 'ssh .*started'"
    };
    // runit starts the last services after people can already sign in.
    let is_running =
        |program: &str| format!("timeout 60 sh -c 'until pgrep -x {program}; do sleep 1; done'");
    for check in [
        ". /etc/os-release && test \"$ID\" = debian",
        &format!("test \"$(cat /proc/1/comm)\" = {init}"),
        // Not even an update brings it back.
        "! dpkg -s systemd && ! dpkg -s systemd-sysv",
        "sudo apt-get update && sudo apt-get --simulate full-upgrade | grep -E '^0 upgraded.* 0 to remove'",
        "test -d \"$XDG_RUNTIME_DIR\" && loginctl show-session \"$XDG_SESSION_ID\"",
        &format!("test \"$(hostname)\" = {HOSTNAME} && getent hosts {HOSTNAME}"),
        "test \"$(readlink /etc/localtime)\" = /usr/share/zoneinfo/Europe/Lisbon",
        "locale | grep LANG=en_US.UTF-8",
        "locale -a | grep -qix en_US.utf8",
        "grep -q 'XKBLAYOUT=\"\\?pt,us' /etc/default/keyboard",
        "nvim --version",
        &is_running("NetworkManager"),
        &is_running("chronyd"),
        &is_running("cron"),
        &is_running("rsyslogd"),
        ssh,
        "timeout 10 bash -c 'read -r banner < /dev/tcp/127.0.0.1/22; echo $banner' | grep SSH",
        &format!("grep {swap} /proc/swaps"),
        "sudo nft list ruleset | grep 'tcp dport 22'",
        LOOKS_UP_NAMES,
        "sudo sshd -T | grep -i 'permitrootlogin no'",
        "test \"$(sudo stat -c %a /var/lib/tuxsculpt/state.json)\" = 600",
        "test -s /etc/machine-id",
        "test ! -e /usr/sbin/policy-rc.d",
        "sudo grep '^root:!' /etc/shadow",
        "dpkg --audit && test -z \"$(dpkg --audit)\"",
    ] {
        vm.run(check)?;
    }
    if system.encrypted {
        vm.run("lsblk --noheadings --output TYPE | grep crypt")?;
    }
    for check in app_checks(system).into_iter().chain(preset_checks(system)) {
        vm.run(&check)?;
    }
    Ok(())
}

/// Returns whether a system starts from the preset `name`.
#[cfg(test)]
pub(crate) fn uses_preset(name: &str) -> bool {
    SYSTEMS.iter().any(|system| system.preset == Some(name))
}

/// Returns the commands that show that a preset did what the rest doesn't check.
fn preset_checks(system: &System) -> Vec<String> {
    if let Some(manager) = system.dev_envs {
        return dev_envs::checks(system.distro, manager);
    }
    if !system.is_server() {
        return Vec::new();
    }
    // Nothing is left to do, because it was written from what was installed.
    let mut checks = vec![format!(
        "cd ~/ansible && ansible-playbook --inventory inventory.ini --check --extra-vars ansible_become_password={PASSWORD} playbook.yml | tee ~/ansible.txt; \
         cd; grep 'changed=0 .*unreachable=0 .*failed=0 ' ~/ansible.txt"
    )];
    if !system.is_alpine() {
        checks.extend(
            [
                "sudo aa-status --enabled",
                "systemctl is-enabled unattended-upgrades && grep 'Unattended-Upgrade \"1\"' /etc/apt/apt.conf.d/20auto-upgrades",
            ]
            .map(str::to_owned),
        );
        checks.extend(NIX_CHECKS.map(str::to_owned));
    }
    checks
}

/// Shows that a user can install packages with Nix, and that Home Manager applied their settings.
pub(crate) const NIX_CHECKS: [&str; 3] = [
    "nix store info",
    "~/.nix-profile/bin/home-manager generations | grep -w id",
    "~/.nix-profile/bin/home-manager switch",
];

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
                // Alpine packages it itself.
                if !system.is_alpine() {
                    checks.push(package("docker-ce"));
                }
                checks.push("sudo docker info --format '{{.ServerVersion}}'".to_owned());
            }
            "vscode" => checks.push(package("code")),
            "chrome" => checks.push("google-chrome-stable --version".to_owned()),
            "brave" => checks.push(package("brave-browser")),
            "signal" => checks.push(package("signal-desktop")),
            "1password" => checks.push(package("1password")),
            "claude-code" => checks.push("claude --version".to_owned()),
            "docker-desktop" => checks.push(package("docker-desktop")),
            app @ ("codex" | "lazydocker" | "lazygit" | "opencode" | "yazi" | "zellij") => {
                checks.push(format!("{app} --version"));
            }
            "kubectl" => checks.push("kubectl version --client".to_owned()),
            app @ ("helm" | "k9s" | "kind") => checks.push(format!("{app} version")),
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
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len() - 1);
        assert_eq!(chosen(&[COMPILED]).unwrap().len(), 1);
        assert!(chosen(&["debain"]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            let parsed: Result<tuxsculpt::config::Config, _> =
                serde_json::from_value(config(system));
            assert!(parsed.is_ok(), "{}: {parsed:?}", system.name);
            // The presets are merged by the CLI.
            if system.preset.is_none() {
                let today = jiff::Zoned::now().date();
                let errors: Vec<_> = tuxsculpt::validate::validate(&parsed.unwrap(), None, today)
                    .into_iter()
                    .filter(|problem| problem.severity == tuxsculpt::diagnostic::Severity::Error)
                    .collect();
                assert!(errors.is_empty(), "{}: {errors:#?}", system.name);
            }
        }
    }
}
