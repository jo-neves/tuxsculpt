//! Reading a computer's hardware from fixtures of `/proc`, `/sys`, `/dev` and `lsblk`.
// PCI folder names contain ":", which Windows doesn't allow in file names.
#![cfg(unix)]

use std::{fs, os::unix::fs::symlink, path::Path};

use serde_json::json;
use tempfile::TempDir;
use tuxsculpt::{
    config::system::Firmware,
    detect::{GpuVendor, Hardware, linux::read},
};

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn pci_device(root: &Path, slot: &str, class: &str, vendor: &str, device: &str) {
    for (name, value) in [("class", class), ("vendor", vendor), ("device", device)] {
        write(
            root,
            &format!("sys/bus/pci/devices/{slot}/{name}"),
            &format!("{value}\n"),
        );
    }
}

const NO_DISKS: &str = r#"{ "blockdevices": [] }"#;

fn laptop() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(
        root,
        "proc/cpuinfo",
        "processor\t: 0\nvendor_id\t: GenuineIntel\nflags\t\t: fpu vme\n\nprocessor\t: 1\nvendor_id\t: GenuineIntel\n",
    );
    write(
        root,
        "proc/meminfo",
        "MemTotal:       16384000 kB\nMemFree: 1 kB\n",
    );
    write(root, "sys/class/dmi/id/sys_vendor", "LENOVO\n");
    write(root, "sys/class/dmi/id/product_name", "20XW\n");
    write(root, "sys/class/tpm/tpm0/tpm_version_major", "2\n");
    fs::create_dir_all(root.join("sys/firmware/efi/efivars")).unwrap();
    fs::write(
        root.join("sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"),
        [6, 0, 0, 0, 1],
    )
    .unwrap();
    pci_device(root, "0000:00:02.0", "0x030000", "0x8086", "0x9a49");
    pci_device(root, "0000:01:00.0", "0x030200", "0x10de", "0x2684");
    pci_device(root, "0000:00:1f.3", "0x040100", "0x8086", "0xa0c8");
    dir
}

#[test]
fn reads_the_processor_memory_and_firmware() {
    let dir = laptop();
    let hardware = read(dir.path(), NO_DISKS).unwrap();
    assert_eq!(hardware.cpu.vendor.as_deref(), Some("GenuineIntel"));
    assert_eq!(hardware.cpu.threads, 2);
    assert_eq!(hardware.memory_bytes, Some(16_384_000 * 1024));
    assert_eq!(hardware.firmware, Firmware::Uefi);
    assert_eq!(hardware.secure_boot, Some(true));
    assert!(hardware.tpm2);
    assert_eq!(hardware.product.as_deref(), Some("LENOVO 20XW"));
    assert_eq!(hardware.virtual_machine, None);
}

#[test]
fn lists_graphics_cards_and_nothing_else() {
    let dir = laptop();
    let gpus = read(dir.path(), NO_DISKS).unwrap().gpus;
    let found: Vec<_> = gpus
        .iter()
        .map(|gpu| (gpu.vendor, gpu.pci_id.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (GpuVendor::Intel, "8086:9a49"),
            (GpuVendor::Nvidia, "10de:2684")
        ]
    );
}

#[test]
fn a_computer_without_efi_uses_bios() {
    let dir = TempDir::new().unwrap();
    let hardware = read(dir.path(), NO_DISKS).unwrap();
    assert_eq!(hardware.firmware, Firmware::Bios);
    assert_eq!(hardware.secure_boot, None);
    assert!(!hardware.tpm2);
    assert_eq!(hardware.memory_bytes, None);
}

#[test]
fn recognizes_virtual_machines() {
    for (vendor, product, expected) in [
        ("QEMU", "Standard PC (Q35 + ICH9, 2009)", Some("qemu")),
        ("VMware, Inc.", "VMware Virtual Platform", Some("vmware")),
        ("innotek GmbH", "VirtualBox", Some("virtualbox")),
        ("Microsoft Corporation", "Virtual Machine", Some("hyper-v")),
        ("Microsoft Corporation", "Surface Laptop 4", None),
    ] {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "sys/class/dmi/id/sys_vendor", vendor);
        write(dir.path(), "sys/class/dmi/id/product_name", product);
        let hardware = read(dir.path(), NO_DISKS).unwrap();
        assert_eq!(hardware.virtual_machine.as_deref(), expected, "{product}");
    }
}

