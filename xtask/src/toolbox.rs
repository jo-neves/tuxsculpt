//! Builds the toolbox and its live ISO in a container, and tries every way to use them in virtual
//! machines: installing from the ISO with Secure Boot on, repairing systems, installing from a
//! running Linux, and installing over the network without questions.

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    drift::listing::output,
    e2e::{
        AGREE, INSTALL_LIMIT, LABEL, PASSWORD, USER, build_static, contains,
        distros::WHAT_WENT_WRONG,
        folder, is_unmounted, new_disk, step,
        vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm},
        write,
    },
};

const IMAGE: &str = "docker.io/library/debian:trixie";
const LIVE: &str = "live-iso";
const DISK_BYTES: u64 = 16 << 30;
const MEMORY: &str = "4G";
const HOSTNAME: &str = "planted-host";
const PASSPHRASE: &str = "planted-passphrase-2";
/// Where the shared folder is on the live and the installed systems.
const SHARED: &str = "/mnt/shared";
/// The host's address, for a virtual machine.
pub(crate) const HOST: &str = "10.0.2.2";
const SECURE_BOOT_IS_ON: &str = "test \"$(od -An -tu1 -j4 -N1 \
     /sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c | tr -d ' ')\" = 1";
/// Deletes the bootloader and every initramfs of the system on a disk. With "foreign", also what
/// tuxsculpt remembers, so that the system looks like another installer's.
const BREAK: &str = r#"set -eu
disk=$(readlink -f "/dev/disk/by-id/virtio-$1")
parts() { lsblk --noheadings --raw --paths --output PATH,FSTYPE "$disk" | awk -v type="$1" '$2 ~ type { print $1 }'; }
# An encrypted system with GRUB has its own partition for /boot, before the one of the system.
boot=$(parts 'LUKS|ext4|btrfs' | head -n 1)
root=$(parts 'LUKS|ext4|btrfs' | tail -n 1)
esp=$(parts vfat)
[ "$boot" != "$root" ] || boot=
if cryptsetup isLuks "$root"; then
    printf %s "$PASSPHRASE" | cryptsetup open --key-file - "$root" broken
    root=/dev/mapper/broken
fi
mkdir -p /mnt/broken /mnt/esp
mount "$root" /mnt/broken
mount "$esp" /mnt/esp
top=/mnt/broken
[ ! -d "$top/@" ] || top="$top/@"
[ -z "$boot" ] || mount "$boot" "$top/boot"
find "$top/boot" -maxdepth 1 -type f -name 'init*' -print -delete
find /mnt/esp -type f \( -iname '*.efi' -o -name 'init*' \) -print -delete
[ "$2" != foreign ] || rm -r "$top/var/lib/tuxsculpt"
[ -z "$boot" ] || umount "$top/boot"
umount /mnt/broken /mnt/esp
[ ! -e /dev/mapper/broken ] || cryptsetup close broken
"#;

/// Which computers a build is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Variant {
    Standard,
    /// Macs with a T2 chip, whose keyboard needs another kernel.
    T2,
}

impl Variant {
    /// The name that `iso/build.sh` knows it by.
    fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::T2 => "t2",
        }
    }

    fn folder(self) -> &'static str {
        match self {
            Self::Standard => "toolbox",
            Self::T2 => "toolbox-t2",
        }
    }
}

/// Reads the options of `cargo xtask toolbox`: whether to build a release, and for what.
pub(crate) fn build_options(options: &[&str]) -> Result<(bool, Variant), String> {
    let known = ["--release", "--t2"];
    if let Some(option) = options.iter().find(|option| !known.contains(option)) {
        return Err(format!(
            "There's no option \"{option}\". Use --release or --t2."
        ));
    }
    let variant = if options.contains(&"--t2") {
        Variant::T2
    } else {
        Variant::Standard
    };
    Ok((options.contains(&"--release"), variant))
}

/// The test of the build for Macs.
const T2: &str = "t2";

