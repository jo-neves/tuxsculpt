//! Installs Linux next to Windows in virtual machines, and checks that both still start.

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    AGREE, LABEL, PASSWORD, USER, build, contains,
    distros::WHAT_WENT_WRONG,
    folder, is_unmounted, new_disk, prepare, secrets, share_login, step,
    vm::{CONSOLE_PARAMETERS, Firmware, Setup, Vm},
    write,
};

const MEMORY: &str = "4G";
const DISK_BYTES: u64 = 44 << 30;
/// What Windows prints on the serial port when its installation is done.
const READY: &str = "windows-is-ready";
/// What it prints each time it starts, before it turns the machine off.
const RUNNING: &str = "windows-is-running";
/// Windows restarts this often at most, to install itself or to check its disk.
pub(crate) const MAX_RESTARTS: usize = 6;

/// A Linux to install next to Windows.
struct System {
    /// Also the disk's serial number, which has up to 20 characters.
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    loader: &'static str,
}

const fn system(
    name: &'static str,
    distro: &'static str,
    firmware: Firmware,
    loader: &'static str,
) -> System {
    System {
        name,
        distro,
        firmware,
        loader,
    }
}

const SYSTEMS: [System; 9] = [
    system("win-arch-grub", "arch", Firmware::Uefi, "grub"),
    system("win-arch-sdboot", "arch", Firmware::Uefi, "systemd-boot"),
    system("win-arch-limine", "arch", Firmware::Uefi, "limine"),
    system(
        "win-debian-sdboot",
        "debian",
        Firmware::Uefi,
        "systemd-boot",
    ),
    system("win-debian-limine", "debian", Firmware::Uefi, "limine"),
    system("win-fedora-grub", "fedora", Firmware::Uefi, "grub"),
    system("win-alpine-limine", "alpine", Firmware::Uefi, "limine"),
    system("win-bios-grub", "arch", Firmware::Bios, "grub"),
    system("win-bios-limine", "arch", Firmware::Bios, "limine"),
];

impl System {
    /// Returns the command that makes Windows start next time.
    fn choose_windows(&self) -> String {
        match (self.loader, self.distro) {
            ("grub", "fedora") => "sudo grub2-reboot windows".to_owned(),
            ("grub", _) => "sudo grub-reboot windows".to_owned(),
            ("systemd-boot", _) => "sudo bootctl set-oneshot auto-windows".to_owned(),
            // It can't start something only once, so this stays.
            _ => format!(
                "number=$(sudo grep '^/' {menu} | grep -n '^[0-9]*:*/Windows' | cut -d: -f1) && \
                 sudo sed -i -e '/^default_entry/d' -e \"1i default_entry: $number\" {menu}",
                menu = self.limine_menu()
            ),
        }
    }

    fn limine_menu(&self) -> &'static str {
        match self.firmware {
            Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => {
                "/boot/efi/EFI/limine/limine.conf"
            }
            Firmware::Bios => "/boot/limine.conf",
        }
    }
}