#[test]
fn recognizes_the_apple_t2_chip() {
    let dir = TempDir::new().unwrap();
    pci_device(dir.path(), "0000:02:00.1", "0x088000", "0x106b", "0x1801");
    let hardware = read(dir.path(), NO_DISKS).unwrap();
    assert!(hardware.apple_t2 && !hardware.broadcom_wifi && !hardware.facetime_camera);
}

#[test]
fn recognizes_what_older_macs_have_no_driver_for() {
    let has = |device: &str| {
        let dir = TempDir::new().unwrap();
        pci_device(dir.path(), "0000:03:00.0", "0x028000", "0x14e4", device);
        let hardware = read(dir.path(), NO_DISKS).unwrap();
        (hardware.broadcom_wifi, hardware.facetime_camera)
    };
    assert_eq!(has("0x43a0"), (true, false));
    assert_eq!(has("0x1570"), (false, true));
    // Linux's own driver works with this one.
    assert_eq!(has("0x43ba"), (false, false));
}

#[test]
fn reads_disks_with_their_stable_names_and_partitions() {
    let dir = TempDir::new().unwrap();
    let by_id = dir.path().join("dev/disk/by-id");
    fs::create_dir_all(&by_id).unwrap();
    symlink("../../nvme0n1", by_id.join("nvme-Samsung_990")).unwrap();
    symlink("../../nvme0n1p1", by_id.join("nvme-Samsung_990-part1")).unwrap();
    let lsblk = json!({ "blockdevices": [
        { "path": "/dev/loop0", "type": "loop", "size": 4096 },
        { "path": "/dev/zram0", "type": "disk", "size": 4096 },
        {
            "path": "/dev/nvme0n1", "type": "disk", "size": 1_000_204_886_016_u64,
            "model": "Samsung SSD 990 PRO 1TB ", "serial": "S0000000", "rm": false, "fstype": null,
            "children": [
                { "path": "/dev/nvme0n1p1", "type": "part", "size": 104_857_600, "fstype": "vfat",
                  "label": "ESP", "fsused": "33554432", "mountpoints": ["/boot/efi"] },
                { "path": "/dev/nvme0n1p2", "type": "part", "size": 500_000_000_000_u64,
                  "fstype": "BitLocker", "label": null, "fsused": null, "mountpoints": [null] },
            ],
        },
    ] });
    let hardware = read(dir.path(), &lsblk.to_string()).unwrap();
    let [disk] = hardware.disks.as_slice() else {
        panic!("expected 1 disk: {:?}", hardware.disks);
    };
    assert_eq!(disk.path, "/dev/nvme0n1");
    assert_eq!(disk.ids, ["/dev/disk/by-id/nvme-Samsung_990"]);
    assert_eq!(disk.model.as_deref(), Some("Samsung SSD 990 PRO 1TB"));
    assert_eq!(disk.size_bytes, 1_000_204_886_016);
    assert!(!disk.removable);
    let [esp, windows] = disk.partitions.as_slice() else {
        panic!("expected 2 partitions");
    };
    assert_eq!(esp.ids, ["/dev/disk/by-id/nvme-Samsung_990-part1"]);
    assert_eq!(esp.used_bytes, Some(33_554_432));
    assert!(esp.mounted);
    assert_eq!(windows.filesystem.as_deref(), Some("BitLocker"));
    assert!(!windows.mounted);

    assert!(hardware.disk("/dev/disk/by-id/nvme-Samsung_990").is_some());
    assert!(hardware.disk("/dev/nvme0n1").is_some());
    assert!(hardware.disk("/dev/sda").is_none());
}

#[test]
fn every_kind_of_stable_name_leads_to_its_partition() {
    let dir = TempDir::new().unwrap();
    for (name, device) in [
        ("by-id/nvme-X", "nvme0n1"),
        ("by-path/pci-1", "nvme0n1"),
        ("by-uuid/AB-CD", "nvme0n1p1"),
        ("by-partuuid/12-34", "nvme0n1p1"),
        ("by-label/ESP", "nvme0n1p1"),
        ("by-id/nvme-X-part1", "nvme0n1p1"),
    ] {
        let link = dir.path().join("dev/disk").join(name);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(format!("../../{device}"), link).unwrap();
    }
    let lsblk = json!({ "blockdevices": [{
        "path": "/dev/nvme0n1", "type": "disk", "size": 4096,
        "children": [{ "path": "/dev/nvme0n1p1", "type": "part", "size": 1024 }],
    }] });
    let hardware = read(dir.path(), &lsblk.to_string()).unwrap();
    // The first one is the name to recommend, so it must survive formatting.
    assert_eq!(
        hardware.disks[0].ids,
        ["/dev/disk/by-id/nvme-X", "/dev/disk/by-path/pci-1"]
    );
    for name in [
        "by-id/nvme-X-part1",
        "by-uuid/AB-CD",
        "by-partuuid/12-34",
        "by-label/ESP",
    ] {
        let path = format!("/dev/disk/{name}");
        assert!(hardware.partition(&path).is_some(), "{path}");
    }
}