/// A test's name, and what runs it.
type Test = (&'static str, fn() -> Result<(), String>);

/// A system that's installed from the ISO.
struct System {
    name: &'static str,
    distro: &'static str,
    loader: &'static str,
    filesystem: &'static str,
    encrypted: bool,
    /// Starts with Secure Boot on.
    is_signed: bool,
}

const SYSTEMS: [System; 6] = [
    System {
        name: "iso-debian",
        distro: "debian",
        loader: "grub",
        filesystem: "ext4",
        encrypted: false,
        is_signed: true,
    },
    System {
        name: "iso-ubuntu",
        distro: "ubuntu",
        loader: "grub",
        filesystem: "ext4",
        encrypted: true,
        is_signed: true,
    },
    System {
        name: "iso-fedora",
        distro: "fedora",
        loader: "grub",
        filesystem: "btrfs",
        encrypted: false,
        is_signed: true,
    },
    System {
        name: "iso-arch",
        distro: "arch",
        loader: "systemd-boot",
        filesystem: "btrfs",
        encrypted: true,
        is_signed: false,
    },
    System {
        name: "iso-alpine",
        distro: "alpine",
        loader: "grub",
        filesystem: "ext4",
        encrypted: false,
        is_signed: false,
    },
    System {
        name: "iso-gentoo",
        distro: "gentoo",
        loader: "grub",
        filesystem: "btrfs",
        encrypted: true,
        is_signed: false,
    },
];

/// Installed by [`direct`], from the first system.
const DIRECT: System = System {
    name: "direct-arch",
    distro: "arch",
    loader: "systemd-boot",
    filesystem: "ext4",
    encrypted: false,
    is_signed: false,
};

/// Installed by [`network`].
const NETWORK: &str = "network-debian";

impl System {
    fn is_alpine(&self) -> bool {
        self.distro == "alpine"
    }

    fn is_gentoo(&self) -> bool {
        self.distro == "gentoo"
    }

    /// Returns whether `OpenRC` starts it.
    fn has_openrc(&self) -> bool {
        self.is_alpine() || self.is_gentoo()
    }

    fn firmware(&self) -> Firmware {
        if self.is_signed {
            Firmware::SecureBoot
        } else {
            Firmware::Uefi
        }
    }

    fn config(&self) -> Value {
        let encryption = self
            .encrypted
            .then(|| json!({ "luks": true, "passphrase": { "secret": "disk_passphrase" } }));
        json!({
            "distro": { "name": self.distro },
            "init": self.has_openrc().then_some("openrc"),
            "gentoo": self.is_gentoo().then(|| json!({
                "accept_licenses": ["@BINARY-REDISTRIBUTABLE"],
            })),
            "disk": {
                "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                "filesystem": self.filesystem,
                "swap": { "type": "zram" },
            },
            "encryption": encryption,
            "boot": {
                "loader": self.loader,
                "firmware": "uefi",
                // Without a signature, Secure Boot has to be turned off before it starts.
                "secure_boot": (!self.is_signed).then_some("none"),
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "Europe/Lisbon" },
            "network": { "hostname": HOSTNAME, "manager": "networkmanager" },
            "users": { "accounts": [{
                "name": USER,
                "admin": true,
                "password": { "secret": "e2e_user" },
                // Alpine's own shell doesn't tell the console when it's ready.
                "login_shell": self.is_alpine().then_some("bash"),
            }] },
        })
    }
}

/// Builds the toolbox, its kernel and the live ISO in `target/toolbox`, or `target/toolbox-t2`.
pub(crate) fn build(options: &[&str]) -> Result<String, String> {
    let (is_release, variant) = build_options(options)?;
    let program = build_static(is_release)?;
    let results = results(variant);
    fs::create_dir_all(&results).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    step("Building the toolbox");
    // It mounts filesystems, so it needs more rights than other containers. With Podman, they end at
    // the rights of whoever runs this. With Docker, they would be root's.
    let status = Command::new("podman")
        .args(["run", "--rm", "--privileged"])
        .args(["--security-opt", "label=disable"])
        .arg(volume(&recipe(), "/recipe:ro")?)
        .arg(volume(&program, "/tuxsculpt:ro")?)
        .arg(volume(&results, "/out")?)
        // Each keeps its own, because live-build would mix up their packages.
        .arg(format!("--volume={}:/work", work(variant)))
        .arg(format!("--env=VARIANT={}", variant.name()))
        .args([IMAGE, "sh", "/recipe/build.sh"])
        .status()
        .map_err(|error| format!("Couldn't start Podman: {error}."))?;
    if !status.success() {
        return Err("Building the toolbox failed.".to_owned());
    }
    Ok(format!("The toolbox is in {}.", results.display()))
}

fn recipe() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../iso")
}

