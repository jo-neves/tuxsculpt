//! Installs systems in virtual machines, and checks that they start. Nothing on this computer is
//! changed, except for files in `target/e2e`.

pub(crate) mod desktops;
pub(crate) mod dev_envs;
pub(crate) mod distros;
pub(crate) mod dual_boot;
pub(crate) mod kernels;
pub(crate) mod manage;
pub(crate) mod options;
pub(crate) mod privacy;
pub(crate) mod storage;
pub(crate) mod upgrades;
pub(crate) mod vm;

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde_json::{Value, json};

use self::vm::{CONSOLE_PARAMETERS, Firmware, Setup, Vm};
use crate::drift::listing::engine;

pub(crate) const USER: &str = "plantedana";
const FULL_NAME: &str = "Planted Name";
const HOSTNAME: &str = "planted-host";
pub(crate) const PASSWORD: &str = "planted-password-1";
pub(crate) const PASSPHRASE: &str = "planted-passphrase-2";
const DISK_BYTES: u64 = 12 << 30;
const LIVE: &str = "live";
pub(crate) const LABEL: &str = "CIDATA";
/// Makes the live system show a login on the serial console. cloud-init runs it.
const USER_DATA: &str = "#!/bin/bash\nsystemctl start serial-getty@ttyS0.service\n";
/// Where the live system finds the shared folder.
pub(crate) const SHARED: &str = "/root/shared";
pub(crate) const AGREE: &str = "--yes --i-understand-data-risk";

const RUST_IMAGE: &str = "docker.io/library/rust:1.100-alpine";
/// Uses the image's own toolchain, because the one that the repo asks for isn't in it.
const BUILD: &str = "apk add --quiet musl-dev cmake make perl && \
     RUSTUP_TOOLCHAIN=$(ls /usr/local/rustup/toolchains) \
     cargo build --locked --package tuxsculpt --jobs 6";

/// Runs everything. Takes a while, and downloads packages.
pub(crate) fn run(iso: &Path) -> Result<String, String> {
    let root = folder();
    let shared = root.join("shared");
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    let disks = disks(&root);
    for disk in &disks {
        new_disk(disk, DISK_BYTES)?;
    }
    for (name, config) in configs() {
        write(&shared.join(name), &format!("{config:#}\n"))?;
    }
    share_login(&shared)?;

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
        memory: "3G",
    };
    step("Starting the live system");
    let mut live = Vm::start(&root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    refuses_without_agreement(&mut live)?;
    fails_and_continues(&mut live)?;
    cancels_crashes_and_continues(&mut live)?;
    builds_images(&mut live)?;
    live.power_off()?;

    check()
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

/// Gives `sudo` the password, which it forgets after a few minutes.
pub(crate) fn unlock_sudo(vm: &mut Vm) -> Result<(), String> {
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))
        .map(|_| ())
}

/// Writes the files that let the live system be used through its serial console.
pub(crate) fn share_login(shared: &Path) -> Result<(), String> {
    write(&shared.join("user-data"), USER_DATA)?;
    write(&shared.join("meta-data"), "instance-id: e2e\n")
}

/// Starts the systems that the last run installed, and checks them.
pub(crate) fn check() -> Result<String, String> {
    let root = folder();
    let [plain, encrypted, _, built, old] = &disks(&root);
    // Images are for other computers, so their firmware doesn't know them.
    for (name, disk, firmware, same_computer_as, encrypted) in [
        ("start-plain", plain, Firmware::Uefi, Some(LIVE), false),
        (
            "start-encrypted",
            encrypted,
            Firmware::Uefi,
            Some(LIVE),
            true,
        ),
        ("start-image-encrypted", built, Firmware::Uefi, None, true),
        ("start-image-bios", old, Firmware::Bios, None, false),
    ] {
        let setup = Setup {
            name,
            firmware,
            same_computer_as,
            iso: None,
            network_start: None,
            shared: None,
            usb_stick: None,
            usb_disk: None,
            has_sata: false,
            disks: std::slice::from_ref(disk),
            has_graphics: false,
            saves_traffic: false,
            tpm2: None,
            memory: "3G",
        };
        starts(&root, &setup, encrypted)?;
    }
    Ok("Every install works.".to_owned())
}

