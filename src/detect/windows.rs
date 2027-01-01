//! Reads a computer's hardware from Windows.

use serde::Deserialize;

use super::{
    Cpu, Disk, Hardware, Host, PORTABLE_NAMES, Partition, own_x86_level,
    pci::{self, PciDevice},
    virtual_machine,
};
use crate::{config::system::Firmware, programs::powershell};

const SCRIPT: &str = include_str!("windows.ps1");
/// The numbers that Windows has for SD cards, USB, and other disks that can be unplugged.
const REMOVABLE: [u32; 4] = [4, 7, 12, 13];
/// Windows' number for a GPT partition table.
const GPT: u32 = 2;
/// Windows' number for an MBR partition table.
const MBR: u32 = 1;

/// What the script prints.
#[derive(Deserialize)]
struct Found {
    manufacturer: Option<String>,
    model: Option<String>,
    memory: u64,
    vendor: Option<String>,
    architecture: u32,
    threads: usize,
    /// "UEFI" or "Legacy".
    firmware: Option<String>,
    secure_boot: Option<u32>,
    tpm: String,
    /// The names that Windows has for each device.
    pci: Vec<Vec<String>>,
    disks: Vec<FoundDisk>,
}

#[derive(Deserialize)]
struct FoundDisk {
    number: u32,
    model: Option<String>,
    serial: Option<String>,
    size: u64,
    bus: u32,
    style: u32,
    guid: Option<String>,
    signature: Option<u32>,
    /// Whether Windows is on it, or starts from it.
    is_system: bool,
    partitions: Vec<FoundPartition>,
}

#[derive(Deserialize)]
struct FoundPartition {
    number: u32,
    guid: Option<String>,
    size: u64,
    filesystem: Option<String>,
    label: Option<String>,
    volume_size: u64,
    volume_free: u64,
    is_encrypted: bool,
}

/// Reads the hardware of this computer.
pub(super) fn detect() -> Result<Hardware, String> {
    powershell::ask(SCRIPT, &[]).map(from_windows)
}

fn from_windows(found: Found) -> Hardware {
    let pci: Vec<_> = found
        .pci
        .iter()
        .filter_map(|names| pci_device(names))
        .collect();
    let (vendor, model) = (filled(found.manufacturer), filled(found.model));
    let machine = virtual_machine(vendor.as_deref(), model.as_deref()).map(str::to_owned);
    let names: Vec<_> = [vendor, model].into_iter().flatten().collect();
    Hardware {
        product: (!names.is_empty()).then(|| names.join(" ")),
        virtual_machine: machine,
        cpu: Cpu {
            vendor: filled(found.vendor),
            architecture: match found.architecture {
                9 => "x86_64".to_owned(),
                12 => "aarch64".to_owned(),
                other => format!("windows-{other}"),
            },
            threads: found.threads,
            x86_level: own_x86_level(),
        },
        memory_bytes: Some(found.memory),
        firmware: if found.firmware.as_deref() == Some("UEFI") {
            Firmware::Uefi
        } else {
            Firmware::Bios
        },
        secure_boot: found.secure_boot.map(|value| value == 1),
        // It lists the version of the standard first, as in "2.0, 0, 1.38".
        tpm2: found.tpm.starts_with("2."),
        apple_t2: pci::has_apple_t2(&pci),
        broadcom_wifi: pci::has_closed_wifi(&pci),
        facetime_camera: pci::has_facetime_camera(&pci),
        folders: None,
        gpus: pci::gpus(&pci),
        host: Some(Host::Windows),
        disks: found.disks.into_iter().map(FoundDisk::into_disk).collect(),
    }
}

impl FoundDisk {
    fn into_disk(self) -> Disk {
        let path = format!("/dev/PhysicalDrive{}", self.number);
        let id = if self.style == GPT {
            self.guid.as_deref().map(plain_guid)
        } else if self.style == MBR {
            // An MBR disk only has a number. 0 means that it has none.
            let signature = self.signature.filter(|signature| *signature != 0);
            signature.map(|signature| format!("{signature:08x}"))
        } else {
            None
        };
        // MBR partitions have no GUID. Linux names them after the disk and their number.
        let table = id.clone().filter(|_| self.style == MBR);
        Disk {
            ids: id
                .map(|id| format!("{PORTABLE_NAMES}{id}"))
                .into_iter()
                .collect(),
            model: filled(self.model),
            serial: filled(self.serial),
            size_bytes: self.size,
            // The storage inside small laptops is on the same bus as SD cards.
            removable: REMOVABLE.contains(&self.bus) && !self.is_system,
            filesystem: None,
            // Nothing in Windows runs anymore when Linux changes it.
            mounted: false,
            partitions: self
                .partitions
                .into_iter()
                .map(|partition| partition.into_partition(&path, table.as_deref()))
                .collect(),
            volumes: Vec::new(),
            path,
        }
    }
}

impl FoundPartition {
    /// `table` is the ID of the MBR partition table that it's in.
    fn into_partition(self, disk: &str, table: Option<&str>) -> Partition {
        let id = match table {
            Some(table) => Some(format!("{table}-{:02x}", self.number)),
            None => self.guid.as_deref().map(plain_guid),
        };
        let filesystem = filled(self.filesystem).map(|name| match name.as_str() {
            "FAT32" | "FAT" => "vfat".to_owned(),
            name => name.to_lowercase(),
        });
        Partition {
            path: format!("{disk}p{}", self.number),
            ids: id
                .map(|id| format!("/dev/disk/by-partuuid/{id}"))
                .into_iter()
                .collect(),
            size_bytes: self.size,
            used_bytes: (self.volume_size > 0)
                .then(|| self.volume_size.saturating_sub(self.volume_free)),
            filesystem: if self.is_encrypted {
                Some("BitLocker".to_owned())
            } else {
                filesystem
            },
            label: filled(self.label),
            mounted: false,
            inside: Vec::new(),
        }
    }
}