/// What Windows does each time it starts here: it says so, and turns itself off, because it has nobody
/// to use it.
fn says_that_it_runs() -> String {
    format!(r#"/ru SYSTEM /tr "cmd /c echo {RUNNING}&gt;\\.\COM1&amp;shutdown /s /t 5""#)
}

/// Returns the answers for an unattended installation of Windows, without a desktop. `at_start` is
/// what it runs each time it starts, as options of "schtasks" in XML.
fn answers(firmware: Firmware, at_start: &str) -> String {
    let partition = |order: u8, kind: &str, size: &str| {
        format!(
            r#"<CreatePartition wcm:action="add"><Order>{order}</Order><Type>{kind}</Type>{size}</CreatePartition>"#
        )
    };
    let rest = "<Extend>true</Extend>";
    let (created, formatted, windows) = match firmware {
        Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => (
            [
                partition(1, "EFI", "<Size>100</Size>"),
                partition(2, "MSR", "<Size>16</Size>"),
                partition(3, "Primary", rest),
            ]
            .concat(),
            r#"<ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format></ModifyPartition>
               <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Letter>C</Letter></ModifyPartition>"#,
            3,
        ),
        Firmware::Bios => (
            [
                partition(1, "Primary", "<Size>100</Size>"),
                partition(2, "Primary", rest),
            ]
            .concat(),
            r#"<ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>NTFS</Format><Active>true</Active></ModifyPartition>
               <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>2</PartitionID><Format>NTFS</Format><Letter>C</Letter></ModifyPartition>"#,
            2,
        ),
    };
    let component = |name: &str, content: &str| {
        format!(
            r#"<component name="{name}" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">{content}</component>"#
        )
    };
    let language = "<InputLocale>en-US</InputLocale><SystemLocale>en-US</SystemLocale><UILanguage>en-US</UILanguage><UserLocale>en-US</UserLocale>";
    let start = component(
        "Microsoft-Windows-International-Core-WinPE",
        &format!("<SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>{language}"),
    );
    let setup = component(
        "Microsoft-Windows-Setup",
        &format!(
            r#"<DiskConfiguration><Disk wcm:action="add"><DiskID>0</DiskID><WillWipeDisk>true</WillWipeDisk>
               <CreatePartitions>{created}</CreatePartitions><ModifyPartitions>{formatted}</ModifyPartitions></Disk></DiskConfiguration>
               <ImageInstall><OSImage>
               <InstallFrom><MetaData wcm:action="add"><Key>/IMAGE/INDEX</Key><Value>1</Value></MetaData></InstallFrom>
               <InstallTo><DiskID>0</DiskID><PartitionID>{windows}</PartitionID></InstallTo>
               </OSImage></ImageInstall>
               <UserData><AcceptEula>true</AcceptEula></UserData>"#
        ),
    );
    let password = format!("<Value>{PASSWORD}-Windows</Value><PlainText>true</PlainText>");
    let command = |order: u8, line: &str| {
        format!(
            r#"<SynchronousCommand wcm:action="add"><Order>{order}</Order><CommandLine>{line}</CommandLine></SynchronousCommand>"#
        )
    };
    let commands = [
        command(
            1,
            &format!("schtasks /create /tn e2e /sc onstart /rl highest {at_start}"),
        ),
        command(2, &format!(r"cmd /c echo {READY}&gt;\\.\COM1")),
        command(3, "shutdown /s /t 5"),
    ]
    .concat();
    let account = component(
        "Microsoft-Windows-Shell-Setup",
        &format!(
            "<OOBE><HideEULAPage>true</HideEULAPage><ProtectYourPC>3</ProtectYourPC></OOBE>\
             <UserAccounts><AdministratorPassword>{password}</AdministratorPassword></UserAccounts>\
             <AutoLogon><Enabled>true</Enabled><LogonCount>1</LogonCount><Username>Administrator</Username><Password>{password}</Password></AutoLogon>\
             <FirstLogonCommands>{commands}</FirstLogonCommands>"
        ),
    );
    let language = component("Microsoft-Windows-International-Core", language);
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
<settings pass="windowsPE">{start}{setup}</settings>
<settings pass="oobeSystem">{language}{account}</settings>
</unattend>
"#
    )
}

fn config(system: &System) -> Value {
    // Alpine's own shell doesn't tell the console when it's ready.
    let shell = (system.distro == "alpine").then_some("bash");
    let firmware = match system.firmware {
        Firmware::Bios => "bios",
        Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => "uefi",
    };
    json!({
        "distro": { "name": system.distro },
        "disk": {
            "target": format!("/dev/disk/by-id/ata-QEMU_HARDDISK_{}", system.name),
            "scheme": "dual-boot",
            "filesystem": "ext4",
            "swap": { "type": "file", "size": "1G" },
        },
        "dual_boot": { "system": "windows", "linux_size": "20G", "clock": "local" },
        "boot": {
            "loader": system.loader,
            "firmware": firmware,
            "timeout_seconds": 3,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "locale": { "language": "en_US", "timezone": "Europe/Lisbon" },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
            "login_shell": shell,
        }] },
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

fn windows_name(firmware: Firmware) -> &'static str {
    match firmware {
        Firmware::Uefi | Firmware::SecureBoot | Firmware::SetupMode => "windows-uefi",
        Firmware::Bios => "windows-bios",
    }
}

pub(crate) fn disk(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.img"))
}

pub(crate) fn variables(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}-variables.fd"))
}

pub(crate) fn copy(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|error| format!("Couldn't copy {}: {error}.", from.display()))
}

