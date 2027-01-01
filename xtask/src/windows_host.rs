//! Runs `tuxsculpt` in Windows, in a virtual machine: it makes a USB stick, and installs Linux next to
//! Windows by restarting.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    e2e::{
        PASSWORD, USER, contains,
        dual_boot::{MAX_RESTARTS, copy, disk, install_windows},
        folder, new_disk, step,
        vm::{CONSOLE_PARAMETERS, Firmware, Setup, Vm},
        write,
    },
    toolbox::{HOST, Server, Variant, port, results},
};

/// The disk with only Windows.
const WINDOWS: &str = "windows-host";
const HOSTNAME: &str = "planted-host";
const STICK_BYTES: u64 = 2 << 30;
/// What Windows prints on the serial port before the exit code of its script's last command.
const DONE: &str = "windows-result:";
/// What it prints when it starts again after the script.
const RUNNING: &str = "windows-is-back";

/// A test, and what Windows runs in it.
struct Test {
    name: &'static str,
    /// Lines of a batch file. The last one's exit code counts.
    script: &'static str,
    run: fn(&Machine) -> Result<(), String>,
}

const TESTS: [Test; 2] = [
    Test {
        name: "reboot",
        script: "tuxsculpt.exe plan -c my.json --json > plan.json\n\
                 for /f \"tokens=2 delims=:, \" %%i in ('findstr plan_id plan.json') do set id=%%~i\n\
                 tuxsculpt.exe apply -c my.json --via reboot --toolbox tuxsculpt.iso --include-secrets \
                 --plan-id %id% --yes --i-understand-data-risk --json",
        run: installs_after_a_restart,
    },
    Test {
        name: "usb",
        // PhysicalDrive0 is Windows' own disk, and has to be refused.
        script: "tuxsculpt.exe make-usb --iso tuxsculpt.iso --device /dev/PhysicalDrive0 --yes \
                 --i-understand-data-risk && exit /b 99\n\
                 for /f %%i in ('powershell -Command \"(Get-Disk | Where-Object SerialNumber -like '*tuxsculpt-usb*').Number\"') do set number=%%i\n\
                 tuxsculpt.exe make-usb -c my.json --iso tuxsculpt.iso --device /dev/PhysicalDrive%number% \
                 --yes --i-understand-data-risk --json",
        run: starts_from_the_stick,
    },
];

/// What a test's machine is made of.
struct Machine {
    root: PathBuf,
    /// Of the disk, and the start of every log.
    name: String,
    /// The folder that Windows sees as a USB stick.
    script: PathBuf,
    disk: [PathBuf; 1],
}

impl Machine {
    /// Copies Windows to a new disk, and writes what it runs.
    fn new(test: &Test, program: &Path, port: u16) -> Result<Self, String> {
        let root = folder();
        let name = format!("from-win-{}", test.name);
        let script = root.join(format!("{name}-script"));
        fs::create_dir_all(&script)
            .map_err(|error| format!("Couldn't create a folder: {error}."))?;
        copy(program, &script.join("tuxsculpt.exe"))?;
        write(&script.join("my.json"), &format!("{:#}\n", config()))?;
        write(&script.join("e2e.cmd"), &batch(test.script, port))?;
        let disk = [disk(&root, &name)];
        copy(&self::disk(&root, WINDOWS), &disk[0])?;
        Ok(Self {
            root,
            name,
            script,
            disk,
        })
    }

    /// Starts it as `name`, with the UEFI settings that the machine called `after` left.
    fn start(
        &self,
        name: &str,
        after: Option<&str>,
        usb_disk: Option<&Path>,
    ) -> Result<Vm, String> {
        let setup = Setup {
            name,
            firmware: Firmware::Uefi,
            same_computer_as: after,
            iso: None,
            network_start: None,
            shared: None,
            usb_stick: Some(&self.script),
            usb_disk,
            disks: &self.disk,
            has_sata: true,
            has_graphics: false,
            saves_traffic: false,
            tpm2: None,
            memory: "5G",
        };
        Vm::start(&self.root, &setup)
    }

