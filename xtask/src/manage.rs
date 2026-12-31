//! Installs systems in virtual machines, changes them, undoes the change, and checks each result.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    drift::listing::engine,
    e2e::{
        AGREE, INSTALL_LIMIT, LABEL, PASSWORD, USER, build, contains, folder, is_unmounted,
        new_disk, prepare, secrets, share_login, step, write,
    },
    kernels::unlock_sudo,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm},
};

const LIVE: &str = "live";
const DISK_BYTES: u64 = 40 << 30;
const MEMORY: &str = "4G";
/// How many machines run at the same time. More could use up a computer's memory.
const AT_ONCE: usize = 2;
/// Where the shared folder is on an installed system.
const TOOLS: &str = "/mnt/shared";
const RUST_IMAGE: &str = "docker.io/library/rust:1.100-alpine";
/// Uses the image's own toolchain, because the one that the repo asks for isn't in it.
const BUILD: &str = "apk add --quiet musl-dev cmake make perl && \
     RUSTUP_TOOLCHAIN=$(ls /usr/local/rustup/toolchains) \
     cargo build --locked --package tuxsculpt --jobs 6";
/// Files in `/etc` that programs write on their own, so they differ without anyone changing them.
/// Portage's have the flags that packages needed from each other, and the paths of build tools.
const OWN_FILES: &str = "ld.so.cache|resolv.conf|adjtime|/etc/(passwd|group|shadow|gshadow|subuid|subgid)-?$|\
     /etc/\\.updated|/etc/\\.pwd.lock|/etc/pacman.d/gnupg|/etc/ssl/certs|/etc/cups/|printcap|\
     /etc/portage/package.use/zz-autounmask|/etc/sgml/|\
     /etc/(profile.env|csh.env|environment.d/10-gentoo-env.conf)";

/// Lists Gentoo's packages without the ones that only compiling needs: ready-made packages come back
/// without them.
const GENTOO_PACKAGES: &str = "sort /var/lib/portage/world; \
    unneeded=$(sudo emerge --depclean --pretend --quiet --color=n --with-bdeps=n | sed -n 's/^All selected packages: //p') && \
    test -n \"$unneeded\" && \
    ls -d /var/db/pkg/*/* | cut -d/ -f5- | grep -vxFf <(printf '%s\\n' $unneeded | cut -c2-)";
/// Themed Sway on Gentoo with systemd, which gets KDE and then another sound server. Gentoo refuses
/// Plasma next to what themes Qt apps on Sway, and its packages don't turn sound on or off.
const ADDS_KDE: &str = "manage-gentoo-kde";
const WITH_KDE: &str =
    "--set 'desktop.environments=[\"sway\",\"kde\"]' --set desktop.display_manager=sddm";
/// Counts what starts `PipeWire` for each user.
const PIPEWIRE_LINKS: &str =
    "find /etc/systemd/user -name 'pipewire*' -o -name 'wireplumber*' | wc -l";

/// A system to install, change and undo.
struct System {
    name: &'static str,
    distro: &'static str,
    filesystem: &'static str,
    /// Undoing goes back to a snapshot.
    has_snapshots: bool,
    loader: &'static str,
    /// Lists the installed packages, without versions.
    packages: &'static str,
}

const SYSTEMS: [System; 6] = [
    System {
        name: "manage-arch",
        distro: "arch",
        filesystem: "btrfs",
        has_snapshots: true,
        loader: "systemd-boot",
        packages: "pacman -Qq",
    },
    System {
        name: "manage-debian",
        distro: "debian",
        filesystem: "ext4",
        has_snapshots: false,
        loader: "grub",
        packages: "dpkg-query --show --showformat '${db:Status-Abbrev} ${Package}\\n' | grep ^ii",
    },
    System {
        name: "manage-fedora",
        distro: "fedora",
        filesystem: "btrfs",
        has_snapshots: true,
        loader: "grub",
        packages: "rpm -qa --queryformat '%{NAME}\\n' | sort",
    },
    System {
        name: "manage-alpine",
        distro: "alpine",
        filesystem: "ext4",
        has_snapshots: false,
        loader: "grub",
        packages: "cat /etc/apk/world; apk info | sort",
    },
    System {
        name: "manage-gentoo",
        distro: "gentoo",
        filesystem: "ext4",
        has_snapshots: false,
        loader: "grub",
        packages: GENTOO_PACKAGES,
    },
    System {
        name: ADDS_KDE,
        distro: "gentoo",
        filesystem: "ext4",
        has_snapshots: false,
        loader: "grub",
        packages: GENTOO_PACKAGES,
    },
];