pub(crate) fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/e2e")
}

/// Returns the machines' disks. Their names are also their serial numbers.
fn disks(root: &Path) -> [PathBuf; 5] {
    ["plain", "encrypted", "images", "built", "old"].map(|name| root.join(format!("{name}.img")))
}

pub(crate) fn step(text: &str) {
    println!("{text}");
}

/// Builds `tuxsculpt` with the code that can force failures.
pub(crate) fn build(shared: &Path) -> Result<(), String> {
    step("Building tuxsculpt");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--package", "tuxsculpt"])
        .status()
        .map_err(|error| format!("Couldn't run cargo: {error}."))?;
    if !status.success() {
        return Err("The build failed.".to_owned());
    }
    let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/debug/tuxsculpt");
    fs::copy(&binary, shared.join("tuxsculpt"))
        .map_err(|error| format!("Couldn't copy {}: {error}.", binary.display()))?;
    Ok(())
}

/// Creates an empty disk that only uses space for what's written to it.
pub(crate) fn new_disk(path: &PathBuf, bytes: u64) -> Result<(), String> {
    File::create(path)
        .and_then(|file| file.set_len(bytes))
        .map_err(|error| format!("Couldn't create {}: {error}.", path.display()))
}

pub(crate) fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|error| format!("Couldn't write {}: {error}.", path.display()))
}

