//! Reads a Mac's hardware from what macOS's own programs print.

use serde::Deserialize;

use super::{
    Cpu, Disk, Hardware, Host, PORTABLE_NAMES, Partition, own_x86_level,
    pci::{self, PciDevice},
};
use crate::{
    config::system::Firmware,
    programs::{output, output_with_input},
};

/// What `diskutil list` prints, as JSON.
#[derive(Deserialize)]
struct List {
    #[serde(rename = "AllDisksAndPartitions")]
    disks: Vec<Listed>,
}

/// A disk or partition in it.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Listed {
    device_identifier: String,
    size: u64,
    /// The kind of partition, or of partition table.
    content: Option<String>,
    /// The partition's GUID. Disks don't show theirs.
    #[serde(rename = "DiskUUID")]
    guid: Option<String>,
    volume_name: Option<String>,
    #[serde(default)]
    partitions: Vec<Listed>,
}

/// What `diskutil apfs list` prints, as JSON.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Containers {
    containers: Vec<Container>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    capacity_ceiling: u64,
    capacity_free: u64,
    physical_stores: Vec<Store>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Store {
    device_identifier: String,
}

/// Reads the hardware of this Mac.
pub(super) fn detect() -> Result<Hardware, String> {
    let ask = |name: &str| output("sysctl", &["-n", name]).map(|text| text.trim().to_owned());
    let model = ask("hw.model")?;
    let processor = ask("machdep.cpu.brand_string")?;
    let is_apple = processor.starts_with("Apple");
    let pci = pci_devices(&output("ioreg", &["-r", "-c", "IOPCIDevice", "-d", "1"])?);
    let list = |place: &str| -> Result<List, String> {
        property_list(&["list", "-plist", place, "physical"])
    };
    let containers: Containers = property_list(&["apfs", "list", "-plist"])?;
    let mut disks = Vec::new();
    for (place, is_removable) in [("internal", false), ("external", true)] {
        for disk in list(place)?.disks {
            disks.push(disk.into_disk(is_removable, &containers));
        }
    }
    Ok(Hardware {
        product: Some(if is_apple {
            // The chip decides what works.
            format!("{processor} {model}")
        } else {
            format!("Apple Inc. {model}")
        }),
        virtual_machine: None,
        cpu: Cpu {
            vendor: ask("machdep.cpu.vendor").ok(),
            architecture: if is_apple { "aarch64" } else { "x86_64" }.to_owned(),
            threads: ask("hw.logicalcpu")?.parse().unwrap_or(1),
            x86_level: own_x86_level(),
        },
        memory_bytes: ask("hw.memsize")?.parse().ok(),
        firmware: Firmware::Uefi,
        secure_boot: None,
        tpm2: false,
        apple_t2: pci::has_apple_t2(&pci),
        broadcom_wifi: pci::has_closed_wifi(&pci),
        facetime_camera: pci::has_facetime_camera(&pci),
        folders: None,
        gpus: pci::gpus(&pci),
        host: Some(Host::Macos),
        disks,
    })
}

/// Runs `diskutil` and reads the property list it prints.
fn property_list<T: for<'a> Deserialize<'a>>(args: &[&str]) -> Result<T, String> {
    let list = output("diskutil", args)?;
    let json = ["-convert", "json", "-o", "-", "-"];
    let json = output_with_input("plutil", &json, list.as_bytes())?;
    serde_json::from_str(&json)
        .map_err(|error| format!("Couldn't read what diskutil said: {error}."))
}

