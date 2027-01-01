//! Installs systems with other ways to start, to unlock the disk and to hibernate, and uses them.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{
    AGREE, INSTALL_LIMIT, LABEL, PASSPHRASE, PASSWORD, USER, build, folder, is_unmounted, new_disk,
    prepare, share_login, step, unlock_sudo,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm},
    write,
};

const DISK_BYTES: u64 = 16 << 30;
const KEYFILE: &str = "planted-keyfile-4711";

/// What a system shows after its first start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Test {
    /// These commands work.
    Commands(&'static [&'static str]),
    /// Its recovery key unlocks it. It hibernates, and goes on where it was.
    Hibernates,
    /// A USB stick unlocks it.
    Stick,
    /// It unlocks by itself from its second start on.
    Chip,
    /// GRUB asks for the passphrase, and Linux doesn't ask again.
    EncryptedBoot,
    /// The boot menu starts a snapshot.
    Snapshots,
    /// Its user's home folder only opens with their password. It also has a fixed address, blocks
    /// addresses that guess passwords, and has stricter kernel settings.
    Homes,
}

struct System {
    /// Its disk is named after it.
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    test: Test,
}

const fn system(name: &'static str, distro: &'static str, test: Test) -> System {
    System {
        name,
        distro,
        firmware: Firmware::Uefi,
        test,
    }
}

const IS_SECURE: &str = "sudo bootctl status 2>/dev/null | grep -i 'secure boot: enabled'";
const IS_SIGNED: &str = "sudo sbctl verify";

const STUB: &[&str] = &[
    IS_SECURE,
    IS_SIGNED,
    "grep -F 'quiet splash' /proc/cmdline",
    "systemctl status plymouth-start.service --no-pager | grep -i start",
];

const SIGNED_LOADER: &[&str] = &[
    IS_SECURE,
    IS_SIGNED,
    "sudo pacman -S --noconfirm systemd linux",
    "sudo sbctl verify",
];

const SYSTEMS: [System; 15] = [
    System {
        firmware: Firmware::SetupMode,
        ..system("stub-arch", "arch", Test::Commands(STUB))
    },
    System {
        firmware: Firmware::SetupMode,
        ..system(
            "signed-arch",
            "arch",
            // An update of systemd-boot has to stay signed too.
            Test::Commands(SIGNED_LOADER),
        )
    },
    system("stub-alpine", "alpine", Test::Commands(&["uname -r"])),
    system("refind-arch", "arch", Test::Commands(REFIND)),
    system("refind-debian", "debian", Test::Commands(REFIND)),
    system("refind-fedora", "fedora", Test::Commands(REFIND)),
    system("lvm-arch", "arch", Test::Hibernates),
    system("lvm-debian", "debian", Test::Hibernates),
    system("stick-arch", "arch", Test::Stick),
    system("stick-fedora", "fedora", Test::Stick),
    system("lvm-fedora", "fedora", Test::Chip),
    system("boot-arch", "arch", Test::EncryptedBoot),
    system("snapshots-arch", "arch", Test::Snapshots),
    system("homes-arch", "arch", Test::Homes),
    system("homes-debian", "debian", Test::Homes),
];
const REFIND: &[&str] =
    &["sudo test -s /boot/EFI/refind/refind.conf -o -s /boot/efi/EFI/refind/refind.conf"];

impl System {
    fn image(&self, root: &Path) -> PathBuf {
        root.join(format!("{}.img", self.name))
    }