/// Returns the name of the volume that keeps a variant's downloads and packages.
fn work(variant: Variant) -> String {
    format!("tuxsculpt-{}", variant.folder())
}

/// Returns the option that shows a file or folder to a container.
fn volume(from: &Path, to: &str) -> Result<String, String> {
    let from = from.canonicalize();
    from.map(|from| format!("--volume={}:{to}", from.display()))
        .map_err(|error| format!("Couldn't find a file: {error}."))
}

/// Downloads the source code of everything in the last build. Publishing the toolbox needs it. With
/// `only_check`, it only checks that all of it can still be downloaded.
pub(crate) fn sources(options: &[&str], only_check: bool) -> Result<String, String> {
    let (_, variant) = build_options(options)?;
    let folder = results(variant).join("sources");
    fs::create_dir_all(&folder).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    step(if only_check {
        "Checking the source code"
    } else {
        "Downloading the source code"
    });
    let status = Command::new("podman")
        .args(["run", "--rm", "--security-opt", "label=disable"])
        .arg(volume(&recipe(), "/recipe:ro")?)
        .arg(volume(&folder, "/out")?)
        .arg(format!("--volume={}:/work:ro", work(variant)))
        .args(only_check.then_some("--env=LIST_ONLY=yes"))
        .args([IMAGE, "bash", "/recipe/sources.sh"])
        .status()
        .map_err(|error| format!("Couldn't start Podman: {error}."))?;
    if !status.success() {
        return Err(if only_check {
            "Some source code can't be downloaded. The reason is above.".to_owned()
        } else {
            "Downloading the source code failed.".to_owned()
        });
    }
    if only_check {
        return Ok("All source code can be downloaded.".to_owned());
    }
    Ok(format!("The source code is in {}.", folder.display()))
}

/// Tries the last build in every way, or only in the ones in `names`. "t2" tries the other build, so
/// it only runs when it's named.
pub(crate) fn test(names: &[&str]) -> Result<String, String> {
    let all: [Test; 6] = [
        ("install", install),
        ("start", start_all),
        ("rescue", rescue),
        ("direct", direct),
        ("network", network),
        (T2, start_t2),
    ];
    let is_known = |name: &&str| all.iter().any(|(known, _)| known == name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no test named \"{name}\"."));
    }
    for (name, run) in all {
        if names.contains(&name) || names.is_empty() && name != T2 {
            run()?;
        }
    }
    Ok("The toolbox works.".to_owned())
}

pub(crate) fn results(variant: Variant) -> PathBuf {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
    target.join(variant.folder())
}

fn disk(name: &str) -> PathBuf {
    folder().join(format!("{name}.img"))
}

fn secrets() -> String {
    format!("env tuxsculpt_e2e_user={PASSWORD} tuxsculpt_disk_passphrase={PASSPHRASE}")
}

/// Creates the folder that the machines see, with `files` in it.
fn share(name: &str, files: &[(String, String)]) -> Result<PathBuf, String> {
    let shared = folder().join(format!("shared-{name}"));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    for (name, text) in files {
        write(&shared.join(name), text)?;
    }
    Ok(shared)
}

/// Returns a setup that only differs in what each test needs.
fn setup<'a>(
    name: &'a str,
    firmware: Firmware,
    same_computer_as: Option<&'a str>,
    disks: &'a [PathBuf],
) -> Setup<'a> {
    Setup {
        name,
        firmware,
        same_computer_as,
        iso: None,
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: None,
        disks,
        has_sata: false,
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    }
}

