//! Installing from Windows and macOS, with pretended programs of theirs. `tuxsculpt` only acts as if it
//! ran there in builds for tests.

#![cfg(unix)]

use std::{
    fs,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use tempfile::TempDir;

const MARK: &[u8] = b"tuxsculpt-handover-1\n";
const SPACE: usize = 1 << 20;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const WINDOWS_GUID: &str = "aaaaaaaa-0000-0000-0000-000000000003";
const TEMPORARY_GUID: &str = "aaaaaaaa-0000-0000-0000-000000000009";
const OWN_DISK: &str = "/dev/tuxsculpt/11111111-0000-0000-0000-000000000000";
const SECOND_DISK: &str = "/dev/tuxsculpt/22222222-0000-0000-0000-000000000000";
const AGREED: [&str; 2] = ["--yes", "--i-understand-data-risk"];

/// Answers each script by what its first comment says, and writes down what changes something.
const POWERSHELL: &str = r#"script=$(cat)
say() { echo "$*" >> "$PC/changes"; }
case $script in
*"Prints this computer's hardware"*) cat "$PC/hardware.json" ;;
*"Describes the partition that Windows"*) cat "$PC/system.json" ;;
*"Changes the size of a partition"*)
    say "resize $TUXSCULPT_PARTITION $TUXSCULPT_SIZE"
    cat "$PC/resized.json" ;;
*"Creates the temporary partition"*)
    say "create $TUXSCULPT_DISK $TUXSCULPT_SIZE $TUXSCULPT_LABEL"
    mkdir -p "$PC/temporary"
    echo "{\"id\":\"{AAAAAAAA-0000-0000-0000-000000000009}\",\"folder\":\"$PC/temporary\"}" ;;
*"Lets another system use the disk"*) say ready ;;
*"Adds an entry to the firmware"*)
    say "entry $TUXSCULPT_PARTITION $TUXSCULPT_NAME from=${TUXSCULPT_FROM#"$PC/"} $TUXSCULPT_FILE"
    [ ! -e "$PC/no-entry" ] || { echo "No room in the firmware." >&2; exit 1; }
    echo '{"entry":"{99999999-0000-0000-0000-000000000000}"}' ;;
*"Removes the temporary partition"*) say "remove $TUXSCULPT_PARTITION $TUXSCULPT_ENTRY" ;;
*"Removes everything from a disk"*) say "clear $TUXSCULPT_DISK" ;;
*) echo "An unknown script" >&2; exit 1 ;;
esac"#;

const WSL: &str = r#"echo "wsl $*" >> "$PC/changes"
case $1 in
--version) [ ! -e "$PC/no-wsl" ] ;;
--unmount) if [ -e "$PC/keeps-disk" ]; then echo The disk is busy. >&2; exit 1; fi ;;
--distribution) if [ "$6" = cat ]; then echo what went wrong; exit; fi
   cat > "$PC/handed-over.json"; echo installed; exit "${INSTALL_CODE:-0}" ;;
esac"#;

/// A computer with pretended programs.
struct Computer {
    folder: TempDir,
    variable: &'static str,
}

impl Computer {
    fn new(variable: &'static str) -> Self {
        let computer = Self {
            folder: TempDir::new().unwrap(),
            variable,
        };
        fs::create_dir(computer.path("bin")).unwrap();
        fs::write(computer.path("changes"), "").unwrap();
        fs::write(computer.path("toolbox-wsl.tar.gz"), "").unwrap();
        fs::write(computer.path("tuxsculpt.iso"), iso()).unwrap();
        computer
    }

    /// A computer with Windows on its first disk, a second disk, a new one and a USB stick.
    fn windows() -> Self {
        let pc = Self::new("TUXSCULPT_TEST_WINDOWS");
        pc.program("powershell.exe", POWERSHELL);
        pc.program("wsl.exe", WSL);
        pc.write("hardware.json", &windows_hardware());
        pc.write(
            "system.json",
            &json!({ "is_administrator": true, "disk": 0, "free": 0,
                     "partition": format!("{{{}}}", WINDOWS_GUID.to_uppercase()) }),
        );
        pc.write("resized.json", &json!({ "fits": true, "smallest": 1 }));
        pc
    }