    /// Waits until the machine restarts or turns itself off. Saves its screen when it doesn't.
    fn stops(&self, vm: &mut Vm, minutes: u64) -> Result<String, String> {
        let stopped = vm.stops(Duration::from_mins(minutes));
        if stopped.is_err() {
            vm.screenshot(&self.root.join(format!("{}.png", self.name)))?;
        }
        stopped
    }

    /// Starts Windows for the first time, which runs the script. Returns what the script printed.
    fn run_script(&self, name: &str, usb_disk: Option<&Path>) -> Result<String, String> {
        step(&format!("Running tuxsculpt in Windows: {}", self.name));
        let mut windows = self.start(name, Some(WINDOWS), usb_disk)?;
        let printed = self.stops(&mut windows, 20)?;
        contains(&printed, &format!("{DONE}0"))?;
        Ok(printed)
    }
}

/// Returns what Windows does at each start: the first time it runs `script` and restarts, and then it
/// says that it's running and turns itself off.
fn batch(script: &str, port: u16) -> String {
    let text = format!(
        "@echo off\n\
         cd /d C:\\\n\
         if exist printed.txt goto again\n\
         copy /y %~dp0tuxsculpt.exe C:\\ >nul\n\
         copy /y %~dp0my.json C:\\ >nul\n\
         curl.exe --silent --fail --retry 9 --retry-all-errors --output tuxsculpt.iso http://{HOST}:{port}/tuxsculpt.iso\n\
         set tuxsculpt_e2e_user={PASSWORD}\n\
         call :script > printed.txt 2>&1\n\
         echo {DONE}%errorlevel% >> printed.txt\n\
         type printed.txt > \\\\.\\COM1\n\
         shutdown /r /t 0\n\
         exit /b\n\
         :again\n\
         echo {RUNNING} > \\\\.\\COM1\n\
         shutdown /s /t 5\n\
         exit /b\n\
         :script\n\
         {script}\n"
    );
    text.replace('\n', "\r\n")
}

fn config() -> Value {
    json!({
        "distro": { "name": "debian" },
        "disk": {
            "target": "/dev/PhysicalDrive0",
            "scheme": "dual-boot",
            "filesystem": "ext4",
            "swap": { "type": "zram" },
        },
        "dual_boot": { "system": "windows", "linux_size": "15G" },
        "boot": {
            "loader": "grub",
            "timeout_seconds": 1,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "locale": { "language": "en_US", "timezone": "Europe/Lisbon" },
        "network": { "hostname": HOSTNAME },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
        }] },
    })
}

/// What Windows does each time it starts: it runs a script from the USB stick.
fn runs_the_stick() -> String {
    format!(
        r#"/ru Administrator /rp {PASSWORD}-Windows /tr "cmd /c for %d in (D E F G H) do @if exist %d:\e2e.cmd call %d:\e2e.cmd""#
    )
}

/// Runs the tests in `names`, or all of them, with the `tuxsculpt.exe` at `program` and the last built
/// toolbox. Windows itself is only installed the first time.
pub(crate) fn run(windows: &Path, program: &Path, names: &[&str]) -> Result<String, String> {
    let tests = chosen(names)?;
    let root = folder();
    if !disk(&root, WINDOWS).exists() {
        install_windows(&root, windows, WINDOWS, Firmware::Uefi, &runs_the_stick())?;
    }
    let port = port()?;
    let _server = Server::of_files(&results(Variant::Standard), port)?;
    for test in tests {
        (test.run)(&Machine::new(test, program, port)?)?;
    }
    Ok("Installing from Windows works.".to_owned())
}

/// Refuses a misspelled name, which would otherwise check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<&'static Test>, String> {
    let is_known = |name: &&str| TESTS.iter().any(|test| test.name == *name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no test named \"{name}\"."));
    }
    Ok(TESTS
        .iter()
        .filter(|test| names.is_empty() || names.contains(&test.name))
        .collect())
}