/// Reads a device from names such as `PCI\VEN_8086&DEV_9A49&CC_030000`.
fn pci_device(names: &[String]) -> Option<PciDevice> {
    let part = |prefix: &str| {
        names.iter().find_map(|name| {
            let name = name.strip_prefix("PCI\\")?;
            let value = name.split('&').find_map(|part| part.strip_prefix(prefix))?;
            Some(value.to_lowercase())
        })
    };
    Some(PciDevice {
        class: part("CC_")?,
        vendor: part("VEN_")?,
        device: part("DEV_")?,
    })
}

/// Writes a GUID as Linux does.
fn plain_guid(guid: &str) -> String {
    guid.trim_matches(['{', '}']).to_lowercase()
}

/// Returns the text without the spaces around it, or `None` when nothing is left.
fn filled(text: Option<String>) -> Option<String> {
    let text = text?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::detect::{Gpu, GpuVendor};

    fn laptop() -> Hardware {
        let found = json!({
            "manufacturer": "LENOVO ", "model": "20XW", "memory": 17_179_869_184_u64,
            "vendor": "GenuineIntel", "architecture": 9, "threads": 8, "firmware": "UEFI",
            "secure_boot": 1, "tpm": "2.0, 0, 1.38",
            "pci": [
                ["PCI\\VEN_8086&DEV_9A49&SUBSYS_508017AA&REV_01", "PCI\\VEN_8086&DEV_9A49&CC_030000"],
                ["PCI\\VEN_8086&DEV_A0C8&CC_040100"],
                ["PCI\\VEN_14E4&DEV_43A0&CC_028000"],
                [],
            ],
            "disks": [{
                "number": 0, "model": "Example SSD", "serial": "0025_38B1.", "size": 512_000_000_000_u64,
                "bus": 17, "style": 2, "guid": "{11111111-2222-3333-4444-55555555AAAA}", "signature": null,
                "is_system": true, "partitions": [
                    { "number": 1, "guid": "{AAAAAAAA-0000-0000-0000-000000000001}", "size": 104_857_600,
                      "filesystem": "FAT32", "label": "", "volume_size": 100_000_000, "volume_free": 70_000_000,
                      "is_encrypted": false },
                    { "number": 2, "guid": "{AAAAAAAA-0000-0000-0000-000000000002}", "size": 16_777_216,
                      "filesystem": null, "label": null, "volume_size": 0, "volume_free": 0,
                      "is_encrypted": false },
                    { "number": 3, "guid": "{AAAAAAAA-0000-0000-0000-000000000003}", "size": 500_000_000_000_u64,
                      "filesystem": "NTFS", "label": "Windows", "volume_size": 500_000_000_000_u64,
                      "volume_free": 300_000_000_000_u64, "is_encrypted": true },
                ],
            }, {
                "number": 1, "model": "Stick", "serial": null, "size": 8_000_000_000_u64, "bus": 7, "style": 1,
                "guid": null, "signature": 48879, "is_system": false,
                "partitions": [{ "number": 1, "guid": null, "size": 7_000_000_000_u64, "filesystem": "FAT32",
                  "label": null, "volume_size": 0, "volume_free": 0, "is_encrypted": false }],
            }, {
                "number": 2, "model": "New", "serial": null, "size": 8_000_000_000_u64, "bus": 11, "style": 0,
                "guid": null, "signature": null, "is_system": false, "partitions": [],
            }],
        });
        from_windows(serde_json::from_value(found).unwrap())
    }

    #[test]
    fn windows_hardware_reads_like_linux_s() {
        let laptop = laptop();
        assert_eq!(laptop.product.as_deref(), Some("LENOVO 20XW"));
        assert_eq!(laptop.firmware, Firmware::Uefi);
        assert_eq!(laptop.secure_boot, Some(true));
        assert!(laptop.tpm2 && laptop.broadcom_wifi && !laptop.apple_t2);
        let intel = Gpu {
            vendor: GpuVendor::Intel,
            pci_id: "8086:9a49".to_owned(),
        };
        assert_eq!(laptop.gpus, [intel]);
        assert_eq!(laptop.cpu.architecture, "x86_64");
    }

    #[test]
    fn disks_have_names_that_linux_can_find_again() {
        let laptop = laptop();
        let name = "/dev/tuxsculpt/11111111-2222-3333-4444-55555555aaaa";
        let disk = laptop.disk(name).unwrap();
        assert!(!disk.removable && !disk.is_in_use());
        let windows = laptop
            .partition("/dev/disk/by-partuuid/aaaaaaaa-0000-0000-0000-000000000003")
            .unwrap();
        assert_eq!(windows.filesystem.as_deref(), Some("BitLocker"));
        assert_eq!(windows.used_bytes, Some(200_000_000_000));
        assert_eq!(disk.partitions[0].filesystem.as_deref(), Some("vfat"));
        assert_eq!(disk.partitions[1].used_bytes, None);
        let stick = laptop.disk("/dev/tuxsculpt/0000beef").unwrap();
        assert!(stick.removable);
        assert_eq!(
            stick.partitions[0].ids,
            ["/dev/disk/by-partuuid/0000beef-01"]
        );
        // Without a partition table, nothing identifies it in Linux.
        assert_eq!(laptop.disks[2].ids, [] as [&str; 0]);
    }
}
