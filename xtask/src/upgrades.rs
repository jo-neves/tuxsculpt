//! Installs older releases of the distros in virtual machines, brings them up to date after an
//! update of `tuxsculpt`, upgrades them to the newest release, and checks each result.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    e2e::{
        AGREE, LABEL, PASSWORD, USER, contains, folder, is_unmounted, new_disk, prepare, secrets,
        share_login, step, write,
    },
    kernels::unlock_sudo,
    manage::build_static,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm},
};

const DISK_BYTES: u64 = 24 << 30;
const MEMORY: &str = "3G";
/// How long downloading and installing every package of a release may take.
const UPGRADE_TIME: Duration = Duration::from_hours(1);
/// Where the shared folder is on an installed system.
const TOOLS: &str = "/mnt/shared";
const STATE: &str = "/var/lib/tuxsculpt/state.json";

/// A system to install and upgrade.
struct System {
    name: &'static str,
    distro: &'static str,
    from: &'static str,
    to: &'static str,
    filesystem: &'static str,
    /// Undoing the upgrade goes back to a snapshot. Without them it's refused.
    has_snapshots: bool,
    /// The package of the font in the config.
    font: &'static str,
    /// Installs the package `tree`, and the programs that an upgrade asks for.
    adds_tree: &'static str,
    /// Removes the package that follows it.
    removes: &'static str,
    /// Lists the installed packages, 1 per line and without versions.
    packages: &'static str,
    /// The file with the address of the repo in the config, which names the release.
    repo_file: Option<&'static str>,
    /// How that file names the new release.
    repo_release: &'static str,
}

const APT_PACKAGES: &str = "dpkg-query --show --showformat '${Package}\\n'";

const SYSTEMS: [System; 4] = [
    System {
        name: "upgrade-debian",
        distro: "debian",
        from: "12",
        to: "13",
        filesystem: "ext4",
        has_snapshots: false,
        font: "fonts-inter",
        adds_tree: "apt-get install --no-install-recommends --yes tree curl gpg gpg-agent",
        removes: "apt-get purge --yes",
        packages: APT_PACKAGES,
        repo_file: Some("/etc/apt/sources.list.d/tuxsculpt-docker.sources"),
        repo_release: "trixie",
    },
    System {
        name: "upgrade-ubuntu",
        distro: "ubuntu",
        from: "24.04",
        to: "26.04",
        filesystem: "ext4",
        has_snapshots: false,
        font: "fonts-inter",
        adds_tree: "apt-get install --no-install-recommends --yes tree curl gpg gpg-agent fdisk",
        removes: "apt-get purge --yes",
        packages: APT_PACKAGES,
        repo_file: Some("/etc/apt/sources.list.d/tuxsculpt-docker.sources"),
        repo_release: "resolute",
    },
    System {
        name: "upgrade-fedora",
        distro: "fedora",
        from: "44",
        to: "45",
        filesystem: "btrfs",
        has_snapshots: true,
        font: "rsms-inter-fonts",
        adds_tree: "dnf install --assumeyes tree",
        removes: "dnf remove --assumeyes",
        packages: "rpm -qa --queryformat '%{NAME}\\n'",
        repo_file: None,
        repo_release: "45",
    },
    System {
        name: "upgrade-alpine",
        distro: "alpine",
        from: "3.24",
        to: "3.25",
        filesystem: "ext4",
        has_snapshots: false,
        font: "font-inter",
        adds_tree: "apk add tree sfdisk",
        removes: "apk del",
        packages: "apk info",
        repo_file: Some("/etc/apk/repositories"),
        repo_release: "v3.25",
    },
];

impl System {
    fn is_alpine(&self) -> bool {
        self.distro == "alpine"
    }