fn installs_after_a_restart(machine: &Machine) -> Result<(), String> {
    let name = &machine.name;
    let [prepared, installer, linux_name] =
        ["prepared", "installer", "linux"].map(|step| format!("{name}-{step}"));
    contains(
        &machine.run_script(&prepared, None)?,
        "\"reboot_required\": true",
    )?;

    step(&format!("Installing without anyone there: {name}"));
    let mut toolbox = machine.start(&installer, Some(&prepared), None)?;
    machine.stops(&mut toolbox, 40)?;
    has_no_secret(&machine.disk[0])?;

    step(&format!("Starting Linux: {name}"));
    let mut linux = machine.start(&linux_name, Some(&installer), None)?;
    linux.log_in(USER, Some(PASSWORD))?;
    linux.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let state = linux.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    linux.run(&format!("test \"$(hostname)\" = {HOSTNAME}"))?;
    // Nothing is left of what started the toolbox.
    linux.run("! lsblk --noheadings --output LABEL | grep TUXSCULPT")?;
    linux.run("! efibootmgr --verbose | grep -i tuxsculpt-start")?;
    linux.run("! sudo find /boot/efi -iname '*tuxsculpt*' | grep .")?;
    linux.run("sudo grub-reboot windows")?;
    linux.power_off()?;

    let mut last = linux_name;
    for attempt in 0..MAX_RESTARTS {
        step(&format!("Starting Windows again: {name}"));
        let this = format!("{name}-windows-{attempt}");
        let mut windows = machine.start(&this, Some(&last), None)?;
        // The first time, it can check its smaller disk and restart.
        if machine.stops(&mut windows, 15)?.contains(RUNNING) {
            return Ok(());
        }
        last = this;
    }
    Err("Windows didn't start.".to_owned())
}

/// Checks that the password isn't left anywhere on the disk, as it was in what Windows handed over.
fn has_no_secret(disk: &Path) -> Result<(), String> {
    step("Looking for the password on the whole disk");
    // Zeros end a line here. Otherwise an empty part of the disk would be a line that fills the memory.
    let status = Command::new("grep")
        .args(["--quiet", "--text", "--null-data", "--fixed-strings", "--"])
        .arg(format!("\"{PASSWORD}\""))
        .arg(disk)
        .env("LC_ALL", "C")
        .status()
        .map_err(|error| format!("Couldn't run grep: {error}."))?;
    match status.code() {
        Some(1) => Ok(()),
        Some(0) => Err("The password is still on the disk.".to_owned()),
        _ => Err(format!("Couldn't search the disk ({status}).")),
    }
}

fn starts_from_the_stick(machine: &Machine) -> Result<(), String> {
    let stick = disk(&machine.root, "tuxsculpt-usb");
    new_disk(&stick, STICK_BYTES)?;
    let name = &machine.name;
    let printed = machine.run_script(&format!("{name}-write"), Some(&stick))?;
    contains(&printed, "PhysicalDrive0 isn't a USB stick")?;

    step("Starting from the USB stick");
    let live = format!("{name}-live");
    let setup = Setup {
        name: &live,
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: None,
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: Some(&stick),
        disks: &[],
        has_sata: true,
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: "4G",
    };
    let mut live = Vm::start(&machine.root, &setup)?;
    live.open_shell(Duration::from_mins(5))?;
    // The wizard has the answers on the stick. Enter keeps each one, and nothing agrees to install.
    let shown = live.run("yes '' | head --lines=400 | tuxsculpt continue --plain")?;
    contains(&shown, &format!("Current: {HOSTNAME}"))?;
    // Secrets only go on the stick when they're asked for.
    live.run(&format!("! grep -r {PASSWORD} /run/live/medium/tuxsculpt"))?;
    live.power_off()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert_eq!(chosen(&["usb"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), TESTS.len());
        assert!(chosen(&["ubs"]).is_err());
    }

    #[test]
    fn the_config_is_a_valid_one() {
        let parsed: Result<tuxsculpt::config::Config, _> = serde_json::from_value(config());
        assert!(parsed.is_ok(), "{parsed:?}");
    }

    #[test]
    fn batch_files_have_the_line_ends_of_windows() {
        let text = batch("a\nb", 1);
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
        assert!(text.ends_with(":script\r\na\r\nb\r\n"));
    }
}