impl Listed {
    fn into_disk(self, removable: bool, containers: &Containers) -> Disk {
        // Any of its partitions identifies the disk. The first one is the EFI partition, which stays
        // the longest.
        let id = self.partitions.iter().find_map(|part| part.guid.as_deref());
        Disk {
            path: format!("/dev/{}", self.device_identifier),
            ids: id
                .map(|id| format!("{PORTABLE_NAMES}{}", id.to_lowercase()))
                .into_iter()
                .collect(),
            model: None,
            serial: None,
            size_bytes: self.size,
            removable,
            filesystem: None,
            // Nothing in macOS runs anymore when Linux changes it.
            mounted: false,
            partitions: self
                .partitions
                .into_iter()
                .map(|partition| partition.into_partition(containers))
                .collect(),
            volumes: Vec::new(),
        }
    }

    fn into_partition(self, containers: &Containers) -> Partition {
        let container = containers.containers.iter().find(|container| {
            let mut stores = container.physical_stores.iter();
            stores.any(|store| store.device_identifier == self.device_identifier)
        });
        Partition {
            path: format!("/dev/{}", self.device_identifier),
            ids: self
                .guid
                .map(|id| format!("/dev/disk/by-partuuid/{}", id.to_lowercase()))
                .into_iter()
                .collect(),
            size_bytes: self.size,
            used_bytes: container
                .map(|found| found.capacity_ceiling.saturating_sub(found.capacity_free)),
            filesystem: match self.content.as_deref() {
                Some("EFI") => Some("vfat"),
                Some("Apple_APFS") => Some("apfs"),
                Some("Apple_HFS") => Some("hfsplus"),
                _ => None,
            }
            .map(str::to_owned),
            label: self.volume_name,
            mounted: false,
            inside: Vec::new(),
        }
    }
}

/// Reads the devices that `ioreg` lists. Each one starts with "+-o", and has its numbers with the
/// lowest byte first, as in `"device-id" = <9b3e0000>`.
fn pci_devices(list: &str) -> Vec<PciDevice> {
    let device = |text: &str| {
        let number = |name: &str| {
            let start = format!("\"{name}\" = <");
            let line = text.lines().find_map(|line| line.split_once(&start))?;
            let bytes = line.1.split('>').next()?.get(..8)?;
            let bytes = u32::from_str_radix(bytes, 16).ok()?;
            Some(bytes.swap_bytes())
        };
        Some(PciDevice {
            class: format!("{:06x}", number("class-code")?),
            vendor: format!("{:04x}", number("vendor-id")?),
            device: format!("{:04x}", number("device-id")?),
        })
    };
    list.split("+-o ").filter_map(device).collect()
}