/// Installs the systems in `names`, or all of them, next to a copy of Windows, and starts both.
/// Windows itself is only installed the first time.
pub(crate) fn run(iso: &Path, windows: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = root.join("shared");
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    share_login(&shared)?;
    for system in &systems {
        let text = format!("{:#}\n", config(system));
        write(&shared.join(format!("{}.json", system.name)), &text)?;
    }
    for system in systems {
        if !disk(&root, windows_name(system.firmware)).exists() {
            let name = windows_name(system.firmware);
            install_windows(&root, windows, name, system.firmware, &says_that_it_runs())?;
        }
        install(&root, iso, system)?;
        both_start(&root, system)?;
    }
    Ok("Linux and Windows both start.".to_owned())
}

/// Installs Windows on a new disk with this name. `at_start` is as in [`answers`].
pub(crate) fn install_windows(
    root: &Path,
    iso: &Path,
    name: &str,
    firmware: Firmware,
    at_start: &str,
) -> Result<(), String> {
    step(&format!("Installing Windows: {name}"));
    let answers_folder = root.join(format!("{name}-answers"));
    fs::create_dir_all(&answers_folder)
        .map_err(|error| format!("Couldn't create a folder: {error}."))?;
    write(
        &answers_folder.join("autounattend.xml"),
        &answers(firmware, at_start),
    )?;
    // It only gets its real name when it's complete.
    let unfinished = disk(root, &format!("{name}-new"));
    new_disk(&unfinished, DISK_BYTES)?;
    let mut last = None;
    for attempt in 0..MAX_RESTARTS {
        let this = format!("{name}-setup-{attempt}");
        let mut vm = Vm::start(
            root,
            &Setup {
                name: &this,
                firmware,
                same_computer_as: last.as_deref(),
                iso: (attempt == 0).then_some(iso),
                network_start: None,
                shared: None,
                usb_stick: Some(&answers_folder),
                usb_disk: None,
                disks: std::slice::from_ref(&unfinished),
                has_sata: true,
                has_graphics: false,
                saves_traffic: false,
                tpm2: None,
                memory: MEMORY,
            },
        )?;
        if attempt == 0 {
            // It asks for any key before it starts from a CD, but not on the console.
            for _ in 0..15 {
                thread::sleep(Duration::from_secs(1));
                vm.press("ret")?;
            }
        }
        let stopped = vm.stops(Duration::from_mins(40));
        if stopped.is_err() {
            vm.screenshot(&root.join(format!("{this}.png")))?;
        }
        if stopped?.contains(READY) {
            if firmware == Firmware::Uefi {
                copy(&variables(root, &this), &variables(root, name))?;
            }
            return fs::rename(&unfinished, disk(root, name))
                .map_err(|error| format!("Couldn't rename the disk: {error}."));
        }
        last = Some(this);
    }
    Err("Windows didn't finish its installation.".to_owned())
}

/// Returns what a machine with this system's disk is made of.
fn machine<'a>(name: &'a str, system: &System, computer: &'a str, disk: &'a PathBuf) -> Setup<'a> {
    Setup {
        name,
        firmware: system.firmware,
        same_computer_as: Some(computer),
        iso: None,
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: None,
        disks: std::slice::from_ref(disk),
        has_sata: true,
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    }
}