    fn config(&self) -> Value {
        let snapshots = self.has_snapshots.then(|| json!({ "tool": "snapper" }));
        let repos: &[&str] = if self.is_alpine() { &[] } else { &["docker"] };
        // Alpine's own shell doesn't tell the console when it's ready.
        let shell = self.is_alpine().then_some("bash");
        json!({
            "distro": { "name": self.distro, "release": self.from },
            "disk": {
                "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                "filesystem": self.filesystem,
                "swap": { "type": "zram" },
            },
            "snapshots": snapshots,
            "boot": {
                "loader": "grub",
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "UTC" },
            "network": { "hostname": "upgraded", "manager": "networkmanager" },
            "fonts": { "families": ["inter"] },
            "package_management": { "third_party_repos": repos },
            "users": { "accounts": [{
                "name": USER,
                "admin": true,
                "password": { "secret": "e2e_user" },
                "login_shell": shell,
            }] },
        })
    }
}

/// Refuses a misspelled name, which would otherwise check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<&'static System>, String> {
    let is_known = |name: &str| SYSTEMS.iter().any(|system| system.name == name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no system named \"{name}\"."));
    }
    let is_chosen = |system: &&System| names.is_empty() || names.contains(&system.name);
    Ok(SYSTEMS.iter().filter(is_chosen).collect())
}

/// Installs the systems in `names`, or all of them, and upgrades them. `previous` is the
/// `tuxsculpt` of an earlier release, which then installs them.
pub(crate) fn run(iso: &Path, previous: Option<&Path>, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, previous, &systems)?;
    for system in systems {
        install(&root, iso, &shared, system)?;
        upgrades(&root, &shared, system, previous.is_some())?;
    }
    Ok("Every migration and upgrade works.".to_owned())
}

/// Upgrades copies of the systems that the last run installed.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, None, &systems)?;
    for system in systems {
        upgrades(&root, &shared, system, false)?;
    }
    Ok("Every migration and upgrade works.".to_owned())
}

/// Creates the folder that the machines see, with a `tuxsculpt` that runs on every distro.
fn share(root: &Path, previous: Option<&Path>, systems: &[&System]) -> Result<PathBuf, String> {
    // Other runs have their own, because a machine that's running can't see its files change.
    let names: Vec<_> = systems.iter().map(|system| system.name).collect();
    let shared = root.join(format!("shared-{}", names.join("-")));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    let new = build_static(false)?;
    for (from, name) in [
        (previous.unwrap_or(&new), "tuxsculpt"),
        (&new, "tuxsculpt-new"),
    ] {
        fs::copy(from, shared.join(name))
            .map_err(|error| format!("Couldn't copy {}: {error}.", from.display()))?;
    }
    share_login(&shared)?;
    for system in systems {
        let config = format!("{:#}\n", system.config());
        write(&shared.join(format!("{}.json", system.name)), &config)?;
    }
    Ok(shared)
}

fn machine(root: &Path, shared: &Path, disk: &Path, iso: Option<&Path>) -> Result<Vm, String> {
    // The file's name is the disk's serial number, which the config has.
    let name = disk.file_stem().unwrap_or_default().to_string_lossy();
    let live = format!("live-{name}");
    let start = format!("start-{name}");
    Vm::start(
        root,
        &Setup {
            name: if iso.is_some() { &live } else { &start },
            firmware: Firmware::Uefi,
            same_computer_as: iso.is_none().then_some(&live),
            iso,
            network_start: None,
            shared: Some((shared, LABEL)),
            usb_stick: None,
            usb_disk: None,
            has_sata: false,
            disks: &[disk.to_owned()],
            has_graphics: false,
            saves_traffic: false,
            memory: MEMORY,
        },
    )
}

fn install(root: &Path, iso: &Path, shared: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    step(&format!("Installing: {name}"));
    let disk = root.join(format!("{name}.img"));
    new_disk(&disk, DISK_BYTES)?;
    let mut live = machine(root, shared, &disk, Some(iso))?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=1500M /run/archiso/cowspace")?;
    let command = format!(
        "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
        secrets()
    );
    let result = live.run(&command);
    if result.is_err()
        && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
    {
        step(&log);
    }
    result?;
    is_unmounted(&mut live)?;
    live.power_off()
}