/// Returns a Mac with Apple's own processor as Linux would see it. `processor` is a name such as
/// `Apple M2 Pro`, `disk` is what `diskutil info` prints, and `path` is what Linux calls the disk.
/// Returns `None` when the disk's size isn't there.
pub(crate) fn apple_silicon(
    processor: &str,
    memory: &str,
    disk: &str,
    path: &str,
) -> Option<Hardware> {
    // "Disk Size:   494.4 GB (494384795648 Bytes) (exactly …)"
    let size = disk
        .lines()
        .find_map(|line| line.trim().strip_prefix("Disk Size:"))?;
    let (_, exact) = size.split_once('(')?;
    let size_bytes = exact.split(' ').next()?.parse().ok()?;
    Some(Hardware {
        product: Some(processor.to_owned()),
        virtual_machine: None,
        cpu: Cpu {
            vendor: None,
            architecture: "aarch64".to_owned(),
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            x86_level: None,
        },
        memory_bytes: memory.trim().parse().ok(),
        firmware: Firmware::Uefi,
        secure_boot: None,
        tpm2: false,
        apple_t2: false,
        broadcom_wifi: false,
        facetime_camera: false,
        folders: None,
        host: Some(Host::Macos),
        gpus: Vec::new(),
        disks: vec![Disk {
            path: path.to_owned(),
            ids: Vec::new(),
            model: None,
            serial: None,
            size_bytes,
            removable: false,
            filesystem: None,
            mounted: false,
            // These Macs can't start without macOS's part of the disk.
            partitions: vec![Partition {
                path: format!("{path}p2"),
                ids: Vec::new(),
                size_bytes,
                used_bytes: None,
                filesystem: Some("apfs".to_owned()),
                label: None,
                mounted: false,
                inside: Vec::new(),
            }],
            volumes: Vec::new(),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::AppleChip;

    #[test]
    fn pci_devices_are_read_from_ioreg() {
        let list = r#"+-o IGPU@2  <class IOPCIDevice, id 0x100000251, registered, matched, active, busy 0 (1 ms), retain 24>
    {
      "class-code" = <00000300>
      "device-id" = <9b3e0000>
      "vendor-id" = <86800000>
    }
+-o ANS2@0  <class IOPCIDevice, id 0x100000260>
    {
      "vendor-id" = <6b100000>
      "device-id" = <01180000>
      "class-code" = <00800800>
    }
+-o ARPT@0  <class IOPCIDevice>
    {
      "vendor-id" = <e4140000>
    }
"#;
        let found = pci_devices(list);
        assert_eq!(found.len(), 2);
        assert_eq!(pci::gpus(&found)[0].pci_id, "8086:3e9b");
        assert!(pci::has_apple_t2(&found) && !pci::has_closed_wifi(&found));
    }

    #[test]
    fn disks_are_named_after_their_first_partition() {
        let list: List = serde_json::from_value(serde_json::json!({
            "AllDisks": ["disk0"],
            "AllDisksAndPartitions": [{
                "DeviceIdentifier": "disk0", "Size": 500_277_790_720_u64, "Content": "GUID_partition_scheme",
                "OSInternal": false,
                "Partitions": [
                    { "DeviceIdentifier": "disk0s1", "Size": 314_572_800, "Content": "EFI",
                      "DiskUUID": "AAAAAAAA-0000-0000-0000-000000000001", "VolumeName": "EFI" },
                    { "DeviceIdentifier": "disk0s2", "Size": 499_963_174_912_u64, "Content": "Apple_APFS",
                      "DiskUUID": "AAAAAAAA-0000-0000-0000-000000000002" },
                ],
            }],
        }))
        .unwrap();
        let containers: Containers = serde_json::from_value(serde_json::json!({ "Containers": [{
            "ContainerReference": "disk1", "CapacityCeiling": 499_963_174_912_u64,
            "CapacityFree": 399_963_174_912_u64, "PhysicalStores": [{ "DeviceIdentifier": "disk0s2" }],
        }] }))
        .unwrap();
        let disks: Vec<_> = list.disks.into_iter().collect();
        let [disk] = disks.try_into().ok().unwrap();
        let disk = Listed::into_disk(disk, false, &containers);
        assert_eq!(
            disk.ids,
            ["/dev/tuxsculpt/aaaaaaaa-0000-0000-0000-000000000001"]
        );
        assert_eq!(disk.partitions[0].filesystem.as_deref(), Some("vfat"));
        assert_eq!(disk.macos().unwrap().used_bytes, Some(100_000_000_000));
    }

    #[test]
    fn a_mac_is_read_from_its_own_programs() {
        let disk = "   Device Node:  /dev/disk0\n   Disk Size:    494.4 GB (494384795648 Bytes) (exactly 965595304 512-Byte-Units)\n";
        let mac = apple_silicon("Apple M1 Ultra", "17179869184\n", disk, "/dev/nvme0n1").unwrap();
        assert!(mac.is_apple_silicon());
        let chip = AppleChip {
            generation: 1,
            is_ultra: true,
        };
        assert_eq!(mac.apple_chip(), Some(chip));
        assert_eq!(mac.memory_bytes, Some(16 << 30));
        let disk = mac.disk("/dev/nvme0n1").unwrap();
        assert_eq!(disk.size_bytes, 494_384_795_648);
        assert!(disk.macos().is_some());
        assert_eq!(
            apple_silicon("Apple M1", "1", "Could not find disk", "x"),
            None
        );
    }
}