/// Starts the ISO with Secure Boot on, with the disks of all systems.
fn start_iso(name: &str, computer: Option<&str>, shared: &Path) -> Result<Vm, String> {
    let disks: Vec<_> = SYSTEMS.iter().map(|system| disk(system.name)).collect();
    let iso = results(Variant::Standard).join("tuxsculpt.iso");
    let setup = Setup {
        iso: Some(&iso),
        shared: Some((shared, LABEL)),
        ..setup(name, Firmware::SecureBoot, computer, &disks)
    };
    step("Starting the ISO with Secure Boot on");
    let mut live = Vm::start(&folder(), &setup)?;
    live.open_shell(Duration::from_mins(5))?;
    live.run(SECURE_BOOT_IS_ON)?;
    // Nothing the image has can fail while it starts.
    let state = live.run("systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    live.run(&format!(
        "mkdir -p {SHARED} && mount -o ro /dev/disk/by-label/{LABEL} {SHARED}"
    ))?;
    live.run(LOOKS_UP_NAMES)?;
    Ok(live)
}

/// Starts the ISO for Macs with a T2 chip. The virtual machine has no such chip, so this only shows
/// that the image starts and has the kernel and drivers.
fn start_t2() -> Result<(), String> {
    let iso = results(Variant::T2).join("tuxsculpt.iso");
    let setup = Setup {
        iso: Some(&iso),
        ..setup("live-t2", Firmware::Uefi, None, &[])
    };
    step("Starting the ISO for Macs with a T2 chip");
    let mut live = Vm::start(&folder(), &setup)?;
    live.open_shell(Duration::from_mins(5))?;
    // Without the chip, the last driver waits for it (error 517). Nothing else may fail.
    live.run("systemctl is-system-running --wait || true")?;
    let failed = live.run("systemctl list-units --failed --plain --no-legend")?;
    if failed
        .lines()
        .any(|unit| !unit.starts_with("systemd-modules-load.service"))
    {
        return Err(format!("Some services failed:\n{failed}"));
    }
    let loaded = live.run("journalctl --boot --no-pager --unit systemd-modules-load")?;
    contains(&loaded, "'t2bce_vhci': Unknown error 517")?;
    contains(&live.run("uname -r")?, "-t2-")?;
    contains(
        &live.run("cat /proc/cmdline")?,
        "intel_iommu=on iommu=pt pm_async=off",
    )?;
    for driver in ["t2bce_vhci", "hid-appletb-kbd", "brcmfmac", "apfs"] {
        live.run(&format!("modinfo {driver} > /dev/null"))?;
    }
    live.run("lsmod | grep -q t2bce_core && test -x /usr/bin/get-apple-firmware")?;
    live.run(LOOKS_UP_NAMES)?;
    live.power_off()
}

/// Shows the end of the log when something failed.
fn explained<T>(vm: &mut Vm, result: Result<T, String>) -> Result<T, String> {
    if result.is_err()
        && let Ok(log) = vm.run(WHAT_WENT_WRONG)
    {
        step(&log);
    }
    result
}

/// Installs each distro from the ISO.
fn install() -> Result<(), String> {
    let configs = SYSTEMS.iter().map(|system| {
        let config = format!("{:#}\n", system.config());
        (format!("{}.json", system.name), config)
    });
    let shared = share("iso", &configs.collect::<Vec<_>>())?;
    for system in &SYSTEMS {
        new_disk(&disk(system.name), DISK_BYTES)?;
    }
    let mut live = start_iso(LIVE, None, &shared)?;
    for system in &SYSTEMS {
        step(&format!("Installing from the ISO: {}", system.name));
        // Without "--auto-install-tools", because the image has everything.
        let apply = format!(
            "{} tuxsculpt apply -c {SHARED}/{}.json {AGREE}",
            secrets(),
            system.name
        );
        let result = live.run_within(&apply, INSTALL_LIMIT);
        explained(&mut live, result)?;
        is_unmounted(&mut live)?;
    }
    live.power_off()
}