    fn intel_mac() -> Self {
        let mac = Self::new("TUXSCULPT_TEST_MACOS");
        mac.program(
            "sysctl",
            "case $2 in hw.model) echo MacBookPro15,1 ;; *brand_string) echo 'Intel(R) Core(TM) i7' ;;
             *vendor) echo GenuineIntel ;; hw.logicalcpu) echo 12 ;; hw.memsize) echo 17179869184 ;; esac",
        );
        mac.program("ioreg", "echo");
        mac.program("plutil", "cat");
        mac.program("id", "echo \"${USER_ID:-0}\"");
        mac.program(
            "diskutil",
            r#"case "$1 $2 $3" in
"list -plist internal") if [ -e "$PC/added" ]; then cat "$PC/after.json"; else cat "$PC/before.json"; fi ;;
"list -plist external") echo '{"AllDisksAndPartitions":[]}' ;;
"apfs list -plist") cat "$PC/containers.json" ;;
*) echo "diskutil $*" >> "$PC/changes"
   [ "$1" != addPartition ] || touch "$PC/added" ;;
esac"#,
        );
        let part = |number: u32, size: u64, kind: &str| {
            json!({ "DeviceIdentifier": format!("disk0s{number}"), "Size": size, "Content": kind,
                    "DiskUUID": format!("AAAAAAAA-0000-0000-0000-00000000000{number}") })
        };
        let disk = |partitions: Vec<Value>| {
            json!({ "AllDisksAndPartitions": [{ "DeviceIdentifier": "disk0", "Size": 500 * GIB,
                    "Content": "GUID_partition_scheme", "Partitions": partitions }] })
        };
        let [esp, macos] = [part(1, 300 * MIB, "EFI"), part(2, 499 * GIB, "Apple_APFS")];
        mac.write("before.json", &disk(vec![esp.clone(), macos.clone()]));
        let temporary = part(9, 2 * GIB, "Microsoft Basic Data");
        mac.write("after.json", &disk(vec![esp, macos, temporary]));
        mac.write(
            "containers.json",
            &json!({ "Containers": [{ "CapacityCeiling": 499 * GIB, "CapacityFree": 400 * GIB,
                     "PhysicalStores": [{ "DeviceIdentifier": "disk0s2" }] }] }),
        );
        mac
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn write(&self, name: &str, value: &Value) {
        fs::write(self.path(name), value.to_string()).unwrap();
    }

    fn program(&self, name: &str, script: &str) {
        let path = self.path("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tuxsculpt"));
        let path = format!("{}:/usr/bin:/bin", self.path("bin").display());
        command
            .args(args)
            .current_dir(self.folder.path())
            .env("PATH", path)
            .env("PC", self.folder.path())
            .env("TUXSCULPT_TEST_FOLDER", self.path("cache"))
            .env("TUXSCULPT_TEST_STICK", self.path("stick"))
            .env(self.variable, "1");
        command
    }

    /// Runs a command, and returns its exit code and result.
    fn run(&self, args: &[&str]) -> (i32, Value) {
        let output = self.command(args).arg("--json").output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{output:?}"));
        (output.status.code().unwrap(), value)
    }

    /// Prepares a restart that installs `config`.
    fn restart(&self, config: &Value, options: &[&str]) -> (i32, Value) {
        self.write("my.json", config);
        let args = [
            "apply",
            "-c",
            "my.json",
            "--via",
            "reboot",
            "--toolbox",
            "tuxsculpt.iso",
        ];
        self.run(&[&args, options].concat())
    }

    fn changes(&self) -> Vec<String> {
        let text = fs::read_to_string(self.path("changes")).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    fn handed_over(&self) -> Value {
        let file = fs::read(self.path("temporary/tuxsculpt/handover.json")).unwrap();
        serde_json::from_slice(&file).unwrap()
    }
}

