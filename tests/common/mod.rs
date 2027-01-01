//! Configs and computers shared by the tests.
#![allow(dead_code, reason = "each test file uses a different part")]

use serde_json::{Value, json};
use tuxsculpt::{
    config::{Config, system::Firmware},
    detect::{Cpu, Disk, Gpu, GpuVendor, Hardware, Partition},
};

pub const DISK: &str = "/dev/disk/by-id/nvme-Example";
pub const GIB: u64 = 1 << 30;

/// Returns a complete config for `distro` with `changes` merged in. It connects to a network where
/// nothing else would.
pub fn config(distro: &str, changes: &Value) -> Config {
    let has_default = ["alpine", "gentoo"].contains(&distro);
    let network = if has_default {
        json!({})
    } else {
        json!({ "manager": "networkmanager" })
    };
    let mut config = json!({
        "network": network,
        "distro": { "name": distro },
        "disk": { "target": DISK },
        "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "me" } }] },
    });
    json_patch::merge(&mut config, changes);
    serde_json::from_value(config).unwrap()
}

/// A UEFI computer with an empty 1 TB disk at [`DISK`].
pub fn computer(gpus: &[&str]) -> Hardware {
    Hardware {
        product: Some("Example PC".to_owned()),
        virtual_machine: None,
        cpu: Cpu {
            vendor: Some("AuthenticAMD".to_owned()),
            architecture: "x86_64".to_owned(),
            threads: 16,
            x86_level: Some(3),
        },
        memory_bytes: Some(16 * GIB),
        firmware: Firmware::Uefi,
        secure_boot: Some(false),
        tpm2: true,
        apple_t2: false,
        broadcom_wifi: false,
        facetime_camera: false,
        folders: None,
        host: None,
        gpus: gpus.iter().map(|id| gpu(id)).collect(),
        disks: vec![Disk {
            path: "/dev/nvme0n1".to_owned(),
            ids: vec![DISK.to_owned()],
            model: Some("Example SSD".to_owned()),
            serial: Some("S0000000".to_owned()),
            size_bytes: 1_000_204_886_016,
            removable: false,
            filesystem: None,
            mounted: false,
            partitions: Vec::new(),
            volumes: Vec::new(),
        }],
    }
}

/// A manual layout that shares the EFI partition of [`windows_computer`] and adds `partitions`.
pub fn manual(partitions: &[Value]) -> Value {
    let esp = json!({ "action": "keep", "device": "/dev/nvme0n1p1", "mount": "/boot/efi" });
    let partitions: Vec<_> = [&[esp], partitions].concat();
    json!({ "disk": { "scheme": "manual", "partitions": partitions } })
}

/// Adds another empty disk with a stable name.
pub fn add_disk(hardware: &mut Hardware, path: &str, id: &str) {
    let disk = Disk {
        path: path.to_owned(),
        ids: vec![id.to_owned()],
        partitions: Vec::new(),
        ..hardware.disks[0].clone()
    };
    hardware.disks.push(disk);
}

fn gpu(pci_id: &str) -> Gpu {
    Gpu {
        vendor: match &pci_id[..4] {
            "1002" => GpuVendor::Amd,
            "8086" => GpuVendor::Intel,
            "10de" => GpuVendor::Nvidia,
            _ => GpuVendor::Other,
        },
        pci_id: pci_id.to_owned(),
    }
}

/// The same computer with Windows on its disk.
pub fn windows_computer(filesystem: &str) -> Hardware {
    let mut hardware = computer(&[]);
    let partition = |number: u32, size_bytes, filesystem: &str, label: &str| Partition {
        path: format!("/dev/nvme0n1p{number}"),
        ids: vec![format!("{DISK}-part{number}")],
        size_bytes,
        used_bytes: None,
        filesystem: Some(filesystem.to_owned()),
        label: Some(label.to_owned()),
        mounted: false,
        inside: Vec::new(),
    };
    hardware.disks[0].partitions = vec![
        partition(1, 100 << 20, "vfat", "ESP"),
        partition(2, 900 * GIB, filesystem, "Windows"),
    ];
    hardware
}

/// The size of the partition with macOS on [`mac`].
pub const MACOS_BYTES: u64 = 900 * GIB;

/// An Intel Mac with macOS on its disk, and about 30 GB of free space.
pub fn mac() -> Hardware {
    let mut hardware = windows_computer("apfs");
    hardware.product = Some("Apple Inc. MacBookPro11,1".to_owned());
    hardware.cpu.vendor = Some("GenuineIntel".to_owned());
    hardware.disks[0].partitions[1].label = None;
    hardware
}

/// A Mac with Apple's own processor, as Linux names it.
pub fn apple_silicon(product: &str) -> Hardware {
    let mut hardware = mac();
    hardware.product = Some(product.to_owned());
    hardware.secure_boot = None;
    hardware.cpu = Cpu {
        vendor: None,
        architecture: "aarch64".to_owned(),
        threads: 8,
        x86_level: None,
    };
    hardware
}

/// An Intel Mac with a T2 chip and macOS on its disk.
pub fn t2_mac() -> Hardware {
    Hardware {
        product: Some("Apple Inc. MacBookPro16,1".to_owned()),
        apple_t2: true,
        ..mac()
    }
}