fn start_all() -> Result<(), String> {
    SYSTEMS
        .iter()
        .try_for_each(|system| starts(system, "start", None)?.power_off())
}

/// Starts an installed system, signs in and checks that everything runs. `more` has another disk and
/// a shared folder.
fn starts(system: &System, prefix: &str, more: Option<(&[PathBuf], &Path)>) -> Result<Vm, String> {
    let name = format!("{prefix}-{}", system.name);
    step(&format!("Starting: {name}"));
    let mut disks = vec![disk(system.name)];
    disks.extend(
        more.into_iter()
            .flat_map(|(disks, _)| disks.iter().cloned()),
    );
    let setup = Setup {
        shared: more.map(|(_, shared)| (shared, LABEL)),
        ..setup(&name, system.firmware(), None, &disks)
    };
    let mut vm = Vm::start(&folder(), &setup)?;
    if system.encrypted {
        vm.unlock(PASSPHRASE, Duration::from_mins(3))?;
    }
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    vm.run(&format!(
        ". /etc/os-release && test \"$ID\" = {}",
        system.distro
    ))?;
    if system.is_signed {
        vm.run(&format!(
            "sudo sh -c '{}'",
            SECURE_BOOT_IS_ON.replace("' '", "\" \"")
        ))?;
    }
    if !system.has_openrc() {
        let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
        contains(&state, "running")?;
    }
    if system.distro == "fedora" {
        vm.run("test \"$(getenforce)\" = Enforcing")?;
    }
    vm.run(LOOKS_UP_NAMES)?;
    Ok(vm)
}

/// Breaks every system, repairs it from the ISO, and starts it. Then does it again without what
/// `tuxsculpt` knows about them.
fn rescue() -> Result<(), String> {
    undoes()?;
    let shared = share("rescue", &[("break.sh".to_owned(), BREAK.to_owned())])?;
    for kind in ["own", "foreign"] {
        let name = format!("rescue-{kind}");
        // The computer they were installed on knows their bootloaders.
        let mut live = start_iso(&name, Some(LIVE), &shared)?;
        for system in &SYSTEMS {
            step(&format!("Breaking and repairing ({kind}): {}", system.name));
            let name = system.name;
            live.run(&format!(
                "PASSPHRASE={PASSPHRASE} sh {SHARED}/break.sh {name} {kind}"
            ))?;
            let result = repairs(&mut live, name, kind == "own");
            explained(&mut live, result)?;
            is_unmounted(&mut live)?;
        }
        live.power_off()?;
        for system in &SYSTEMS {
            starts(system, &name, None)?.power_off()?;
        }
    }
    Ok(())
}

/// Changes a system while it runs, and undoes that from the ISO.
fn undoes() -> Result<(), String> {
    let [system, ..] = &SYSTEMS;
    let mut config = system.config();
    config["apps"] = json!({ "catalog": ["neovim"] });
    let shared = share("undo", &[("new.json".to_owned(), format!("{config:#}\n"))])?;
    fs::copy(build_static(false)?, shared.join("tuxsculpt"))
        .map_err(|error| format!("Couldn't copy tuxsculpt: {error}."))?;
    let mut vm = starts(system, "change", Some((&[], &shared)))?;
    vm.run(&format!(
        "sudo mkdir -p {SHARED} && sudo mount -o ro /dev/disk/by-label/{LABEL} {SHARED} && \
         sudo install -m 755 {SHARED}/tuxsculpt /usr/local/bin/tuxsculpt-new && \
         sudo tuxsculpt-new apply -c {SHARED}/new.json --yes && command -v nvim"
    ))?;
    vm.power_off()?;
    let mut live = start_iso("rescue-undo", Some(LIVE), &shared)?;
    let device = live.run(&format!(
        "lsblk --noheadings --raw --paths --output PATH,FSTYPE \
         /dev/disk/by-id/virtio-{} | awk '$2 == \"ext4\" {{ print $1 }}'",
        system.name
    ))?;
    let rescue = format!("tuxsculpt rescue --system {}", device.trim());
    let result = live.run(&format!("{rescue} --fix undo --yes --json"));
    let result = explained(&mut live, result)?;
    contains(&result, "\"problems\": []")?;
    live.run(&format!(
        "echo '! command -v nvim && test ! -e /var/lib/tuxsculpt/rescue' | {rescue} --shell"
    ))?;
    live.power_off()
}