fn windows_hardware() -> Value {
    let partition = |number: u32, size: u64, filesystem: &str, guid: &str| {
        json!({ "number": number, "guid": format!("{{{}}}", guid.to_uppercase()), "size": size,
                "filesystem": filesystem, "label": null, "volume_size": size, "volume_free": size / 2,
                "is_encrypted": false })
    };
    let disk = |number: u32, bus: u32, size: u64, guid: Option<&str>, partitions: Value| {
        json!({ "number": number, "model": format!("Disk {number}"), "serial": null, "size": size,
                "bus": bus, "style": if guid.is_some() { 2 } else { 0 },
                "guid": guid.map(|guid| format!("{{{guid}}}")), "signature": null,
                "is_system": number == 0, "partitions": partitions })
    };
    let esp = partition(
        1,
        200 * MIB,
        "FAT32",
        "aaaaaaaa-0000-0000-0000-000000000001",
    );
    let windows = partition(3, 499 * GIB, "NTFS", WINDOWS_GUID);
    let data = partition(1, 99 * GIB, "NTFS", "bbbbbbbb-0000-0000-0000-000000000001");
    let guid = |path: &'static str| path.strip_prefix("/dev/tuxsculpt/");
    json!({
        "manufacturer": "LENOVO", "model": "20XW", "memory": 16 * GIB, "vendor": "GenuineIntel",
        "architecture": 9, "threads": 8, "firmware": "UEFI", "secure_boot": 0, "tpm": "", "pci": [],
        "disks": [
            disk(0, 17, 500 * GIB, guid(OWN_DISK), json!([esp, windows])),
            disk(1, 11, 100 * GIB, guid(SECOND_DISK), json!([data])),
            disk(2, 7, 8 * GIB, Some("33333333-0000-0000-0000-000000000000"), json!([])),
            disk(3, 11, 100 * GIB, None, json!([])),
        ],
    })
}

/// An archive that "tar" reads, with the parts of the live ISO that matter.
fn iso() -> Vec<u8> {
    let menu = b"menuentry \"Install\" {\n\tlinux /live/vmlinuz boot=live\n}\n";
    let mut reserved = MARK.to_vec();
    reserved.resize(SPACE, b'\n');
    // Its content starts after 1536 + 512 bytes, at a sector like on a real one.
    let files = [
        ("a", &b""[..]),
        ("boot/grub/grub.cfg", menu),
        ("tuxsculpt/handover", &reserved),
        ("boot/grub/i386-pc/core.img", b"unused"),
    ];
    let mut archive = tar::Builder::new(Vec::new());
    for (name, bytes) in files {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        archive.append_data(&mut header, name, bytes).unwrap();
    }
    archive.into_inner().unwrap()
}

fn config(disk: &Value) -> Value {
    json!({
        "distro": { "name": "debian" },
        "disk": disk,
        "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "me" } }] },
    })
}

fn next_to_windows() -> Value {
    let mut config = config(&json!({ "target": OWN_DISK, "scheme": "dual-boot" }));
    config["dual_boot"] = json!({ "system": "windows", "linux_size": "100G" });
    config
}

fn codes(reply: &Value) -> Vec<&str> {
    let problems = reply["problems"].as_array().unwrap().iter();
    problems
        .map(|problem| problem["code"].as_str().unwrap())
        .collect()
}

/// What the temporary partition gets: the ISO's size and 256 MiB, in whole MiB.
fn temporary_bytes(computer: &Computer) -> u64 {
    let iso = fs::metadata(computer.path("tuxsculpt.iso")).unwrap().len();
    (iso + 256 * MIB).div_ceil(MIB) * MIB
}

#[test]
fn a_restart_makes_room_once_and_hands_everything_over() {
    let pc = Computer::windows();
    let (code, reply) = pc.restart(&next_to_windows(), &AGREED);
    assert_eq!(code, 0, "{reply:#}");
    assert_eq!(reply["reboot_required"], true);
    assert_eq!(reply["choose_at_start"], false);
    let temporary = temporary_bytes(&pc);
    let left = 499 * GIB - (100 * GIB + temporary);
    assert_eq!(
        pc.changes(),
        [
            format!("resize {{{WINDOWS_GUID}}} {left}"),
            format!("create 0 {temporary} TUXSCULPT"),
            "ready".to_owned(),
            r"entry  Install Linux with tuxsculpt from=temporary/EFI/boot \EFI\tuxsculpt-start\BOOTX64.EFI"
                .to_owned(),
        ]
    );
    let handover = pc.handed_over();
    assert_eq!(handover["way"], "restart");
    assert_eq!(handover["config"]["disk"]["target"], OWN_DISK);
    // The room is there already, so Linux must not make it again.
    assert_eq!(handover["config"]["dual_boot"].get("linux_size"), None);
    assert_eq!(handover["agreed"], json!(AGREED));
    let windows = format!("/dev/disk/by-partuuid/{WINDOWS_GUID}");
    assert_eq!(handover["changes"], json!([windows]));
    let menu = fs::read_to_string(pc.path("temporary/boot/grub/grub.cfg")).unwrap();
    assert!(menu.contains(&format!("tuxsculpt.handover={TEMPORARY_GUID}")));
    assert!(!pc.path("temporary/boot/grub/i386-pc").exists());
}

