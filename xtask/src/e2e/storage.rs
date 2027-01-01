//! Reinstalls systems in virtual machines and checks that the kept files are the same, and starts
//! systems on 2 disks with either one removed.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    AGREE, INSTALL_LIMIT, LABEL, PASSPHRASE, PASSWORD, USER, build, folder, is_unmounted, new_disk,
    prepare, secrets, share_login, step, unlock_sudo,
    vm::{CONSOLE_PARAMETERS, Firmware, Setup, Vm},
    write,
};

const DISK_BYTES: u64 = 16 << 30;
const MEMORY: &str = "2G";
/// Compiling a large Rust program, such as Starship, takes more than others need to install.
const GENTOO_MEMORY: &str = "4G";
/// Someone who had an account before, and whose ID comes before that of [`USER`].
const FIRST: &str = "plantedfirst";
/// Someone who's new on the reinstalled system.
const NEW: &str = "plantednew";

/// What a system is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Test {
    /// Reinstall it, and keep `/home`.
    Keep {
        /// `/home` is a partition instead of a btrfs subvolume.
        on_partition: bool,
        encrypted: bool,
        /// The distro that replaces the first one.
        then: &'static str,
    },
    /// Start it with either disk removed.
    Mirror { encrypted: bool },
}

struct System {
    /// Its disks are named after it.
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    test: Test,
}

const fn keep(
    name: &'static str,
    distros: [&'static str; 2],
    on_partition: bool,
    encrypted: bool,
) -> System {
    let [distro, then] = distros;
    System {
        name,
        distro,
        firmware: Firmware::Uefi,
        test: Test::Keep {
            on_partition,
            encrypted,
            then,
        },
    }
}

const fn mirror(
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    encrypted: bool,
) -> System {
    System {
        name,
        distro,
        firmware,
        test: Test::Mirror { encrypted },
    }
}

const SYSTEMS: [System; 11] = [
    keep("keep-subvolume", ["arch", "arch"], false, false),
    keep("keep-subvolume-luks", ["fedora", "debian"], false, true),
    keep("keep-partition", ["debian", "arch"], true, true),
    keep("keep-home-alpine", ["arch", "alpine"], true, true),
    keep("keep-home-gentoo", ["arch", "gentoo"], true, true),
    mirror("mirror-arch", "arch", Firmware::Uefi, true),
    mirror("mirror-arch-bios", "arch", Firmware::Bios, false),
    mirror("mirror-debian", "debian", Firmware::Uefi, false),
    mirror("mirror-fedora", "fedora", Firmware::Uefi, false),
    mirror("mirror-alpine", "alpine", Firmware::Uefi, false),
    mirror("mirror-gentoo", "gentoo", Firmware::Uefi, true),
];

impl System {
    fn memory(&self) -> &'static str {
        let distro = match self.test {
            Test::Keep { then, .. } => then,
            Test::Mirror { .. } => self.distro,
        };
        if distro == "gentoo" {
            GENTOO_MEMORY
        } else {
            MEMORY
        }
    }

    fn is_encrypted(&self) -> bool {
        match self.test {
            Test::Keep { encrypted, .. } | Test::Mirror { encrypted } => encrypted,
        }
    }

    fn disks(&self) -> Vec<String> {
        match self.test {
            Test::Keep { .. } => vec![self.name.to_owned()],
            Test::Mirror { .. } => ["a", "b"]
                .map(|disk| format!("{}-{disk}", self.name))
                .into(),
        }
    }

    fn images(&self, root: &Path) -> Vec<PathBuf> {
        let disks = self.disks().into_iter();
        disks.map(|disk| root.join(format!("{disk}.img"))).collect()
    }

    /// Returns the config of the first install.
    fn config(&self) -> Value {
        let ids: Vec<_> = self
            .disks()
            .iter()
            .map(|disk| format!("/dev/disk/by-id/virtio-{disk}"))
            .collect();
        let disk = match self.test {
            Test::Mirror { .. } => json!({ "raid": { "level": "raid1", "disks": ids } }),
            Test::Keep {
                on_partition: true, ..
            } => json!({ "scheme": "manual", "partitions": [
                { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "512M" },
                { "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" },
                { "action": "create", "mount": "/", "filesystem": "ext4", "size": "10G" },
                { "action": "create", "mount": "/home", "filesystem": "ext4" },
            ] }),
            Test::Keep { .. } => json!({ "filesystem": "btrfs", "subvolumes": [
                { "name": "@", "mount": "/" },
                { "name": "old-home", "mount": "/home" },
                { "name": "@log", "mount": "/var/log" },
            ] }),
        };
        let mut config = self.shared_config(self.distro, &[FIRST, USER]);
        merge(&mut config, json!({ "disk": disk }));
        merge(&mut config, json!({ "disk": { "target": ids[0] } }));
        config
    }

    /// Returns the config of the reinstall, if there's one. Its users are in another order.
    fn next_config(&self) -> Option<Value> {
        let Test::Keep {
            on_partition, then, ..
        } = self.test
        else {
            return None;
        };
        let mut config = self.shared_config(then, &[NEW, USER, FIRST]);
        let filesystem = if on_partition { "ext4" } else { "btrfs" };
        merge(
            &mut config,
            json!({
                "disk": {
                    "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                    "keep": ["/home"],
                    "filesystem": filesystem,
                },
                // Gentoo doesn't package every part of the one for zsh.
                "shell": { "profile": if then == "gentoo" { "fish-friendly" } else { "modern-zsh" } },
            }),
        );
        Some(config)
    }

    fn shared_config(&self, distro: &str, users: &[&str]) -> Value {
        // Alpine's own shell doesn't tell the console when it's ready.
        let shell = (distro == "alpine").then_some("bash");
        let accounts: Vec<_> = users
            .iter()
            .map(|user| {
                json!({
                    "name": user,
                    "admin": *user == USER,
                    "password": { "secret": "e2e_user" },
                    "login_shell": shell,
                })
            })
            .collect();
        let encryption = self
            .is_encrypted()
            .then(|| json!({ "luks": true, "passphrase": { "secret": "e2e_disk" } }));
        let firmware = match self.firmware {
            Firmware::Bios => "bios",
            Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => "uefi",
        };
        json!({
            "distro": { "name": distro },
            "gentoo": (distro == "gentoo").then(|| json!({
                "accept_licenses": ["@BINARY-REDISTRIBUTABLE"],
            })),
            "disk": { "swap": { "type": "zram" } },
            "encryption": encryption,
            "boot": {
                "loader": "grub",
                "firmware": firmware,
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "UTC" },
            "network": { "hostname": "planted-host", "manager": "networkmanager" },
            "users": { "accounts": accounts },
        })
    }
}