fn repairs(live: &mut Vm, name: &str, is_managed: bool) -> Result<(), String> {
    // The system isn't necessarily on the disk's first partition of its kind, so this asks.
    let survey = live.run(&format!("{} tuxsculpt rescue --json", secrets()))?;
    let disk = live.run(&format!("readlink -f /dev/disk/by-id/virtio-{name}"))?;
    let survey: Value = serde_json::from_str(survey.trim())
        .map_err(|error| format!("The survey isn't JSON: {error}.\n{survey}"))?;
    let found = survey["systems"].as_array().into_iter().flatten();
    let found = found
        .clone()
        .find(|found| {
            let device = found["device"].as_str().unwrap_or_default();
            device.starts_with(disk.trim())
        })
        .ok_or_else(|| format!("{name} wasn't found in:\n{survey:#}"))?;
    let problems = format!("{:#}", found["problems"]);
    for code in ["no_bootloader", "no_initramfs"] {
        contains(&problems, code)?;
    }
    if found["managed"] != is_managed {
        return Err(format!("\"managed\" is wrong in:\n{found:#}"));
    }
    let device = found["device"].as_str().unwrap_or_default();
    let repair = format!("{} tuxsculpt rescue --system {device}", secrets());
    let fixes = "--fix bootloader --fix initramfs";
    live.run_with_code(&format!("{repair} {fixes}"), 5)?;
    let repaired = live.run(&format!("{repair} {fixes} --yes --json"))?;
    contains(&repaired, "\"problems\": []")?;
    let inside = live.run(&format!(
        "echo 'cat /etc/hostname; exit' | {repair} --shell"
    ))?;
    contains(&inside, HOSTNAME)
}

/// Installs to a second disk from a running system, which stays as it is.
fn direct() -> Result<(), String> {
    let [host, ..] = &SYSTEMS;
    let program = build_static(false)?;
    let own = host.config();
    let config = |value: &Value| format!("{value:#}\n");
    let shared = share(
        "direct",
        &[
            ("direct.json".to_owned(), config(&DIRECT.config())),
            ("own.json".to_owned(), config(&own)),
        ],
    )?;
    fs::copy(&program, shared.join("tuxsculpt"))
        .map_err(|error| format!("Couldn't copy tuxsculpt: {error}."))?;
    // Too large for the shared folder, so it's a disk.
    let toolbox = disk("toolbox");
    fs::copy(
        results(Variant::Standard).join("toolbox.squashfs"),
        &toolbox,
    )
    .map_err(|error| format!("Couldn't copy the toolbox: {error}."))?;
    new_disk(&disk(DIRECT.name), DISK_BYTES)?;
    let disks = [disk(DIRECT.name), toolbox];
    let mut vm = starts(host, "direct", Some((&disks, &shared)))?;
    vm.run(&format!(
        "sudo mkdir -p {SHARED} && sudo mount -o ro /dev/disk/by-label/{LABEL} {SHARED} && \
         sudo install -m 755 {SHARED}/tuxsculpt /usr/local/bin/tuxsculpt-new && \
         sudo dd if=/dev/disk/by-id/virtio-toolbox of=/var/tmp/toolbox.squashfs bs=4M status=none"
    ))?;
    let packages = vm.run("dpkg -l | sha256sum")?;
    let apply = |config: &str| {
        format!(
            "sudo {} tuxsculpt-new apply --mode install --via direct \
             --toolbox /var/tmp/toolbox.squashfs -c {SHARED}/{config}.json {AGREE}",
            secrets()
        )
    };
    step("Installing to a second disk from a running system");
    // The disk that this system runs from.
    let refused = vm.run_with_code(&format!("{} --json", apply("own")), 2)?;
    contains(&refused, "disk_in_use")?;
    let result = vm.run(&apply("direct"));
    if result.is_err()
        && let Ok(log) = vm.run("sudo tail -c 6000 /run/tuxsculpt/tuxsculpt.log; lsblk")
    {
        step(&log);
    }
    result?;
    is_unmounted(&mut vm)?;
    vm.run("sudo test ! -e /run/tuxsculpt/config.json")?;
    if vm.run("dpkg -l | sha256sum")? != packages {
        return Err("Installing changed the packages of the running system.".to_owned());
    }
    vm.power_off()?;
    starts(&DIRECT, "start", None)?.power_off()
}

