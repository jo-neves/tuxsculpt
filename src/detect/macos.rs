//! Reads a Mac's hardware from what macOS's own programs print.

use super::{Cpu, Disk, Hardware, Partition};
use crate::config::system::Firmware;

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