#[test]
fn secrets_stay_here_unless_they_are_included() {
    let pc = Computer::windows();
    let run = |options: &[&str]| {
        pc.write("my.json", &next_to_windows());
        let args = [
            "apply",
            "-c",
            "my.json",
            "--via",
            "reboot",
            "--toolbox",
            "tuxsculpt.iso",
        ];
        let mut command = pc.command(&[&args, &AGREED[..], options].concat());
        let output = command.env("tuxsculpt_me", "hunter2").output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        pc.handed_over()["secrets"].clone()
    };
    assert_eq!(run(&[]), json!({}));
    assert_eq!(run(&["--include-secrets"]), json!({ "me": "hunter2" }));
    // Without a value, there's nothing to include.
    let (code, reply) = pc.restart(
        &next_to_windows(),
        &[&AGREED[..], &["--include-secrets"]].concat(),
    );
    assert_eq!((code, codes(&reply)), (5, vec!["missing_secret"]));
}

#[test]
fn nothing_changes_before_the_user_agrees() {
    let pc = Computer::windows();
    let second = config(&json!({ "target": SECOND_DISK }));
    for config in [next_to_windows(), second.clone()] {
        let (code, reply) = pc.restart(&config, &[]);
        assert_eq!(code, 5, "{reply:#}");
        assert_eq!(codes(&reply), ["needs_confirmation"; 2], "{reply:#}");
    }
    let (code, reply) = pc.restart(&second, &["--plan-id", "another"]);
    assert_eq!((code, codes(&reply)), (3, vec!["plan_changed"]));
    assert_eq!(pc.changes(), [] as [&str; 0]);
}

#[test]
fn a_restart_that_fails_is_undone() {
    let pc = Computer::windows();
    fs::write(pc.path("no-entry"), "").unwrap();
    // Afterwards, Windows says that its partition is smaller.
    let before = windows_hardware();
    let mut after = before.clone();
    after["disks"][0]["partitions"][1]["size"] = json!(300 * GIB);
    pc.program(
        "powershell.exe",
        &format!(
            "[ ! -s \"$PC/changes\" ] || cp \"$PC/after.json\" \"$PC/hardware.json\"\n{POWERSHELL}"
        ),
    );
    pc.write("after.json", &after);
    let (code, reply) = pc.restart(&next_to_windows(), &AGREED);
    assert_eq!((code, codes(&reply)), (4, vec!["windows_failed"]));
    let message = reply["problems"][0]["message"].as_str().unwrap();
    assert!(message.contains("No room in the firmware."), "{message}");
    let changes = pc.changes();
    let undone = [
        format!("remove {{{TEMPORARY_GUID}}} "),
        format!("resize {{{WINDOWS_GUID}}} {}", 499 * GIB),
    ];
    assert!(changes.ends_with(&undone), "{changes:#?}");
    let (code, reply) = pc.run(&["prepare-dualboot", "--undo", "--yes"]);
    assert_eq!((code, &reply["changed"]), (0, &json!(false)));
}

#[test]
fn trying_again_first_undoes_the_last_time() {
    let pc = Computer::windows();
    assert_eq!(pc.restart(&next_to_windows(), &AGREED).0, 0);
    let first = pc.changes().len();
    assert_eq!(pc.restart(&next_to_windows(), &AGREED).0, 0);
    let removed = format!("remove {{{TEMPORARY_GUID}}} {{99999999-0000-0000-0000-000000000000}}");
    assert_eq!(pc.changes()[first], removed);
}