/// Installs a server without questions, from a network that offers the toolbox. Then starts it with
/// settings for cloud-init.
fn network() -> Result<(), String> {
    let root = folder();
    let web = root.join("web");
    fs::create_dir_all(&web).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    let hash = output(Command::new("openssl").args(["passwd", "-6", PASSWORD]))?;
    let config = network_config(hash.trim());
    write(&web.join("config.json"), &format!("{config:#}\n"))?;
    let hash = output(
        Command::new("sha256sum")
            .arg("config.json")
            .current_dir(&web),
    )?;
    let hash = hash.split_whitespace().next().unwrap_or_default();
    let certificate = certificate(&web)?;
    let (files, configs) = (port()?, port()?);
    let toolbox = results(Variant::Standard);
    let _files = Server::of_files(&toolbox, files)?;
    let _configs = Server::start(
        Command::new("openssl")
            .args(["s_server", "-quiet", "-WWW", "-cert", "certificate.pem"])
            .args(["-key", "key.pem", "-accept"])
            .arg(format!("127.0.0.1:{configs}"))
            .current_dir(&web),
    )?;
    let script = |options: &str| {
        format!(
            "#!ipxe\n\
             kernel http://{HOST}:{files}/vmlinuz initrd=initrd.img boot=live \
             fetch=http://{HOST}:{files}/toolbox.squashfs console=ttyS0 \
             tuxsculpt.config=https://{HOST}:{configs}/config.json \
             systemd.setenv=TUXSCULPT_TEST_AUTHORITY={certificate} {options}\n\
             initrd http://{HOST}:{files}/initrd.img\n\
             boot\n"
        )
    };
    let start = root.join("start.ipxe");
    let disks = [disk(NETWORK)];
    let setup = Setup {
        network_start: Some(&start),
        tpm2: None,
        memory: "6G",
        ..setup("network", Firmware::Bios, None, &disks)
    };
    new_disk(&disks[0], DISK_BYTES)?;
    // An empty disk has nothing to lose.
    output(Command::new("mkfs.ext4").arg("-q").arg(&disks[0]))?;

    step("Starting over the network without agreeing to lose data");
    let hash = format!("tuxsculpt.config_sha256={hash}");
    write(&start, &script(&hash))?;
    let mut vm = Vm::start(&root, &setup)?;
    vm.expect(&["--i-understand-data-risk"], Duration::from_mins(10))?;
    drop(vm);

    step("Installing over the network without questions");
    write(
        &start,
        &script(&format!("{hash} tuxsculpt.i_understand_data_risk")),
    )?;
    let mut vm = Vm::start(&root, &setup)?;
    let (found, _) = vm.expect(&["Installed", "Error: "], Duration::from_mins(30))?;
    if found != 0 {
        let (_, error) = vm.expect(&["\n"], Duration::from_mins(1))?;
        return Err(format!("Installing over the network failed: {error}"));
    }
    // It restarts by itself.
    vm.stops(Duration::from_mins(2))?;

    step("Starting it with settings for cloud-init");
    let seed = share(
        "seed",
        &[
            (
                "user-data".to_owned(),
                "#cloud-config\nwrite_files:\n- path: /etc/from-seed\n  content: planted\n"
                    .to_owned(),
            ),
            ("meta-data".to_owned(), "instance-id: e2e\n".to_owned()),
        ],
    )?;
    let setup = Setup {
        shared: Some((&seed, LABEL)),
        ..self::setup("start-network", Firmware::Bios, None, &disks)
    };
    let mut vm = Vm::start(&root, &setup)?;
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let state = vm.run("sudo cloud-init status --wait")?;
    contains(&state, "done")?;
    vm.run("grep planted /etc/from-seed")?;
    vm.power_off()
}