/// Returns the configs to install, by file name.
fn configs() -> [(&'static str, Value); 4] {
    let config = |disk: Value, loader: &str, firmware: &str, encrypted: bool| {
        let encryption =
            encrypted.then(|| json!({ "luks": true, "passphrase": { "secret": "e2e_disk" } }));
        json!({
            "distro": { "name": "arch" },
            "disk": disk,
            "encryption": encryption,
            "boot": {
                "loader": loader,
                "firmware": firmware,
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "Europe/Lisbon", "console_keymap": "us" },
            "network": { "hostname": HOSTNAME, "manager": "systemd-networkd" },
            "users": { "accounts": [{
                "name": USER,
                "full_name": FULL_NAME,
                "admin": true,
                "password": { "secret": "e2e_user" },
            }] },
            "apps": { "catalog": ["neovim"] },
            "security": { "firewall": "nftables", "ssh": { "enable": true, "root_login": false } },
        })
    };
    let disk = |serial: &str, filesystem: &str, swap: &str| {
        json!({
            "target": format!("/dev/disk/by-id/virtio-{serial}"),
            "filesystem": filesystem,
            "swap": { "type": swap },
        })
    };
    let image = |name: &str, format: &str| {
        json!({
            "target": "image",
            "image": { "path": format!("/root/images/{name}"), "format": format, "size": "8G" },
            "filesystem": "ext4",
        })
    };
    [
        (
            "plain.json",
            config(disk("plain", "ext4", "file"), "systemd-boot", "uefi", false),
        ),
        (
            "encrypted.json",
            config(disk("encrypted", "btrfs", "zram"), "grub", "uefi", true),
        ),
        (
            "image.json",
            config(image("image.qcow2", "qcow2"), "systemd-boot", "uefi", true),
        ),
        (
            "old.json",
            config(image("old.raw", "raw"), "grub", "bios", false),
        ),
    ]
}

pub(crate) fn prepare(live: &mut Vm) -> Result<(), String> {
    live.run(&format!(
        "mkdir -p {SHARED} && mount -o ro /dev/disk/by-label/{LABEL} {SHARED} && \
         install -m 755 {SHARED}/tuxsculpt /usr/local/bin/ && cp {SHARED}/*.json /root/ && cd /root"
    ))?;
    // The keys that packages are signed with are created after the start.
    live.run("systemctl is-system-running --wait; systemctl start pacman-init.service")?;
    Ok(())
}

/// How long an install can take. Gentoo may compile much of what it installs.
pub(crate) const INSTALL_LIMIT: Duration = Duration::from_hours(3);

pub(crate) fn secrets() -> String {
    format!("env tuxsculpt_e2e_user={PASSWORD} tuxsculpt_e2e_disk={PASSPHRASE}")
}

fn refuses_without_agreement(live: &mut Vm) -> Result<(), String> {
    step("Checking that nothing happens without agreement");
    let output = live.run_with_code("tuxsculpt apply -c plain.json --json", 5)?;
    for expected in ["--yes", "tuxsculpt_e2e_user"] {
        contains(&output, expected)?;
    }
    live.run("test -z \"$(lsblk --noheadings --output PARTUUID /dev/disk/by-id/virtio-plain | tr -d '[:space:]')\"")?;
    live.run("tuxsculpt preflight -c plain.json")?;
    Ok(())
}

fn fails_and_continues(live: &mut Vm) -> Result<(), String> {
    step("Installing without encryption, with a failure after each phase");
    let install = format!("tuxsculpt apply -c plain.json {AGREE}");
    let secrets = secrets();
    let mut resume = "";
    for at in ["disk.format", "system.bootstrap", "boot.install"] {
        // Without a terminal, like in CI.
        let command = format!(
            "{secrets} TUXSCULPT_FAIL_AT={at} setsid --wait {install} {resume} < /dev/null"
        );
        let output = live.run_with_code(&command, 4)?;
        contains(&output, "--resume")?;
        resume = "--resume";
    }
    report_is_clean(live, "tuxsculpt report -c plain.json")?;
    live.run(&format!("{secrets} {install} --resume"))?;
    is_unmounted(live)
}

fn cancels_crashes_and_continues(live: &mut Vm) -> Result<(), String> {
    step("Installing with encryption, cancelled, crashed and restarted");
    let install = format!("{} tuxsculpt apply -c encrypted.json {AGREE}", secrets());
    live.run(&format!("{{ {install} 2> progress.txt & }} 2> /dev/null"))?;
    live.run(
        "timeout 300 sh -c 'until grep -q \"Arch base system\" progress.txt; do sleep 1; done'",
    )?;
    let second = live.run_with_code(&install, 9)?;
    contains(&second, "already running")?;
    // The second signal also stops the step, in the middle of installing packages.
    live.run_with_code(
        "kill -TERM %1; sleep 1; kill -TERM %1; wait %1 2> /dev/null",
        8,
    )?;
    live.run("! grep -q system.bootstrap /run/tuxsculpt/journal.json")?;
    is_unmounted(live)?;

    live.begin(&format!("{install} --resume"))?;
    live.expect(&["[7/18] Install"], Duration::from_mins(5))?;
    live.send("\x03")?;
    live.expect(&["Stopping after this step"], Duration::from_mins(1))?;
    let (code, _) = live.finish(Duration::from_mins(30))?;
    if code != 8 {
        return Err(format!("Cancelling returned {code} instead of 8."));
    }
    is_unmounted(live)?;

    let crash = format!("TUXSCULPT_CRASH_AT=boot.install {install} --resume");
    live.run_with_code(&format!("env {crash}"), 10)?;
    is_unmounted(live)?;
    report_is_clean(live, "tuxsculpt report")?;

    // What a restart does to everything in memory.
    live.run("rm -r /run/tuxsculpt")?;
    live.run(&format!("{install} --resume"))?;
    is_unmounted(live)?;
    // The log still has what happened before the restart.
    live.run("grep -q forced /run/tuxsculpt/tuxsculpt.log")?;
    let from = format!(
        "env tuxsculpt_disk_passphrase={PASSPHRASE} tuxsculpt report --from /dev/disk/by-id/virtio-encrypted"
    );
    report_is_clean(live, &from)
}

fn builds_images(live: &mut Vm) -> Result<(), String> {
    step("Building disk images");
    live.run(
        "mkfs.ext4 -q /dev/disk/by-id/virtio-images && mkdir images && \
         mount /dev/disk/by-id/virtio-images images",
    )?;
    let secrets = secrets();
    for (config, image, disk) in [
        ("image.json", "image.qcow2", "built"),
        ("old.json", "old.raw", "old"),
    ] {
        let install = format!("{secrets} tuxsculpt apply -c {config} {AGREE} --auto-install-tools");
        live.run(&install)?;
        is_unmounted(live)?;
        let copy = format!(
            "qemu-img convert -O raw images/{image} /dev/disk/by-id/virtio-{disk} && rm images/{image}"
        );
        // Only needed for other formats, so it may not be installed.
        live.run(&copy)?;
    }
    live.run("test -z \"$(losetup --list --noheadings | grep images)\"")?;
    live.run("umount images")?;
    Ok(())
}

/// Checks that an install left nothing mounted or unlocked.
pub(crate) fn is_unmounted(live: &mut Vm) -> Result<(), String> {
    live.run("! grep -q /run/tuxsculpt /proc/mounts && ! ls /dev/mapper/tuxsculpt-* 2>/dev/null")?;
    Ok(())
}

/// Creates a report, and checks that it has the log but nothing secret or personal.
fn report_is_clean(live: &mut Vm, command: &str) -> Result<(), String> {
    live.run("rm -rf report.tar.gz report && mkdir report")?;
    live.run(&format!("{command} --output report.tar.gz"))?;
    live.run("tar --extract --file report.tar.gz --directory report")?;
    live.run("find report -name log.txt -size +10k | grep log.txt")?;
    live.run("find report -name journal.json | grep journal.json")?;
    for planted in [
        USER,
        FULL_NAME,
        HOSTNAME,
        PASSWORD,
        PASSPHRASE,
        "virtio-plain",
        "virtio-encrypted",
    ] {
        live.run(&format!("! grep -rnF '{planted}' report"))?;
    }
    // Secrets aren't in the original log either.
    live.run(&format!(
        "! grep -rnF -e {PASSWORD} -e {PASSPHRASE} /run/tuxsculpt"
    ))?;
    Ok(())
}

fn starts(root: &Path, setup: &Setup, encrypted: bool) -> Result<(), String> {
    step(&format!("Checking the installed system: {}", setup.name));
    let mut vm = Vm::start(root, setup)?;
    if encrypted {
        vm.unlock(PASSPHRASE, Duration::from_mins(3))?;
    }
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    // It only counts as running once every service started.
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    for check in [
        &format!("test \"$(hostnamectl hostname)\" = {HOSTNAME}"),
        "test \"$(readlink /etc/localtime)\" = /usr/share/zoneinfo/Europe/Lisbon",
        "locale | grep LANG=en_US.UTF-8",
        "nvim --version",
        "systemctl is-active sshd",
        "systemctl is-active systemd-networkd",
        // Its service ends once the rules are loaded.
        "sudo nft list ruleset | grep 'policy drop'",
        "sudo nft list ruleset | grep 'tcp dport 22'",
        "resolvectl query archlinux.org",
        "sudo sshd -T | grep -i 'permitrootlogin no'",
        "sudo test -s /var/lib/tuxsculpt/state.json",
        "test \"$(sudo stat -c %a /var/lib/tuxsculpt/state.json)\" = 600",
        "test -s /etc/machine-id",
        &format!(
            "! sudo grep -rF -e {PASSWORD} -e {PASSPHRASE} /var/lib/tuxsculpt /var/log/tuxsculpt"
        ),
    ] {
        vm.run(check)?;
    }
    if encrypted {
        vm.run("lsblk --noheadings --output TYPE | grep crypt")?;
    }
    vm.power_off()
}

pub(crate) fn contains(output: &str, expected: &str) -> Result<(), String> {
    if output.contains(expected) {
        return Ok(());
    }
    Err(format!("Expected \"{expected}\" in:\n{output}"))
}