#[test]
fn room_that_was_made_before_stays_when_trying_again() {
    let pc = Computer::windows();
    let make = ["prepare-dualboot", "--linux-size", "100G"];
    assert_eq!(pc.run(&[&make[..], &AGREED].concat()).0, 0);
    let mut hardware = windows_hardware();
    hardware["disks"][0]["partitions"][1]["size"] = json!(399 * GIB);
    pc.write("hardware.json", &hardware);
    let mut system: Value =
        serde_json::from_slice(&fs::read(pc.path("system.json")).unwrap()).unwrap();
    system["free"] = json!(100 * GIB);
    pc.write("system.json", &system);
    // It's for the free space, so nothing has to become smaller.
    let mut config = next_to_windows();
    config["dual_boot"] = json!({ "system": "windows" });
    let before = pc.changes().len();
    assert_eq!(pc.restart(&config, &AGREED).0, 0);
    assert_eq!(pc.restart(&config, &AGREED).0, 0);
    fs::write(pc.path("no-entry"), "").unwrap();
    assert_eq!(pc.restart(&config, &AGREED).0, 4);
    let resized = pc.changes()[before..]
        .iter()
        .any(|line| line.starts_with("resize"));
    assert!(!resized, "{:#?}", pc.changes());
    // Asking for it still gives everything back.
    let (code, reply) = pc.run(&["prepare-dualboot", "--undo", "--yes"]);
    assert_eq!((code, &reply["changed"]), (0, &json!(true)));
    let back = format!("resize {{{WINDOWS_GUID}}} {}", 499 * GIB);
    assert_eq!(pc.changes().last(), Some(&back));
}

#[test]
fn windows_says_how_much_it_can_free() {
    let pc = Computer::windows();
    pc.write(
        "resized.json",
        &json!({ "fits": false, "smallest": 489 * GIB }),
    );
    let (code, reply) = pc.restart(&next_to_windows(), &AGREED);
    assert_eq!((code, codes(&reply)), (4, vec!["cannot_shrink"]));
    let message = reply["problems"][0]["message"].as_str().unwrap();
    assert!(message.contains("only free 10"), "{message}");
}

#[test]
fn computers_that_cannot_do_it_are_told_first() {
    let pc = Computer::windows();
    let second = config(&json!({ "target": SECOND_DISK }));
    let refused = |config: &Value| {
        let (code, reply) = pc.restart(config, &AGREED);
        (code, codes(&reply).join(" "))
    };
    let new = config(&json!({ "target": "/dev/PhysicalDrive3" }));
    assert_eq!(refused(&new), (2, "disk_without_table".to_owned()));
    let gone = config(&json!({ "target": "/dev/tuxsculpt/gone" }));
    assert_eq!(refused(&gone), (3, "disk_not_found".to_owned()));
    let mut files = second.clone();
    files["post_install"] =
        json!({ "files": [{ "source": "a.txt", "destination": "/etc/a.txt" }] });
    assert_eq!(refused(&files), (2, "local_file".to_owned()));
    let mut kernel = second.clone();
    kernel["kernel"] =
        json!({ "build": "source", "version": "7.3.11", "config": { "base": "./my.config" } });
    assert_eq!(refused(&kernel), (2, "local_file".to_owned()));

    let mut hardware = windows_hardware();
    hardware["firmware"] = json!("Legacy");
    hardware["secure_boot"] = Value::Null;
    pc.write("hardware.json", &hardware);
    pc.write(
        "system.json",
        &json!({ "is_administrator": false, "disk": 0, "free": 0, "partition": null }),
    );
    assert_eq!(refused(&second), (3, "needs_root needs_uefi".to_owned()));
    assert_eq!(pc.changes(), [] as [&str; 0]);
}

#[test]
fn a_disk_is_accepted_by_the_name_that_windows_has() {
    let pc = Computer::windows();
    let config = config(&json!({ "target": "/dev/PhysicalDrive1" }));
    pc.write("my.json", &config);
    let (_, plan) = pc.run(&["plan", "-c", "my.json"]);
    let id = ["--plan-id", plan["plan_id"].as_str().unwrap()];
    assert_eq!(pc.restart(&config, &[&AGREED[..], &id].concat()).0, 0);
    let handover = pc.handed_over();
    assert_eq!(handover["config"]["disk"]["target"], SECOND_DISK);
    let data = "/dev/disk/by-partuuid/bbbbbbbb-0000-0000-0000-000000000001";
    assert_eq!(handover["changes"], json!([data]));
}