fn merge(config: &mut Value, changes: Value) {
    let (Value::Object(config), Value::Object(changes)) = (&mut *config, &changes) else {
        *config = changes;
        return;
    };
    for (name, value) in changes {
        merge(config.entry(name).or_insert(Value::Null), value.clone());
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

/// The files and folders of a system's machines. They're deleted at the end, also after a failure,
/// because each disk takes gigabytes. The logs stay.
struct Files(Vec<PathBuf>);

impl Files {
    /// Creates the disks of a system.
    fn new(root: &Path, system: &System) -> Result<Self, String> {
        let machines = ["live", "start"].into_iter();
        let variables =
            machines.map(|kind| root.join(format!("{kind}-{}-variables.fd", system.name)));
        let images = system.images(root);
        let files = Self(images.iter().cloned().chain(variables).collect());
        for image in &images {
            new_disk(image, DISK_BYTES)?;
        }
        Ok(files)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        for file in &self.0 {
            // A computer with BIOS has no variables.
            let deleted = match fs::metadata(file) {
                Err(_) => Ok(()),
                Ok(found) if found.is_dir() => fs::remove_dir_all(file),
                Ok(_) => fs::remove_file(file),
            };
            if let Err(error) = deleted {
                step(&format!("Couldn't delete {}: {error}.", file.display()));
            }
        }
    }
}

/// Installs the systems in `names`, or all of them, and checks them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, &systems)?;
    let _shared = Files(vec![shared.clone()]);
    for system in systems {
        let _files = Files::new(&root, system)?;
        install(&root, iso, &shared, system, "first", "")?;
        match system.test {
            Test::Keep { .. } => keeps_home(&root, iso, &shared, system)?,
            Test::Mirror { .. } => starts_with_either_disk(&root, iso, &shared, system)?,
        }
    }
    Ok("Every kept folder and every mirror works.".to_owned())
}

/// Creates the folder that the machines see.
fn share(root: &Path, systems: &[&System]) -> Result<PathBuf, String> {
    // Other runs have their own, because a machine can't see its files change.
    let names: Vec<_> = systems.iter().map(|system| system.name).collect();
    let shared = root.join(format!("shared-{}", names.join("-")));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    share_login(&shared)?;
    for system in systems {
        let configs = [
            ("first", Some(system.config())),
            ("next", system.next_config()),
        ];
        for (name, config) in configs {
            let Some(config) = config else { continue };
            let path = shared.join(format!("{}-{name}.json", system.name));
            write(&path, &format!("{config:#}\n"))?;
        }
    }
    Ok(shared)
}

fn machine(
    root: &Path,
    shared: &Path,
    system: &System,
    iso: Option<&Path>,
    disks: &[PathBuf],
) -> Result<Vm, String> {
    let live = format!("live-{}", system.name);
    let start = format!("start-{}", system.name);
    Vm::start(
        root,
        &Setup {
            name: if iso.is_some() { &live } else { &start },
            firmware: system.firmware,
            same_computer_as: iso.is_none().then_some(&live),
            iso,
            network_start: None,
            shared: Some((shared, LABEL)),
            usb_stick: None,
            usb_disk: None,
            has_sata: false,
            disks,
            has_graphics: false,
            saves_traffic: false,
            tpm2: None,
            memory: system.memory(),
        },
    )
}

/// Installs the config `name` of a system. The plan has to say `expected`.
fn install(
    root: &Path,
    iso: &Path,
    shared: &Path,
    system: &System,
    name: &str,
    expected: &str,
) -> Result<(), String> {
    let config = format!("{}-{name}.json", system.name);
    step(&format!("Installing: {config}"));
    let mut live = machine(root, shared, system, Some(iso), &system.images(root))?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The live system has 256 MB for tuxsculpt and the tools it installs.
    live.run("mount -o remount,size=1500M /run/archiso/cowspace")?;
    let secrets = secrets();
    live.run(&format!(
        "{secrets} tuxsculpt plan -c {config} | tee plan.txt; grep -F '{expected}' plan.txt"
    ))?;
    let command = format!("{secrets} tuxsculpt apply -c {config} {AGREE} --auto-install-tools");
    let result = live.run_within(&command, INSTALL_LIMIT);
    if result.is_err()
        && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
    {
        step(&log);
    }
    result?;
    // Otherwise a disk that's removed later would miss what was still being copied.
    live.run(
        "for array in /dev/md[0-9]*; do test ! -b $array || mdadm --wait $array || true; done",
    )?;
    is_unmounted(&mut live)?;
    live.power_off()
}

/// Starts an installed system from `disks`, and signs in with administrator access.
fn signs_in(root: &Path, shared: &Path, system: &System, disks: &[PathBuf]) -> Result<Vm, String> {
    let mut vm = machine(root, shared, system, None, disks)?;
    if system.is_encrypted() {
        vm.unlock(PASSPHRASE, Duration::from_mins(5))?;
    }
    vm.log_in(USER, Some(PASSWORD))?;
    unlock_sudo(&mut vm)?;
    Ok(vm)
}

/// Lists the files that were there before the reinstall, with what they hold and who owns them.
fn kept_files(vm: &mut Vm) -> Result<String, String> {
    vm.run(&format!(
        "sudo sh -c 'cd /home && for file in $(cat {USER}/list); do \
         stat -c \"%n %u %g %a %Y\" $file; test ! -f $file || sha256sum $file; done'"
    ))
}

fn keeps_home(root: &Path, iso: &Path, shared: &Path, system: &System) -> Result<(), String> {
    step(&format!("Leaving files in /home: {}", system.name));
    let disks = system.images(root);
    let mut vm = signs_in(root, shared, system, &disks)?;
    for command in [
        "mkdir -p Documents .config && head -c 5000000 /dev/urandom > Documents/photo",
        "chmod 600 Documents/photo && ln -s Documents/photo link",
        "echo 'alias planted=true' | tee .zshrc >> .bashrc && echo planted > .config/starship.toml",
        &format!("sudo sh -c 'echo planted > /home/{FIRST}/note; echo old > /old-system'"),
        &format!("sudo chown {FIRST}: /home/{FIRST}/note"),
        &format!(
            "sudo sh -c 'cd /home && find {USER} {FIRST} \\( -name photo -o -name link -o -name note \
             -o -name .bashrc -o -name .zshrc -o -name starship.toml -o -name Documents \\) | sort' > /tmp/list \
             && cp /tmp/list list && cat list"
        ),
    ] {
        vm.run(command)?;
    }
    let before = kept_files(&mut vm)?;
    for name in ["photo", "note", ".zshrc", "starship.toml"] {
        if !before.contains(name) {
            return Err(format!("{name} isn't in /home:\n{before}"));
        }
    }
    vm.power_off()?;

    install(root, iso, shared, system, "next", "/home")?;
    step(&format!("Checking the files in /home: {}", system.name));
    let mut vm = signs_in(root, shared, system, &disks)?;
    let after = kept_files(&mut vm)?;
    if before != after {
        return Err(format!("/home changed. Before:\n{before}\nAfter:\n{after}"));
    }
    for check in [
        "test ! -e /old-system && mountpoint /home",
        // They're the user's own again.
        "test -O Documents/photo && test -G Documents/photo && cat Documents/photo > /dev/null",
        &format!("test $(sudo stat -c %U /home/{FIRST}/note) = {FIRST}"),
        &format!("test $(sudo stat -c %U /home/{NEW}) = {NEW}"),
    ] {
        vm.run(check)?;
    }
    vm.power_off()
}

fn starts_with_either_disk(
    root: &Path,
    iso: &Path,
    shared: &Path,
    system: &System,
) -> Result<(), String> {
    let disks = system.images(root);
    step(&format!("Starting with both disks: {}", system.name));
    let mut vm = signs_in(root, shared, system, &disks)?;
    vm.run("cat /proc/mdstat && grep -F '[UU]' /proc/mdstat && ! grep -F _ /proc/mdstat")?;
    vm.power_off()?;
    step(&format!("Repairing the bootloader: {}", system.name));
    let mut live = machine(root, shared, system, Some(iso), &disks)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    live.run(&format!(
        "tuxsculpt_disk_passphrase={PASSPHRASE} tuxsculpt rescue --fix bootloader --yes"
    ))?;
    live.power_off()?;
    for (index, disk) in disks.iter().enumerate() {
        step(&format!(
            "Starting with only disk {}: {}",
            index + 1,
            system.name
        ));
        let mut vm = signs_in(root, shared, system, std::slice::from_ref(disk))?;
        vm.run("grep -E '\\[(U_|_U)\\]' /proc/mdstat")?;
        // Without its own array, updates of the kernel would end up in the root filesystem.
        vm.run("! grep -q ' /boot ' /etc/fstab || mountpoint /boot")?;
        vm.run("sudo touch /planted /boot/planted")?;
        vm.power_off()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert!(chosen(&["mirror-arhc"]).is_err());
        assert_eq!(chosen(&["mirror-arch"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
    }

    #[test]
    fn the_disks_are_deleted_after_use() {
        let folder = tempfile::tempdir().unwrap();
        let mut files = Files::new(folder.path(), &SYSTEMS[5]).unwrap();
        let shared = folder.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("tuxsculpt"), "").unwrap();
        files.0.push(shared);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 3);
        drop(files);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            // Longer ones are cut off in the names of a machine's disks.
            assert!(system.disks().iter().all(|disk| disk.len() <= 20));
            for config in [Some(system.config()), system.next_config()]
                .into_iter()
                .flatten()
            {
                let parsed: Result<tuxsculpt::config::Config, _> = serde_json::from_value(config);
                parsed.unwrap_or_else(|error| panic!("{}: {error}", system.name));
            }
        }
    }
}