impl System {
    fn is_alpine(&self) -> bool {
        self.distro == "alpine"
    }

    fn is_gentoo(&self) -> bool {
        self.distro == "gentoo"
    }

    /// Returns whether `OpenRC` starts it.
    fn has_openrc(&self) -> bool {
        self.is_alpine() || (self.is_gentoo() && !self.adds_kde())
    }

    fn adds_kde(&self) -> bool {
        self.name == ADDS_KDE
    }

    /// Returns the config to install, or the one to change to.
    fn config(&self, is_changed: bool) -> Value {
        let desktop = if is_changed {
            json!({ "environments": ["sway"], "display_manager": "greetd" })
        } else {
            json!({ "environments": ["xfce"], "display_manager": "lightdm" })
        };
        let desktop = if self.adds_kde() {
            json!({ "environments": ["sway"], "display_manager": "greetd" })
        } else {
            desktop
        };
        let app = if is_changed { "btop" } else { "neovim" };
        let snapshots = self.has_snapshots.then(|| json!({ "tool": "snapper" }));
        // Alpine's own shell doesn't tell the console when it's ready.
        let shell = self.is_alpine().then_some("bash");
        json!({
            "init": self.adds_kde().then_some("systemd"),
            "themes": self.adds_kde().then(|| json!({ "theme": "tokyo-night" })),
            "distro": { "name": self.distro },
            "gentoo": self.is_gentoo().then(|| json!({
                "accept_licenses": ["@BINARY-REDISTRIBUTABLE"],
            })),
            "disk": {
                "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                "filesystem": self.filesystem,
                "swap": { "type": "zram" },
            },
            "snapshots": snapshots,
            "boot": {
                "loader": self.loader,
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "UTC" },
            "network": {
                "hostname": if is_changed { "after" } else { "before" },
                "manager": "networkmanager",
            },
            "audio": { "server": "pipewire" },
            "desktop": desktop,
            "apps": { "catalog": [app] },
            "users": { "accounts": [{
                "name": USER,
                "admin": true,
                "password": { "secret": "e2e_user" },
                "login_shell": shell,
            }] },
        })
    }

    /// Returns the command that lists the services that start with the system.
    fn services(&self) -> &'static str {
        if self.has_openrc() {
            "sudo rc-update show -a | sort"
        } else {
            "systemctl list-unit-files --state enabled --no-legend | cut -d' ' -f1 | sort"
        }
    }
}

/// Returns the systems in `names`, or all of them. Refuses a misspelled name, which would otherwise
/// check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<&'static System>, String> {
    let is_known = |name: &str| SYSTEMS.iter().any(|system| system.name == name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no system named \"{name}\"."));
    }
    let systems = SYSTEMS.iter();
    let is_chosen = |system: &&System| names.is_empty() || names.contains(&system.name);
    Ok(systems.filter(is_chosen).collect())
}

/// Returns the disk that a system is installed on.
fn disk(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.img"))
}

fn live_name(system: &System) -> String {
    format!("{LIVE}-{}", system.name)
}

/// Creates the folder that the machines see. Other runs have their own, because a machine that's
/// running can't see its files change.
fn share(root: &Path, systems: &[&System]) -> Result<PathBuf, String> {
    let names: Vec<_> = systems.iter().map(|system| system.name).collect();
    let shared = root.join(format!("shared-{}", names.join("-")));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    if systems.iter().any(|system| system.is_alpine()) {
        build_for_alpine(&shared)?;
    }
    for system in systems {
        for (kind, is_changed) in [("", false), ("-new", true)] {
            let config = format!("{:#}\n", system.config(is_changed));
            write(&shared.join(format!("{}{kind}.json", system.name)), &config)?;
        }
    }
    Ok(shared)
}