#[test]
fn room_can_be_made_and_given_back() {
    let pc = Computer::windows();
    let make = ["prepare-dualboot", "--linux-size", "100G"];
    let (code, reply) = pc.run(&make);
    assert_eq!((code, codes(&reply).len()), (5, 2));
    assert_eq!(pc.run(&[&make[..], &AGREED].concat()).0, 0);
    let resize = |bytes: u64| format!("resize {{{WINDOWS_GUID}}} {bytes}");
    assert_eq!(pc.changes(), [resize(399 * GIB), "ready".to_owned()]);

    let mut smaller = windows_hardware();
    smaller["disks"][0]["partitions"][1]["size"] = json!(399 * GIB);
    pc.write("hardware.json", &smaller);
    let (code, reply) = pc.run(&["prepare-dualboot", "--undo", "--yes"]);
    assert_eq!((code, &reply["kept_room"]), (0, &json!(false)));
    assert_eq!(pc.changes().last(), Some(&resize(499 * GIB)));
}

#[test]
fn a_usb_stick_gets_the_config() {
    let pc = Computer::windows();
    pc.write("my.json", &config(&json!({ "target": SECOND_DISK })));
    fs::write(pc.path("stick"), "").unwrap();
    let make = |options: &[&str]| {
        let args = ["make-usb", "-c", "my.json", "--iso", "tuxsculpt.iso"];
        pc.run(&[&args, options].concat())
    };
    let (code, reply) = make(&[]);
    assert_eq!((code, codes(&reply)), (2, vec!["choose_usb_stick"]));
    let fix = reply["problems"][0]["fix"].as_str().unwrap();
    assert!(fix.contains("/dev/PhysicalDrive2 (Disk 2"), "{fix}");
    assert!(!fix.contains("Drive1"), "{fix}");
    let (code, reply) = make(&["--device", "/dev/PhysicalDrive1", AGREED[0], AGREED[1]]);
    assert_eq!((code, codes(&reply)), (2, vec!["not_a_usb_stick"]));
    let device = ["--device", "/dev/PhysicalDrive2"];
    let (code, reply) = make(&device);
    assert_eq!((code, codes(&reply).len()), (5, 2));
    assert_eq!(pc.changes(), [] as [&str; 0]);

    let (code, reply) = make(&[&device[..], &AGREED].concat());
    assert_eq!((code, &reply["has_config"]), (0, &json!(true)), "{reply:#}");
    assert_eq!(pc.changes(), ["clear 2"]);
    let stick = fs::read(pc.path("stick")).unwrap();
    let start = stick.windows(MARK.len()).position(|part| part == MARK);
    let text = &stick[start.unwrap() + MARK.len()..][..SPACE - MARK.len()];
    let handover: Value = serde_json::from_slice(text.trim_ascii()).unwrap();
    assert_eq!(handover["way"], "usb");
    assert_eq!(handover["config"]["disk"]["target"], SECOND_DISK);
    assert_eq!(handover["agreed"], json!([]));
}

#[test]
fn a_built_in_memory_card_with_windows_is_not_a_usb_stick() {
    let pc = Computer::windows();
    let mut hardware = windows_hardware();
    // Windows says that the storage of small laptops is an SD card.
    hardware["disks"][0]["bus"] = json!(12);
    pc.write("hardware.json", &hardware);
    let args = [
        "make-usb",
        "--device",
        "/dev/PhysicalDrive0",
        "--iso",
        "tuxsculpt.iso",
    ];
    let (code, reply) = pc.run(&[&args[..], &AGREED].concat());
    assert_eq!((code, codes(&reply)), (2, vec!["not_a_usb_stick"]));
    assert_eq!(pc.changes(), [] as [&str; 0]);
}

#[test]
fn a_config_for_a_mac_with_a_t2_chip_gets_its_own_iso() {
    let pc = Computer::windows();
    let mut config = config(&json!({ "target": SECOND_DISK }));
    config["kernel"] = json!({ "source": "t2linux" });
    config["package_management"] = json!({ "third_party_repos": ["t2linux"] });
    pc.write("my.json", &config);
    let args = [
        "make-usb",
        "-c",
        "my.json",
        "--device",
        "/dev/PhysicalDrive2",
    ];
    let mut command = pc.command(&[&args[..], &AGREED].concat());
    // Nothing answers there, so it stops after it said what it downloads.
    command
        .env("TUXSCULPT_TEST_RELEASE", "http://127.0.0.1:1")
        .env("TUXSCULPT_TEST_RELEASE_KEY", "none");
    let output = command.output().unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("tuxsculpt-t2.iso"), "{text}");
}