    fn config(&self) -> Value {
        let mut config = json!({
            "distro": { "name": self.distro },
            "disk": {
                "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                "filesystem": "ext4",
                "swap": { "type": "zram" },
            },
            "boot": { "firmware": "uefi", "timeout_seconds": 1, "kernel_parameters": CONSOLE_PARAMETERS },
            "locale": { "language": "en_US", "timezone": "UTC" },
            "network": { "hostname": "planted-host", "manager": "networkmanager" },
            "users": { "accounts": [{
                "name": USER,
                "admin": true,
                "password": { "secret": "e2e_user" },
                // Alpine's own shell doesn't tell the console when it's ready.
                "login_shell": (self.distro == "alpine").then_some("bash"),
            }] },
        });
        let (loader, _) = self.name.split_once('-').unwrap_or_default();
        config["boot"]["loader"] = match loader {
            "stub" => "efi-stub",
            "refind" => "refind",
            "signed" => "systemd-boot",
            "lvm" if self.distro != "fedora" => "systemd-boot",
            _ => "grub",
        }
        .into();
        if self.firmware == Firmware::SetupMode {
            config["boot"]["secure_boot"] = "sbctl".into();
        }
        // On Alpine, it can't be used.
        if loader == "stub" && self.distro == "arch" {
            config["boot"]["splash"] = true.into();
        }
        let encryption = json!({ "luks": true, "passphrase": { "secret": "e2e_disk" } });
        match self.test {
            Test::Commands(_) => {}
            Test::Hibernates => {
                config["disk"]["lvm"] = true.into();
                config["disk"]["swap"] = json!({ "type": "partition", "size": "3G" });
                config["encryption"] = encryption;
                config["encryption"]["hibernation"] = true.into();
                config["encryption"]["recovery_key"] = true.into();
            }
            Test::Stick => {
                config["encryption"] = encryption;
                config["encryption"]["unlock"] = json!(["passphrase", "keyfile"]);
                config["encryption"]["keyfile"] = json!({ "secret": "e2e_keyfile" });
            }
            Test::Chip => {
                config["disk"]["lvm"] = true.into();
                config["disk"]["swap"] = json!({ "type": "partition", "size": "3G" });
                config["encryption"] = encryption;
                config["encryption"]["unlock"] = json!(["passphrase", "tpm2"]);
            }
            Test::EncryptedBoot => {
                config["encryption"] = encryption;
                config["encryption"]["encrypted_boot"] = true.into();
            }
            Test::Homes => {
                config["encryption"] = json!({ "home": "fscrypt" });
                config["network"]["interfaces"] = json!([{
                    "name": "enp0s2",
                    "dhcp": false,
                    "addresses": ["10.0.2.77/24"],
                    "gateway": "10.0.2.2",
                }]);
                config["network"]["dns"] = json!(["10.0.2.3"]);
                config["security"] = json!({
                    "firewall": "nftables",
                    "fail2ban": true,
                    "hardened_sysctls": true,
                    "ssh": { "enable": true },
                });
            }
            Test::Snapshots => {
                config["disk"]["filesystem"] = "btrfs".into();
                config["disk"]["subvolumes"] = json!([
                    { "name": "@", "mount": "/" },
                    { "name": "@home", "mount": "/home" },
                    { "name": "@log", "mount": "/var/log" },
                ]);
                config["snapshots"] = json!({ "tool": "snapper", "boot_entries": true });
            }
        }
        config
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

/// What a system's machines need. It's deleted at the end, also after a failure. The logs stay.
struct Files(Vec<PathBuf>);

impl Drop for Files {
    fn drop(&mut self) {
        for file in &self.0 {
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

/// A TPM2 chip, which keeps what it knows while the machines that use it stop and start.
struct Chip {
    folder: PathBuf,
    process: Option<Child>,
}

impl Chip {
    /// Turns the chip on for 1 machine, as `swtpm` stops with it.
    fn start(&mut self) -> Result<PathBuf, String> {
        self.stop();
        let socket = self.folder.join("socket");
        let _ = fs::remove_file(&socket);
        let started = Command::new("swtpm")
            .args(["socket", "--tpm2", "--tpmstate"])
            .arg(format!("dir={}", self.folder.display()))
            .arg("--ctrl")
            .arg(format!("type=unixio,path={}", socket.display()))
            .spawn();
        self.process = Some(started.map_err(|error| format!("Couldn't start swtpm: {error}."))?);
        let end = Instant::now() + Duration::from_secs(20);
        while !socket.exists() {
            if Instant::now() > end {
                return Err("swtpm didn't start in time.".to_owned());
            }
            thread::sleep(Duration::from_millis(200));
        }
        Ok(socket)
    }

    fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            // It fails when it stopped with its machine.
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Drop for Chip {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Everything the machines of a system share.
struct Machines<'a> {
    root: &'a Path,
    shared: &'a Path,
    system: &'a System,
    disk: PathBuf,
    chip: Option<Chip>,
}

impl Machines<'_> {
    fn start(&mut self, iso: Option<&Path>, stick: Option<&Path>) -> Result<Vm, String> {
        let live = format!("live-{}", self.system.name);
        let start = format!("start-{}", self.system.name);
        let chip = self.chip.as_mut().map(Chip::start).transpose()?;
        // What the firmware learned in the first start of the new system stays too.
        let has_started = iso.is_none() && self.variables(&start).exists();
        let before = if has_started { &start } else { &live };
        let copy = format!("before-{}", self.system.name);
        if iso.is_none() {
            fs::copy(self.variables(before), self.variables(&copy))
                .map_err(|error| format!("Couldn't copy the firmware's settings: {error}."))?;
        }
        Vm::start(
            self.root,
            &Setup {
                name: if iso.is_some() { &live } else { &start },
                firmware: self.system.firmware,
                same_computer_as: iso.is_none().then_some(copy.as_str()),
                iso,
                network_start: None,
                shared: Some((self.shared, LABEL)),
                usb_stick: None,
                usb_disk: stick,
                has_sata: false,
                disks: std::slice::from_ref(&self.disk),
                has_graphics: false,
                saves_traffic: false,
                tpm2: chip.as_deref(),
                memory: "2G",
            },
        )
    }

    fn variables(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}-variables.fd"))
    }
}

/// Installs the systems in `names`, or all of them, and uses them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = root.join(format!("shared-options-{}", names.join("-")));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    let _shared = Files(vec![shared.clone()]);
    build(&shared)?;
    share_login(&shared)?;
    for system in &systems {
        let path = shared.join(format!("{}.json", system.name));
        write(&path, &format!("{:#}\n", system.config()))?;
    }
    for system in systems {
        let disk = system.image(&root);
        let chip = root.join(format!("chip-{}", system.name));
        let stick = root.join(format!("stick-{}.img", system.name));
        let variables = ["live", "start", "before"]
            .map(|kind| root.join(format!("{kind}-{}-variables.fd", system.name)));
        let files = [disk.clone(), chip.clone(), stick.clone()];
        let _files = Files(files.into_iter().chain(variables).collect());
        new_disk(&disk, DISK_BYTES)?;
        let chip = (system.test == Test::Chip).then_some(chip).map(|folder| {
            fs::create_dir_all(&folder)
                .map_err(|error| format!("Couldn't create a folder: {error}."))?;
            Ok::<_, String>(Chip {
                folder,
                process: None,
            })
        });
        let mut machines = Machines {
            root: &root,
            shared: &shared,
            system,
            disk,
            chip: chip.transpose()?,
        };
        let recovery_key = install(&mut machines, iso)?;
        step(&format!("Starting: {}", system.name));
        check(&mut machines, &stick, recovery_key.as_deref())?;
    }
    Ok("Every option works.".to_owned())
}

/// Installs a system, and returns its recovery key if it has one.
fn install(machines: &mut Machines, iso: &Path) -> Result<Option<String>, String> {
    let name = machines.system.name;
    step(&format!("Installing: {name}"));
    let mut live = machines.start(Some(iso), None)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The live system has 256 MB for tuxsculpt and the tools it installs.
    live.run("mount -o remount,size=1500M /run/archiso/cowspace")?;
    let command = format!(
        "env tuxsculpt_e2e_user={PASSWORD} tuxsculpt_e2e_disk={PASSPHRASE} tuxsculpt_e2e_keyfile={KEYFILE} \
         tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools --json"
    );
    let result = live.run_within(&command, INSTALL_LIMIT);
    if result.is_err()
        && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
    {
        step(&log);
    }
    let output = result?;
    let key = output.split_once("\"recovery_key\": \"");
    let key = key.and_then(|(_, rest)| Some(rest.split_once('"')?.0.to_owned()));
    if let Some(key) = &key {
        // Nothing may keep it.
        live.run(&format!("! grep -rF -- '{key}' /run/tuxsculpt"))?;
    }
    is_unmounted(&mut live)?;
    live.power_off()?;
    Ok(key)
}

fn sign_in(vm: &mut Vm) -> Result<(), String> {
    vm.log_in(USER, Some(PASSWORD))?;
    unlock_sudo(vm)
}

/// How long a system can take to ask for something.
const LIMIT: Duration = Duration::from_mins(5);

/// Creates a USB stick with the keyfile.
fn make_stick(stick: &Path) -> Result<(), String> {
    new_disk(&stick.to_owned(), 64 << 20)?;
    let format = Command::new("mkfs.fat")
        .args(["-n", "TUXSCULPT"])
        .arg(stick)
        .status();
    let copy = format!(
        "printf %s {KEYFILE} | mcopy -i '{}' - ::tuxsculpt.key",
        stick.display()
    );
    let copy = Command::new("sh").args(["-c", &copy]).status();
    if [format, copy]
        .iter()
        .all(|done| done.as_ref().is_ok_and(ExitStatus::success))
    {
        return Ok(());
    }
    Err("Couldn't make the USB stick. It needs dosfstools and mtools.".to_owned())
}

fn hibernates(machines: &mut Machines, key: Option<&str>) -> Result<(), String> {
    let key = key.ok_or("There's no recovery key.")?;
    let mut vm = machines.start(None, None)?;
    vm.unlock(key, LIMIT)?;
    sign_in(&mut vm)?;
    vm.run("echo planted > /dev/shm/planted")?;
    vm.begin("sudo systemctl hibernate; sleep 20; cat /dev/shm/planted")?;
    vm.stops(Duration::from_mins(3))?;
    let mut vm = machines.start(None, None)?;
    vm.unlock(PASSPHRASE, LIMIT)?;
    // The shell from before goes on.
    vm.expect(&["planted"], LIMIT)?;
    vm.expect(&["e2e-ready>"], Duration::from_mins(1))?;
    vm.power_off()
}

fn encrypts_homes(machines: &mut Machines) -> Result<(), String> {
    let mut vm = machines.start(None, None)?;
    sign_in(&mut vm)?;
    for command in [
        "fscrypt status ~ | tee /dev/stderr | grep 'Unlocked: Yes'",
        "echo planted > ~/note && ls -A ~ | grep bashrc",
        "ip -4 address | grep -F 10.0.2.77/24 && ! ip -4 address | grep -F 10.0.2.15",
        LOOKS_UP_NAMES,
        "timeout 60 sh -c 'until sudo fail2ban-client status sshd; do sleep 2; done'",
        "! grep -x 0 /proc/sys/kernel/kptr_restrict",
    ] {
        vm.run(command)?;
    }
    // The password opens it again after a restart.
    vm.power_off()?;
    let mut vm = machines.start(None, None)?;
    sign_in(&mut vm)?;
    vm.run("grep planted ~/note")?;
    vm.power_off()
}

fn check(machines: &mut Machines, stick: &Path, key: Option<&str>) -> Result<(), String> {
    match machines.system.test {
        Test::Commands(commands) => {
            let mut vm = machines.start(None, None)?;
            sign_in(&mut vm)?;
            for command in commands {
                vm.run(command)?;
            }
            vm.power_off()?;
            // Once more, after what the commands changed.
            let mut vm = machines.start(None, None)?;
            sign_in(&mut vm)?;
            vm.power_off()
        }
        Test::Hibernates => hibernates(machines, key),
        Test::Stick => {
            let mut vm = machines.start(None, None)?;
            vm.unlock(PASSPHRASE, LIMIT)?;
            sign_in(&mut vm)?;
            vm.power_off()?;
            make_stick(stick)?;
            // Nobody types the passphrase.
            let mut vm = machines.start(None, Some(stick))?;
            sign_in(&mut vm)?;
            vm.power_off()
        }
        Test::Chip => {
            let mut vm = machines.start(None, None)?;
            vm.unlock(PASSPHRASE, LIMIT)?;
            sign_in(&mut vm)?;
            vm.run("timeout 120 sh -c 'while sudo test -e /etc/cryptsetup-keys.d/tuxsculpt-enroll.key; do sleep 2; done'")?;
            vm.run("! systemctl is-failed tuxsculpt-enroll-tpm2.service")?;
            vm.power_off()?;
            let mut vm = machines.start(None, None)?;
            // Nobody types anything.
            sign_in(&mut vm)?;
            vm.power_off()
        }
        Test::EncryptedBoot => {
            let mut vm = machines.start(None, None)?;
            vm.expect(&["nter passphrase"], LIMIT)?;
            thread::sleep(Duration::from_secs(1));
            vm.send(&format!("{PASSPHRASE}\r"))?;
            sign_in(&mut vm)?;
            vm.run("sudo cryptsetup status root | grep LUKS2 && findmnt --target /boot --noheadings --output SOURCE | grep mapper")?;
            vm.power_off()
        }
        Test::Homes => encrypts_homes(machines),
        Test::Snapshots => {
            let mut vm = machines.start(None, None)?;
            sign_in(&mut vm)?;
            vm.run("sudo snapper create --description planted && sudo sh -c 'echo new > /after-snapshot'")?;
            vm.run("timeout 90 sh -c 'until sudo grep -q planted /boot/grub/grub-btrfs.cfg; do sleep 2; done'")?;
            // Snapshots are in a menu inside of another one, which nobody is there to open.
            let menu = vm.run("sudo cat /boot/grub/grub-btrfs.cfg | tee /dev/stderr")?;
            let first = menu
                .lines()
                .find(|line| line.trim_start().starts_with("linux"));
            let first = first.ok_or("The menu has no snapshot to start.")?;
            let entry = menu.split("menuentry ").find(|entry| entry.contains(first));
            let entry =
                entry.and_then(|entry| Some(entry.split_once('{')?.1.split_once("\n    }")?.0));
            let entry = entry.ok_or("The menu's entry has another form now.")?;
            vm.run(&format!(
                "sudo tee /boot/grub/grub.cfg > /dev/null <<'END'\nset timeout=0\nmenuentry snapshot {{{entry}\n}}\nEND\ntrue"
            ))?;
            vm.power_off()?;
            let mut vm = machines.start(None, None)?;
            sign_in(&mut vm)?;
            vm.run("grep -F .snapshots /proc/cmdline && test ! -e /after-snapshot")?;
            vm.power_off()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_has_a_valid_config() {
        for system in &SYSTEMS {
            let config = serde_json::from_value(system.config()).unwrap();
            let problems =
                tuxsculpt::validate::validate(&config, None, jiff::civil::date(2026, 9, 1));
            let errors: Vec<_> = problems
                .iter()
                .filter(|problem| problem.is_error())
                .collect();
            assert!(errors.is_empty(), "{}: {errors:#?}", system.name);
        }
    }

    #[test]
    fn misspelled_names_are_refused() {
        assert!(chosen(&["stub-arhc"]).is_err());
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
    }
}