fn network_config(password_hash: &str) -> Value {
    json!({
        "distro": { "name": "debian" },
        "disk": {
            "target": format!("/dev/disk/by-id/virtio-{NETWORK}"),
            "filesystem": "ext4",
            "swap": { "type": "zram" },
        },
        "boot": {
            "loader": "grub",
            "firmware": "bios",
            "timeout_seconds": 1,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "network": { "hostname": HOSTNAME, "manager": "networkmanager" },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            // Nobody is there to type a password.
            "password_hash": password_hash,
        }] },
        // cloud-init creates the server's keys.
        "security": { "ssh": { "enable": true, "root_login": false } },
        "services": { "cloud_init": true },
    })
}

/// Creates a certificate for this computer's address, and returns it as Base64.
fn certificate(folder: &Path) -> Result<String, String> {
    output(
        Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-nodes", "-days", "2"])
            .args(["-pkeyopt", "ec_paramgen_curve:prime256v1"])
            .args(["-keyout", "key.pem", "-out", "certificate.pem"])
            .args(["-subj", "/CN=e2e", "-addext"])
            .arg(format!("subjectAltName=IP:{HOST}"))
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .current_dir(folder),
    )?;
    let text = fs::read_to_string(folder.join("certificate.pem"))
        .map_err(|error| format!("Couldn't read the certificate: {error}."))?;
    Ok(text
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect())
}

/// Returns a port that nothing uses.
pub(crate) fn port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| format!("Couldn't find a free port: {error}."))
}

/// A server that stops when dropped.
pub(crate) struct Server(Child);

impl Server {
    /// Offers the files in `folder` to virtual machines, at `http://<HOST>:<port>/`.
    pub(crate) fn of_files(folder: &Path, port: u16) -> Result<Self, String> {
        Self::start(
            Command::new("python3")
                .args(["-I", "-m", "http.server", "--bind", "127.0.0.1"])
                .arg("--directory")
                .arg(folder)
                .arg(port.to_string()),
        )
    }

    fn start(command: &mut Command) -> Result<Self, String> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Self)
            .map_err(|error| format!("Couldn't start a server: {error}."))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // It fails when the server already stopped.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "$6$salt$wZU8LXJfJJqoagopbB7RuK6JEotEMZ0CQDy0phpPAuLMYQFcmf6L6BdAbs/Q7w7o1qsZ9pFqFVY4yuUSWgaYt1";

    #[test]
    fn every_config_is_valid() {
        let own = SYSTEMS.iter().chain([&DIRECT]).map(System::config);
        for config in own.chain([network_config(HASH)]) {
            let parsed = serde_json::from_value(config.clone()).unwrap();
            let result = tuxsculpt::plan::plan(&parsed, None, jiff::Zoned::now().date());
            assert!(result.is_ok(), "{config:#}\n{result:?}");
        }
    }

    #[test]
    fn each_variant_has_its_own_folder() {
        assert_eq!(build_options(&[]), Ok((false, Variant::Standard)));
        let options = build_options(&["--release", "--t2"]);
        assert_eq!(options, Ok((true, Variant::T2)));
        assert!(results(Variant::T2).ends_with("target/toolbox-t2"));
        assert!(build_options(&["--t3"]).unwrap_err().contains("--t3"));
    }

    #[test]
    fn a_test_that_does_not_exist_is_refused() {
        assert!(test(&["instal"]).unwrap_err().contains("instal"));
    }
}