/// Starts an installed system and signs in.
fn signs_in(root: &Path, shared: &Path, disk: &Path) -> Result<Vm, String> {
    let mut vm = machine(root, shared, disk, None)?;
    vm.log_in(USER, Some(PASSWORD))?;
    unlock_sudo(&mut vm)?;
    vm.run(LOOKS_UP_NAMES)?;
    vm.run(&format!(
        "sudo mkdir -p {TOOLS} && sudo mount -o ro /dev/disk/by-label/{LABEL} {TOOLS} && \
         sudo install -D -m 755 {TOOLS}/tuxsculpt-new /usr/local/bin/tuxsculpt"
    ))?;
    Ok(vm)
}

/// Runs a command that installs a whole release, which can take longer than others may.
fn takes_long(vm: &mut Vm, command: &str) -> Result<String, String> {
    vm.begin(command)?;
    let result = match vm.finish(UPGRADE_TIME)? {
        (0, output) => Ok(output),
        (code, output) => Err(format!("\"{command}\" ended with {code}:\n{output}")),
    };
    unlock_sudo(vm)?;
    result
}

fn upgrades(
    root: &Path,
    shared: &Path,
    system: &System,
    is_from_previous: bool,
) -> Result<(), String> {
    let name = system.name;
    let copies = root.join("changed");
    fs::create_dir_all(&copies).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    let disk = copies.join(format!("{name}.img"));
    fs::copy(root.join(format!("{name}.img")), &disk)
        .map_err(|error| format!("Couldn't copy {}: {error}.", disk.display()))?;

    step(&format!("Bringing it up to date: {name}"));
    let mut vm = signs_in(root, shared, &disk)?;
    let result = if is_from_previous {
        // Whether this version changed anything is up to the release.
        vm.run("sudo tuxsculpt migrate --yes --json").map(drop)
    } else {
        migrates(&mut vm, system)
    };
    explain(&mut vm, result)?;
    let result = is_unchanged(&mut vm, system, system.from);
    explain(&mut vm, result)?;

    step(&format!("Upgrading: {name}"));
    let result = upgrade(&mut vm, system);
    explain(&mut vm, result)?;
    if system.distro == "fedora" {
        // The machine ends at each restart: into the upgrade, and after it.
        vm.begin("sudo systemctl reboot")?;
        vm.stops(Duration::from_mins(5))?;
        machine(root, shared, &disk, None)?.stops(UPGRADE_TIME)?;
        vm = signs_in(root, shared, &disk)?;
        let result = takes_long(&mut vm, "sudo tuxsculpt apply --resume --yes --json").map(drop);
        explain(&mut vm, result)?;
    }
    vm.power_off()?;

    step(&format!("Checking the new release: {name}"));
    let mut vm = signs_in(root, shared, &disk)?;
    let result = is_upgraded(&mut vm, system);
    explain(&mut vm, result)?;
    let result = goes_back(&mut vm, system);
    explain(&mut vm, result)?;
    vm.power_off()?;
    if system.has_snapshots {
        let mut vm = signs_in(root, shared, &disk)?;
        let result = is_unchanged(&mut vm, system, system.from);
        explain(&mut vm, result)?;
        vm.power_off()?;
    }
    Ok(())
}

/// Shows the log of the last change when a check failed.
fn explain(vm: &mut Vm, result: Result<(), String>) -> Result<(), String> {
    let log = "sudo sh -c 'cd /var/lib/tuxsculpt/changes && \
               tail -c 8000 $(ls -t */tuxsculpt.log | head -1) < /dev/null'";
    if result.is_err()
        && vm.begin(log).is_ok()
        && let Ok((_, log)) = vm.finish(Duration::from_secs(20))
    {
        step(&log);
    }
    result
}