#[test]
fn reports_unreadable_lsblk_output() {
    let dir = TempDir::new().unwrap();
    assert!(read(dir.path(), "lsblk: not found").is_err());
}

#[test]
fn a_saved_report_can_be_read_back() {
    let dir = laptop();
    let hardware = read(dir.path(), NO_DISKS).unwrap();
    let saved = serde_json::to_string(&hardware).unwrap();
    assert_eq!(serde_json::from_str::<Hardware>(&saved).unwrap(), hardware);
}

/// Fixtures can't show what `lsblk` really prints, so this compares with the kernel's own list.
#[cfg(target_os = "linux")]
#[test]
fn finds_every_partition_of_this_computer() {
    let hardware = tuxsculpt::detect::linux::detect().unwrap();
    for disk in hardware.disks {
        let name = disk.path.trim_start_matches("/dev/");
        let Ok(entries) = fs::read_dir(Path::new("/sys/block").join(name)) else {
            continue;
        };
        let mut expected: Vec<_> = entries
            .flatten()
            .filter(|entry| entry.path().join("partition").exists())
            .map(|entry| format!("/dev/{}", entry.file_name().to_string_lossy()))
            .collect();
        expected.sort_unstable();
        let mut found: Vec<_> = disk
            .partitions
            .into_iter()
            .map(|found| found.path)
            .collect();
        found.sort_unstable();
        assert_eq!(found, expected, "{name}");
    }
}

/// Reads the x86-64 level of a processor with these `flags`.
fn x86_level(flags: &str) -> Option<u8> {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "proc/cpuinfo",
        &format!("processor\t: 0\nflags\t\t: {flags}\n\nprocessor\t: 1\nflags\t\t: {flags}\n"),
    );
    read(dir.path(), NO_DISKS).unwrap().cpu.x86_level
}

const V1: &str = "fpu cx8 cmov mmx fxsr sse sse2 syscall lm";
const V2: &str = "cx16 lahf_lm popcnt pni sse4_1 sse4_2 ssse3";
const V3: &str = "avx avx2 bmi1 bmi2 f16c fma abm movbe xsave";
const V4: &str = "avx512f avx512bw avx512cd avx512dq avx512vl";

#[test]
fn reads_the_x86_64_level_from_the_processor_flags() {
    assert_eq!(x86_level(V1), Some(1));
    assert_eq!(x86_level(&format!("{V1} {V2}")), Some(2));
    assert_eq!(x86_level(&format!("{V1} {V2} {V3}")), Some(3));
    assert_eq!(x86_level(&format!("{V1} {V2} {V3} {V4}")), Some(4));
}

#[test]
fn a_level_needs_every_flag_of_the_levels_below() {
    // AVX2 without SSE4.2 can't happen on real hardware, but a VM can hide flags.
    assert_eq!(x86_level(&format!("{V1} {V3}")), Some(1));
    assert_eq!(x86_level(&format!("{V1} {V2} avx avx2")), Some(2));
}

#[test]
fn the_level_is_unknown_without_x86_64_flags() {
    // ARM lists "Features" instead.
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "proc/cpuinfo",
        "processor\t: 0\nFeatures\t: fp asimd\n",
    );
    assert_eq!(read(dir.path(), NO_DISKS).unwrap().cpu.x86_level, None);
    // 32-bit processors have no "lm".
    assert_eq!(x86_level("fpu cx8 cmov mmx sse sse2"), None);
}

#[test]
fn a_report_from_before_the_level_was_detected_can_be_read() {
    let dir = laptop();
    let mut saved = serde_json::to_value(read(dir.path(), NO_DISKS).unwrap()).unwrap();
    saved["cpu"].as_object_mut().unwrap().remove("x86_level");
    let hardware: Hardware = serde_json::from_value(saved).unwrap();
    assert_eq!(hardware.cpu.x86_level, None);
}