#[test]
fn another_iso_is_not_written() {
    let pc = Computer::windows();
    fs::write(pc.path("other.iso"), vec![0; 4096]).unwrap();
    let args = [
        "make-usb",
        "--device",
        "/dev/PhysicalDrive2",
        "--iso",
        "other.iso",
    ];
    let (code, reply) = pc.run(&[&args[..], &AGREED].concat());
    assert_eq!((code, codes(&reply)), (4, vec!["invalid_iso"]));
    assert_eq!(pc.changes(), [] as [&str; 0]);
}

fn in_wsl(pc: &Computer, target: &str, code: &str) -> (i32, String) {
    pc.write("my.json", &config(&json!({ "target": target })));
    let args = [
        "apply",
        "-c",
        "my.json",
        "--via",
        "wsl",
        "--toolbox",
        "toolbox-wsl.tar.gz",
    ];
    let mut command = pc.command(&[&args[..], &AGREED].concat());
    command
        .env("tuxsculpt_me", "hunter2")
        .env("INSTALL_CODE", code);
    let output = command.output().unwrap();
    let text = [output.stdout, output.stderr].concat();
    (
        output.status.code().unwrap(),
        String::from_utf8(text).unwrap(),
    )
}

#[test]
fn wsl_gets_the_disk_and_gives_it_back() {
    let pc = Computer::windows();
    let mut hardware = windows_hardware();
    let esp = &mut hardware["disks"][1]["partitions"][0];
    esp["filesystem"] = json!("FAT32");
    pc.write("hardware.json", &hardware);
    let (code, text) = in_wsl(&pc, SECOND_DISK, "0");
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("installed"), "{text}");
    let changes = pc.changes();
    let position = |part: &str| {
        let found = changes.iter().position(|line| line.contains(part));
        found.unwrap_or_else(|| panic!("{part} in {changes:#?}"))
    };
    let order = [
        "--import tuxsculpt-toolbox",
        r"--mount \\.\PhysicalDrive1 --bare",
        "/wsl continue --from -",
        r"--unmount \\.\PhysicalDrive1",
        r"entry {bbbbbbbb-0000-0000-0000-000000000001} Debian from= \EFI\BOOT\BOOTX64.EFI",
    ];
    assert!(order.map(position).is_sorted(), "{changes:#?}");
    assert!(!changes.concat().contains("hunter2"));
    let handover = fs::read(pc.path("handed-over.json")).unwrap();
    let handover: Value = serde_json::from_slice(&handover).unwrap();
    assert_eq!(handover["secrets"], json!({ "me": "hunter2" }));
    assert_eq!(handover["hardware"]["host"], "windows");
}

#[test]
fn an_install_counts_when_wsl_keeps_the_disk() {
    let pc = Computer::windows();
    fs::write(pc.path("keeps-disk"), "").unwrap();
    let (code, text) = in_wsl(&pc, SECOND_DISK, "0");
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("The disk is busy."), "{text}");
    assert!(text.contains(r"wsl --unmount \\.\PhysicalDrive1"), "{text}");
}

#[test]
fn a_failed_install_in_wsl_keeps_its_exit_code() {
    let pc = Computer::windows();
    let (code, text) = in_wsl(&pc, SECOND_DISK, "4");
    assert_eq!(code, 4);
    // The toolbox is removed, so its log is copied first.
    assert!(text.contains("The log is in "), "{text}");
    let log = fs::read_to_string(pc.path("cache/wsl-install.log")).unwrap();
    assert_eq!(log.trim(), "what went wrong");
    let changes = pc.changes().join("\n");
    assert!(changes.contains("--unmount") && changes.contains("--unregister"));
    assert!(!changes.contains("entry"), "{changes}");
}