/// Pretends that an older `tuxsculpt` installed the system, when the font still was the package
/// `tree`, and brings it up to date.
fn migrates(vm: &mut Vm, system: &System) -> Result<(), String> {
    let System {
        name,
        font,
        adds_tree,
        removes,
        packages,
        ..
    } = system;
    takes_long(vm, &format!("sudo {adds_tree} && sudo {removes} {font}"))?;
    vm.run(&format!(
        "sudo sed -i -E 's/\"{font}\"/\"tree\"/; s/\"catalog_version\": [0-9]+/\"catalog_version\": 0/; \
         s/\"version\": \"[0-9.]+\"/\"version\": \"0.9.0\"/' {STATE}"
    ))?;
    vm.run(&format!("sudo cp {STATE} ~/old.json"))?;

    let apply = format!("sudo tuxsculpt apply -c {TOOLS}/{name}.json --yes --json");
    contains(&vm.run_with_code(&apply, 6)?, "\"needs_migration\"")?;
    let status = vm.run("sudo tuxsculpt status --json")?;
    contains(&status, "\"needs_migration\": true")?;
    let plan = vm.run("sudo tuxsculpt migrate --dry-run --json")?;
    contains(&plan, font)?;
    contains(&plan, "\"tree\"")?;
    vm.run(&format!("sudo cmp {STATE} ~/old.json"))?;

    takes_long(vm, "sudo tuxsculpt migrate --yes --json")?;
    vm.run("sudo cmp /var/lib/tuxsculpt/backups/state.0.9.0.json ~/old.json")?;
    vm.run(&format!("{packages} | grep -x {font}"))?;
    vm.run(&format!("! {packages} | grep -x tree"))?;
    let status = vm.run("sudo tuxsculpt status --json")?;
    contains(&status, "\"needs_migration\": false")
}

/// Checks that the system is `release`, and that the config with it has nothing to change.
fn is_unchanged(vm: &mut Vm, system: &System, release: &str) -> Result<(), String> {
    let name = system.name;
    vm.run(&format!(
        "grep -E '^VERSION_ID=\"?{}[.0-9]*\"?$' /etc/os-release",
        release.replace('.', "\\.")
    ))?;
    vm.run(&format!(
        "sed 's/\"release\": \"[0-9.]*\"/\"release\": \"{release}\"/' {TOOLS}/{name}.json > ~/now.json"
    ))?;
    let result = vm.run("sudo tuxsculpt apply -c ~/now.json --yes --json")?;
    contains(&result, "\"changed\": false")
}

fn upgrade(vm: &mut Vm, system: &System) -> Result<(), String> {
    let plan = vm.run("sudo tuxsculpt system-upgrade --dry-run --json")?;
    contains(&plan, "\"upgrade.prepare\"")?;
    contains(&plan, &format!("\"{}\"", system.to))?;
    let result = takes_long(vm, "sudo tuxsculpt system-upgrade --yes --json")?;
    let needs_restart = system.distro == "fedora";
    contains(&result, &format!("\"reboot_required\": {needs_restart}"))
}

/// Checks that everything belongs to the new release, and that the system started completely.
fn is_upgraded(vm: &mut Vm, system: &System) -> Result<(), String> {
    is_unchanged(vm, system, system.to)?;
    if let Some(file) = system.repo_file {
        vm.run(&format!("grep {} {file}", system.repo_release))?;
    }
    vm.run(&format!("{} | grep -x {}", system.packages, system.font))?;
    // Debian recommends it, but no install has it.
    vm.run(&format!(
        "! {} | grep -E '^(exim4|postfix)'",
        system.packages
    ))?;
    let again = vm.run("sudo tuxsculpt system-upgrade --yes --json")?;
    contains(&again, "\"changed\": false")?;
    if system.is_alpine() {
        return vm
            .run("! sudo rc-status --all | grep -E 'crashed|inactive'")
            .map(drop);
    }
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")
}

/// Undoes the upgrade, or checks that it's refused when nothing can.
fn goes_back(vm: &mut Vm, system: &System) -> Result<(), String> {
    let undo = "sudo tuxsculpt undo --yes --json";
    if system.has_snapshots {
        return takes_long(vm, undo).map(drop);
    }
    contains(&vm.run_with_code(undo, 3)?, "\"needs_snapshot\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert_eq!(chosen(&["upgrade-debian"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
        assert!(chosen(&["debian"]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            let config = serde_json::from_value::<tuxsculpt::config::Config>(system.config());
            assert!(config.is_ok(), "{}: {:?}", system.name, config.err());
        }
    }
}