/// Builds `tuxsculpt` for a system without glibc, in a container that has musl's tools.
/// Returns where it is.
pub(crate) fn build_static(is_release: bool) -> Result<PathBuf, String> {
    step("Building tuxsculpt without glibc");
    let (profile, option) = if is_release {
        ("release", " --release")
    } else {
        ("debug", "")
    };
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let target = repo.join("target/musl");
    fs::create_dir_all(&target).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    let absolute = |path: &Path| {
        let path = path.canonicalize();
        path.map_err(|error| format!("Couldn't find a folder: {error}."))
    };
    let status = Command::new(engine()?)
        // SELinux would otherwise keep the container out of the folders.
        .args(["run", "--rm", "--security-opt", "label=disable"])
        .arg(format!("--volume={}:/src:ro", absolute(&repo)?.display()))
        .arg(format!("--volume={}:/target", absolute(&target)?.display()))
        .args(["--env", "CARGO_TARGET_DIR=/target"])
        .args(["--env", "CARGO_HOME=/target/cargo"])
        .args(["--workdir", "/src", RUST_IMAGE, "sh", "-c"])
        .arg(format!("{BUILD}{option}"))
        .status()
        .map_err(|error| format!("Couldn't start a container: {error}."))?;
    if !status.success() {
        return Err("The build without glibc failed.".to_owned());
    }
    Ok(target.join(profile).join("tuxsculpt"))
}

/// Puts a `tuxsculpt` that works on Alpine in the shared folder.
pub(crate) fn build_for_alpine(shared: &Path) -> Result<(), String> {
    let binary = build_static(false)?;
    fs::copy(&binary, shared.join("tuxsculpt-musl"))
        .map_err(|error| format!("Couldn't copy {}: {error}.", binary.display()))?;
    Ok(())
}

/// Installs the systems in `names`, or all of them, then changes them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, &systems)?;
    share_login(&shared)?;
    each(&systems, |system| {
        install(&root, iso, &shared, system)?;
        changes_and_undoes(&root, &shared, system)
    })
}

/// Changes the systems that the last run installed. It works on copies, so it can run again.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, &systems)?;
    each(&systems, |system| {
        changes_and_undoes(&root, &shared, system)
    })
}

/// Tests the systems, a few at the same time. One that fails doesn't stop the others.
fn each(
    systems: &[&System],
    test: impl Fn(&System) -> Result<(), String> + Sync,
) -> Result<String, String> {
    let mut problems = Vec::new();
    for group in systems.chunks(AT_ONCE) {
        let results: Vec<_> = thread::scope(|scope| {
            let started: Vec<_> = group
                .iter()
                .map(|system| scope.spawn(|| test(system)))
                .collect();
            started
                .into_iter()
                .map(thread::ScopedJoinHandle::join)
                .collect()
        });
        for (system, result) in group.iter().zip(results) {
            let result = result.unwrap_or_else(|_| Err("The test crashed.".to_owned()));
            problems.extend(
                result
                    .err()
                    .map(|problem| format!("{}: {problem}", system.name)),
            );
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("\n\n"));
    }
    Ok("Every change works, and so does undoing it.".to_owned())
}