#[test]
fn old_partition_tables_have_names_that_linux_finds_again() {
    let pc = Computer::windows();
    let mut hardware = windows_hardware();
    let disk = &mut hardware["disks"][1];
    disk["style"] = json!(1);
    disk["guid"] = Value::Null;
    disk["signature"] = json!(48879);
    disk["partitions"][0]["guid"] = Value::Null;
    pc.write("hardware.json", &hardware);
    let (code, text) = in_wsl(&pc, "/dev/tuxsculpt/0000beef", "0");
    assert_eq!(code, 0, "{text}");
    let handover = fs::read(pc.path("handed-over.json")).unwrap();
    let handover: Value = serde_json::from_slice(&handover).unwrap();
    assert_eq!(
        handover["changes"],
        json!(["/dev/disk/by-partuuid/0000beef-01"])
    );
}

#[test]
fn wsl_refuses_the_disk_with_windows_without_a_gpt() {
    let pc = Computer::windows();
    pc.write(
        "system.json",
        &json!({ "is_administrator": true, "disk": 1, "free": 0, "partition": null }),
    );
    let (code, text) = in_wsl(&pc, SECOND_DISK, "0");
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("the disk that Windows is on"), "{text}");
}

#[test]
fn wsl_refuses_what_it_cannot_do() {
    let pc = Computer::windows();
    fs::write(pc.path("no-wsl"), "").unwrap();
    let (code, text) = in_wsl(&pc, OWN_DISK, "0");
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("the disk that Windows is on"), "{text}");
    assert!(text.contains("wsl --install"), "{text}");
}

#[test]
fn the_wizard_offers_what_works_here() {
    let pc = Computer::windows();
    fs::write(pc.path("no-wsl"), "").unwrap();
    pc.write("my.json", &config(&json!({ "target": SECOND_DISK })));
    let answer = |answers: &str| {
        let mut child = pc
            .command(&["wizard", "--plain", "--from", "my.json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // It can stop before it read everything.
        let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
        let output = child.wait_with_output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    // Without another answer, everything stays as it is, up to the question whether to install.
    let questions = answer(&"\n".repeat(400)).matches("\n> ").count();
    let text = answer(&format!("{}y\n\n", "\n".repeat(questions - 1)));
    let end = &text[text.len().saturating_sub(1500)..];
    assert!(text.contains("1. Restart into the installer"), "{end}");
    assert!(text.contains("2. Make a USB stick"), "{end}");
    assert!(
        text.contains("while Windows runs: not possible. This needs WSL"),
        "{end}"
    );
    assert_eq!(pc.changes(), ["wsl --version"]);
}

#[test]
fn a_mac_makes_room_and_is_started_by_hand() {
    let mac = Computer::intel_mac();
    let mut config = next_to_windows();
    config["disk"]["target"] = json!("/dev/disk0");
    config["dual_boot"]["system"] = json!("macos");
    let (code, reply) = mac.restart(&config, &AGREED);
    let changes = mac.changes();
    let temporary = temporary_bytes(&mac);
    // 700 MiB are free already.
    let missing = 100 * GIB - (GIB - 300 * MIB);
    let left = 499 * GIB - missing - temporary;
    assert_eq!(
        changes[..2],
        [
            format!("diskutil apfs resizeContainer /dev/disk0s2 {left}b"),
            format!("diskutil addPartition /dev/disk0s2 FAT32 TUXSCULPT {temporary}b"),
        ],
        "{reply:#}"
    );
    // macOS mounts it in /Volumes, where a test can't write. So the copy fails, and everything goes back.
    assert_eq!((code, codes(&reply)), (4, vec!["toolbox_not_copied"]));
    assert_eq!(
        changes[2..4],
        [
            "diskutil mount /dev/disk0s9",
            "diskutil eraseVolume free none /dev/disk0s9"
        ]
    );
}

#[test]
fn macs_have_no_wsl_and_need_root() {
    let mac = Computer::intel_mac();
    mac.write("my.json", &next_to_windows());
    let (code, reply) = mac.run(&["apply", "-c", "my.json", "--via", "wsl"]);
    assert_eq!((code, codes(&reply)), (7, vec!["unsupported_host"]));
    mac.program("id", "echo 501");
    let args = [
        "prepare-dualboot",
        "--linux-size",
        "100G",
        AGREED[0],
        AGREED[1],
    ];
    let (code, reply) = mac.run(&args);
    assert_eq!((code, codes(&reply)), (3, vec!["needs_root"]));
    assert_eq!(mac.changes(), [] as [&str; 0]);
}