fn install(root: &Path, iso: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    step(&format!("Installing: {name}"));
    let windows = windows_name(system.firmware);
    let disk = disk(root, name);
    copy(&self::disk(root, windows), &disk)?;
    let live = format!("live-{name}");
    let shared = root.join("shared");
    let setup = Setup {
        iso: Some(iso),
        network_start: None,
        shared: Some((&shared, LABEL)),
        ..machine(&live, system, windows, &disk)
    };
    let mut live = Vm::start(root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    if system.firmware == Firmware::Uefi {
        // Without it, Windows would add itself again and start first.
        live.run("efibootmgr | grep 'Windows Boot Manager'")?;
    }
    if system.name == "win-bios-limine" {
        // Its table holds 4 partitions, and Limine needs 2 more than the 3 that Windows made.
        live.run("sfdisk --delete /dev/sda 3 && udevadm settle")?;
    }
    let install = format!(
        "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
        secrets()
    );
    // After Windows got smaller, and again after the partitions were added.
    for at in ["disk.shrink", "disk.partition"] {
        let resume = if at == "disk.shrink" { "" } else { "--resume" };
        live.run_with_code(&format!("TUXSCULPT_FAIL_AT={at} {install} {resume}"), 4)?;
    }
    let result = live.run(&format!("{install} --resume"));
    if result.is_err()
        && let Ok(log) = live.run(WHAT_WENT_WRONG)
    {
        step(&log);
    }
    result?;
    is_unmounted(&mut live)?;
    live.power_off()
}

/// Starts Linux, then Windows from the menu, and Linux again.
fn both_start(root: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    let disk = disk(root, name);
    let mut computer = format!("live-{name}");
    for attempt in 0..MAX_RESTARTS {
        step(&format!("Starting Linux: {name}"));
        let this = format!("linux-{attempt}-{name}");
        let mut linux = Vm::start(root, &machine(&this, system, &computer, &disk))?;
        linux.log_in(USER, Some(PASSWORD))?;
        linux.run(&format!("echo {PASSWORD} | sudo -S true"))?;
        if attempt == 0 {
            linux_works(&mut linux, system)?;
        }
        linux.run(&system.choose_windows())?;
        linux.power_off()?;

        step(&format!("Starting Windows: {name}"));
        let next = format!("windows-{attempt}-{name}");
        let mut windows = Vm::start(root, &machine(&next, system, &this, &disk))?;
        computer.clone_from(&next);
        let stopped = windows.stops(Duration::from_mins(15));
        if stopped.is_err() {
            windows.screenshot(&root.join(format!("{next}.png")))?;
        }
        // The first time, it checks its smaller disk and restarts.
        if !stopped?.contains(RUNNING) {
            continue;
        }
        if system.loader == "limine" {
            return Ok(());
        }
        step(&format!("Starting Linux after Windows: {name}"));
        let last = format!("last-{name}");
        let mut linux = Vm::start(root, &machine(&last, system, &computer, &disk))?;
        linux.log_in(USER, Some(PASSWORD))?;
        linux.run(&format!("echo {PASSWORD} | sudo -S true"))?;
        return linux.power_off();
    }
    Err("Windows didn't start.".to_owned())
}

fn linux_works(vm: &mut Vm, system: &System) -> Result<(), String> {
    if system.distro == "alpine" {
        vm.run("grep -q 'clock=\"local\"' /etc/conf.d/hwclock")?;
    } else {
        let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
        contains(&state, "running")?;
        vm.run("timedatectl show --property LocalRTC | grep yes")?;
    }
    vm.run(&format!(
        ". /etc/os-release && test \"$ID\" = {}",
        system.distro
    ))?;
    // Only root can look inside /boot when it has FAT. Alpine has no findmnt.
    vm.run(if system.distro == "alpine" {
        "sudo mount -a"
    } else {
        "sudo findmnt --verify"
    })?;
    if system.firmware == Firmware::Uefi {
        // Windows' own copy still starts when the firmware forgets everything else.
        vm.run(
            "sudo cmp /boot/efi/EFI/BOOT/BOOTX64.EFI /boot/efi/EFI/Microsoft/Boot/bootmgfw.efi",
        )?;
        vm.run("! sudo find /boot/efi -name '*.tuxsculpt' | grep .")?;
    }
    if system.distro == "debian" {
        // What an update of the kernel or its initramfs does.
        vm.run("sudo update-initramfs -u && sudo dpkg-reconfigure linux-image-$(uname -r)")?;
    }
    if system.loader == "limine" {
        vm.run(&format!("sudo cat {}", system.limine_menu()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert_eq!(chosen(&["win-arch-grub"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
        assert!(chosen(&["win-arch"]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in &SYSTEMS {
            let parsed: Result<tuxsculpt::config::Config, _> =
                serde_json::from_value(config(system));
            assert!(parsed.is_ok(), "{}: {parsed:?}", system.name);
            // Longer serial numbers are cut off.
            assert!(system.name.len() <= 20, "{}", system.name);
        }
    }

    #[test]
    fn windows_goes_on_the_partition_after_the_ones_it_starts_from() {
        let uefi = answers(Firmware::Uefi, "");
        assert!(
            uefi.contains("<Type>EFI</Type>")
                && uefi.contains("<PartitionID>3</PartitionID></InstallTo>")
        );
        let bios = answers(Firmware::Bios, "");
        assert!(
            bios.contains("<Active>true</Active>")
                && bios.contains("<PartitionID>2</PartitionID></InstallTo>")
        );
    }
}