fn install(root: &Path, iso: &Path, shared: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    step(&format!("Installing: {name}"));
    let disk = disk(root, name);
    new_disk(&disk, DISK_BYTES)?;
    let setup = Setup {
        name: &live_name(system),
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: Some(iso),
        network_start: None,
        shared: Some((shared, LABEL)),
        disks: &[disk],
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        has_graphics: false,
        saves_traffic: false,
        memory: MEMORY,
    };
    let mut live = Vm::start(root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    let command = format!(
        "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
        secrets()
    );
    let result = live.run_within(&command, INSTALL_LIMIT);
    if result.is_err()
        && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
    {
        step(&log);
    }
    result?;
    is_unmounted(&mut live)?;
    live.power_off()
}

/// Starts the copy of an installed system, signs in and checks that everything started.
fn start(root: &Path, shared: &Path, system: &System, disk: &Path) -> Result<Vm, String> {
    let setup = Setup {
        name: &format!("start-{}", system.name),
        firmware: Firmware::Uefi,
        same_computer_as: Some(&live_name(system)),
        iso: None,
        network_start: None,
        shared: Some((shared, LABEL)),
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        disks: &[disk.to_owned()],
        has_graphics: true,
        saves_traffic: false,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let program = if system.is_alpine() {
        "tuxsculpt-musl"
    } else {
        "tuxsculpt"
    };
    vm.run(&format!(
        "sudo mkdir -p {TOOLS} && sudo mount -o ro /dev/disk/by-label/{LABEL} {TOOLS} && \
         sudo install -D -m 755 {TOOLS}/{program} /usr/local/bin/tuxsculpt"
    ))?;
    Ok(vm)
}

/// Checks that the system started completely, with this sign-in screen.
fn is_running(vm: &mut Vm, system: &System, manager: &str) -> Result<(), String> {
    vm.run(LOOKS_UP_NAMES)?;
    if system.has_openrc() {
        // 1 service starts every sign-in screen on Gentoo.
        let manager = if system.is_gentoo() {
            "display-manager"
        } else {
            manager
        };
        vm.run("! sudo rc-status --all | grep -E 'crashed|inactive'")?;
        vm.run(&format!("sudo rc-service {manager} status"))?;
        return Ok(());
    }
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    vm.run(&format!("systemctl is-active {manager}"))?;
    Ok(())
}

/// Saves what's installed, turned on and set up, to compare it later.
fn remember(vm: &mut Vm, system: &System, name: &str) -> Result<(), String> {
    vm.run(&format!("{{ {}; }} > ~/{name}.packages", system.packages))?;
    vm.run(&format!("{{ {}; }} > ~/{name}.services", system.services()))?;
    vm.run(&format!(
        "sudo find /etc -type f -exec sha256sum {{}} + | grep -vE '{OWN_FILES}' | sort -k 2 > ~/{name}.files"
    ))?;
    Ok(())
}

/// Checks that the system is like it was when `name` was remembered.
fn is_like(vm: &mut Vm, system: &System, name: &str) -> Result<(), String> {
    remember(vm, system, "now")?;
    for kind in ["packages", "services"] {
        vm.run(&format!("diff ~/{name}.{kind} ~/now.{kind}"))?;
    }
    // Removed packages leave their settings behind, unless a snapshot is restored. Nothing else may
    // be different or missing.
    let is_same = if system.has_snapshots {
        ""
    } else {
        "| grep '^<'"
    };
    let compared = vm.run(&format!(
        "diff ~/{name}.files ~/now.files {is_same} || true"
    ))?;
    if !compared.trim().is_empty() {
        return Err(format!("These files in /etc are different:\n{compared}"));
    }
    Ok(())
}

fn changes_and_undoes(root: &Path, shared: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    let copies = root.join("changed");
    fs::create_dir_all(&copies).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    // The file's name is the disk's serial number, which the config has.
    let disk = disk(&copies, name);
    fs::copy(self::disk(root, name), &disk)
        .map_err(|error| format!("Couldn't copy {}: {error}.", disk.display()))?;
    if system.adds_kde() {
        return adds_kde(root, shared, system, &disk);
    }

    step(&format!("Changing: {name}"));
    let mut vm = start(root, shared, system, &disk)?;
    let result = changes(&mut vm, system);
    explain(&mut vm, result)?;
    vm.power_off()?;

    step(&format!("Undoing the change: {name}"));
    let mut vm = start(root, shared, system, &disk)?;
    let result = undoes(&mut vm, system);
    explain(&mut vm, result)?;
    vm.power_off()?;

    step(&format!("Checking what's left: {name}"));
    let mut vm = start(root, shared, system, &disk)?;
    let result = is_back(&mut vm, system);
    explain(&mut vm, result)?;
    vm.power_off()
}

/// What to do on a system before it restarts.
type Phase = fn(&mut Vm, &System) -> Result<(), String>;

/// Adds KDE to a themed Sway, replaces the sound server, and undoes both. Restarts after each.
fn adds_kde(root: &Path, shared: &Path, system: &System, disk: &Path) -> Result<(), String> {
    let phases: [(&str, Phase); 4] = [
        ("Adding KDE", |vm, system| {
            is_running(vm, system, "greetd")?;
            remember(vm, system, "before")?;
            vm.run("test -d /var/db/pkg/gui-apps/qt6ct-*")?;
            vm.run(&format!("test \"$({PIPEWIRE_LINKS})\" -gt 0"))?;
            applies(vm, system, WITH_KDE)?;
            vm.run("! test -d /var/db/pkg/gui-apps/qt6ct-*").map(drop)
        }),
        ("Replacing the sound server", |vm, system| {
            is_running(vm, system, "sddm")?;
            vm.run("command -v plasmashell && command -v sway")?;
            applies(
                vm,
                system,
                &format!("{WITH_KDE} --set audio.server=pulseaudio"),
            )?;
            vm.run(&format!("test \"$({PIPEWIRE_LINKS})\" = 0"))
                .map(drop)
        }),
        ("Undoing both", |vm, system| {
            is_running(vm, system, "sddm")?;
            // This user is signed in, so sound would have started.
            vm.run("! systemctl --user is-active pipewire.socket pipewire-pulse.socket wireplumber.service | grep -x active")?;
            vm.run("command -v pulseaudio")?;
            vm.run_within("sudo tuxsculpt undo 1 --yes --json", INSTALL_LIMIT)?;
            unlock_sudo(vm)
        }),
        ("Checking what's left", |vm, system| {
            is_running(vm, system, "greetd")?;
            vm.run("! command -v plasmashell && systemctl --user is-active pipewire.socket")?;
            is_like(vm, system, "before")
        }),
    ];
    for (title, phase) in phases {
        step(&format!("{title}: {}", system.name));
        let mut vm = start(root, shared, system, disk)?;
        let result = phase(&mut vm, system);
        explain(&mut vm, result)?;
        vm.power_off()?;
    }
    Ok(())
}

/// Changes the installed system to its config with `changes`, which are options.
fn applies(vm: &mut Vm, system: &System, changes: &str) -> Result<(), String> {
    let name = system.name;
    let result = vm.run_within(
        &format!("sudo tuxsculpt apply -c {TOOLS}/{name}.json {changes} --yes --json"),
        INSTALL_LIMIT,
    )?;
    unlock_sudo(vm)?;
    contains(&result, "\"changed\": true")
}

/// Shows the logs of the sign-in screen and of the last change when a check failed.
fn explain(vm: &mut Vm, result: Result<(), String>) -> Result<(), String> {
    let log = "sudo sh -c 'tail -n 30 /var/log/lightdm/*.log /var/log/Xorg.0.log; \
         journalctl --boot --no-pager --unit lightdm --unit greetd | tail -n 40; \
         cd /var/lib/tuxsculpt/changes && tail -c 6000 $(ls -t */tuxsculpt.log | head -1) < /dev/null'";
    // Something else can still be running, such as the wizard, and then nothing answers.
    if result.is_err()
        && vm.begin(log).is_ok()
        && let Ok((_, log)) = vm.finish(Duration::from_secs(20))
    {
        step(&log);
    }
    result
}

fn changes(vm: &mut Vm, system: &System) -> Result<(), String> {
    let name = system.name;
    is_running(vm, system, "lightdm")?;
    remember(vm, system, "before")?;

    // Nothing to do, and nothing to agree to.
    let same = format!("sudo tuxsculpt apply -c {TOOLS}/{name}.json --yes --json");
    contains(&vm.run(&same)?, "\"changed\": false")?;
    let status = vm.run("sudo tuxsculpt status --json")?;
    contains(&status, "\"files\": []")?;
    vm.run("tuxsculpt status --json; test $? = 3")?;

    // What was changed by hand is found, and isn't replaced without asking.
    vm.run("sudo cp -a /etc/hostname /root/hostname && echo mine | sudo tee /etc/hostname")?;
    contains(&vm.run("sudo tuxsculpt status")?, "/etc/hostname")?;
    let change = format!("tuxsculpt apply -c {TOOLS}/{name}-new.json --yes --json");
    let refused = vm.run_with_code(&format!("sudo {change}"), 5)?;
    contains(&refused, "--overwrite-edited-files")?;
    vm.run("sudo cp -a /root/hostname /etc/hostname && sudo rm /root/hostname")?;

    // A change that stops can be continued, and blocks others until then.
    let failing = format!("sudo env TUXSCULPT_FAIL_AT=configure.desktop {change}");
    let failed = vm.run_with_code(&failing, 4)?;
    // Gentoo can compile for longer than sudo stays unlocked.
    unlock_sudo(vm)?;
    contains(&failed, "--resume")?;
    contains(&failed, "tuxsculpt undo")?;
    let blocked = vm.run_with_code(&format!("sudo {change}"), 3)?;
    contains(&blocked, "unfinished_change")?;
    let output = vm.run(&format!("sudo {change} --resume"))?;
    unlock_sudo(vm)?;
    contains(&output, "\"changed\": true")?;
    vm.run(
        "command -v btop && command -v sway && ! command -v nvim && ! command -v xfce4-session",
    )?;
    vm.run("grep -x after /etc/hostname")?;
    vm.run("! sudo grep -rF planted-password /var/lib/tuxsculpt")?;
    let status = vm.run("sudo tuxsculpt status --json")?;
    contains(&status, "\"files\": []")
}

fn undoes(vm: &mut Vm, system: &System) -> Result<(), String> {
    is_running(vm, system, "greetd")?;
    vm.run("test \"$(uname -n)\" = after")?;
    let plan = vm.run("sudo tuxsculpt undo --dry-run --json")?;
    let limit = if system.has_snapshots {
        "undo_from_snapshot"
    } else {
        "undo_without_snapshot"
    };
    contains(&plan, limit)?;
    vm.run_with_code("sudo tuxsculpt undo --json", 5)?;
    vm.run("sudo tuxsculpt undo --yes --json")?;
    unlock_sudo(vm)
}

fn is_back(vm: &mut Vm, system: &System) -> Result<(), String> {
    is_running(vm, system, "lightdm")?;
    vm.run("test \"$(uname -n)\" = before && command -v nvim && ! command -v btop")?;
    is_like(vm, system, "before")?;
    contains(&vm.run("sudo tuxsculpt status --json")?, "\"files\": []")?;
    if system.is_gentoo() {
        updates(vm)?;
    }
    changes_in_wizard(vm, system)?;
    vm.run("sudo tuxsculpt forget --yes && ! sudo test -e /var/lib/tuxsculpt/state.json")?;
    vm.run_with_code("sudo tuxsculpt status", 3)?;
    Ok(())
}

/// Puts an older package on Gentoo, and gets the newest one back with an upgrade. The distros with
/// releases have their own test.
fn updates(vm: &mut Vm) -> Result<(), String> {
    let find = "ls -d /var/db/pkg/sys-apps/less-[0-9]*";
    vm.run(&format!(
        "new=$({find}) && sudo emerge --quiet --oneshot \"<${{new#/var/db/pkg/}}\" && old=$({find}) && test \"$old\" != \"$new\""
    ))?;
    let plan = vm.run("sudo tuxsculpt system-upgrade --dry-run --json")?;
    contains(&plan, "\"no_way_back\"")?;
    vm.run("test -d \"$old\"")?;
    let result = vm.run("sudo tuxsculpt system-upgrade --yes --json")?;
    unlock_sudo(vm)?;
    contains(&result, "\"reboot_required\": false")?;
    vm.run("! test -d \"$old\" && less --version").map(drop)
}

/// Changes the computer's name in the wizard, which opens without a command.
fn changes_in_wizard(vm: &mut Vm, system: &System) -> Result<(), String> {
    let minute = Duration::from_mins(1);
    vm.run("stty rows 40 cols 120")?;
    vm.begin("sudo TERM=xterm tuxsculpt")?;
    vm.expect(&["Installed:"], minute)?;
    // To the page about the network, whose first question is the name. The wizard only draws what
    // changed, so there are no whole words to wait for.
    let pages = |count: usize| "\t".repeat(count);
    // Gentoo has a page of its own before it.
    let to_network = if system.is_gentoo() { 11 } else { 10 };
    for keys in [&*pages(to_network), "\r", "-tui\r", &pages(11), "\r"] {
        vm.send(keys)?;
        thread::sleep(Duration::from_secs(2));
    }
    vm.expect(&["Type yes to change the system"], minute)?;
    vm.send("yes\n")?;
    let (code, output) = vm.finish(Duration::from_mins(10))?;
    if code != 0 {
        return Err(format!(
            "Changing it in the wizard returned {code}:\n{output}"
        ));
    }
    vm.run("stty -echo cols 500; grep -x before-tui /etc/hostname")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert!(chosen(&["manage-arch"]).is_ok());
        assert!(chosen(&["arch"]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            for is_changed in [false, true] {
                let config = serde_json::from_value(system.config(is_changed)).unwrap();
                let result = tuxsculpt::plan::plan(&config, None, jiff::Zoned::now().date());
                assert!(result.is_ok(), "{}: {result:?}", system.name);
            }
        }
    }
}
