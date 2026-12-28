//! What computer this is: processor, memory, firmware, graphics cards and disks.

pub mod linux;
pub(crate) mod macos;

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::config::system::Firmware;

/// The parts of a computer that affect an install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each one is a separate part of the computer"
)]
pub struct Hardware {
    /// Manufacturer and model.
    pub product: Option<String>,
    /// The virtual machine it runs in, if any.
    pub virtual_machine: Option<String>,
    /// Processor.
    pub cpu: Cpu,
    /// Memory.
    pub memory_bytes: Option<u64>,
    /// Firmware type.
    pub firmware: Firmware,
    /// Whether Secure Boot is on. Unknown on BIOS computers.
    pub secure_boot: Option<bool>,
    /// Has a TPM2 chip.
    pub tpm2: bool,
    /// Is an Intel Mac with Apple's T2 chip.
    pub apple_t2: bool,
    /// Its Wi-Fi only works with Broadcom's own driver.
    #[serde(default)]
    pub broadcom_wifi: bool,
    /// Has a `FaceTime` camera that Linux has no driver for.
    #[serde(default)]
    pub facetime_camera: bool,
    /// Graphics cards.
    pub gpus: Vec<Gpu>,
    /// Disks, without loop devices and compressed memory.
    pub disks: Vec<Disk>,
}

impl Hardware {
    /// Returns the disk with this path, by its kernel name or any stable name.
    #[must_use]
    pub fn disk(&self, path: &str) -> Option<&Disk> {
        self.disks
            .iter()
            .find(|disk| disk.path == path || disk.ids.iter().any(|id| id == path))
    }

    /// Returns the partition with this path, by its kernel name or any stable name.
    #[must_use]
    pub fn partition(&self, path: &str) -> Option<&Partition> {
        self.disks
            .iter()
            .flat_map(|disk| &disk.partitions)
            .find(|partition| partition.is_at(path))
    }

    /// Returns the partition or volume with this path.
    #[must_use]
    pub fn partition_or_volume(&self, path: &str) -> Option<&Partition> {
        self.disks.iter().find_map(|disk| disk.holds(path))
    }

    /// Returns whether erasing the partition or volume `outer` also erases the volume `volume`.
    #[must_use]
    pub fn is_inside(&self, volume: &str, outer: &str) -> bool {
        let Some(outer) = self.partition_or_volume(outer) else {
            return false;
        };
        // An LVM volume is listed once for every partition it's spread over.
        self.disks
            .iter()
            .flat_map(|disk| &disk.volumes)
            .any(|found| found.is_at(volume) && found.inside.contains(&outer.path))
    }

    /// Returns the disk that holds the partition or volume with this path.
    #[must_use]
    pub fn disk_with(&self, path: &str) -> Option<&Disk> {
        self.disks.iter().find(|disk| disk.holds(path).is_some())
    }

    /// Returns whether this is an Apple computer.
    #[must_use]
    pub fn is_mac(&self) -> bool {
        let product = self.product.as_deref();
        product.is_some_and(|product| product.contains("Apple"))
    }

    /// Returns whether this is an Apple computer with Apple's own processor.
    #[must_use]
    pub fn is_apple_silicon(&self) -> bool {
        self.cpu.architecture == "aarch64" && self.is_mac()
    }

    /// Returns the Apple processor that the model's name has, such as the `M1 Pro` of
    /// `Apple MacBook Pro (14-inch, M1 Pro, 2021)`.
    #[must_use]
    pub fn apple_chip(&self) -> Option<AppleChip> {
        AppleChip::from_name(self.product.as_deref()?)
    }
}

/// One of Apple's own processors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppleChip {
    /// The 3 of `M3 Max`.
    pub generation: u8,
    /// The largest one of its generation, which is 2 of them in 1.
    pub is_ultra: bool,
}

impl AppleChip {
    fn from_name(name: &str) -> Option<Self> {
        let mut words = name.split(|char: char| !char.is_ascii_alphanumeric());
        let generation = words.find_map(|word| word.strip_prefix('M')?.parse().ok())?;
        Some(Self {
            generation,
            is_ultra: words.next() == Some("Ultra"),
        })
    }
}

/// A processor.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cpu {
    /// Vendor, such as `GenuineIntel`.
    pub vendor: Option<String>,
    /// Architecture, such as `x86_64`.
    pub architecture: String,
    /// Number of threads.
    pub threads: usize,
    /// x86-64 microarchitecture level, from 1 to 4. Packages built for a higher level don't run.
    /// Unknown on other architectures, and in reports from before it was detected.
    pub x86_level: Option<u8>,
}

/// A graphics card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    /// Who made it.
    pub vendor: GpuVendor,
    /// Vendor and device ID, such as `10de:2684`.
    pub pci_id: String,
}

/// Who made a graphics card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuVendor {
    /// AMD.
    Amd,
    /// Intel.
    Intel,
    /// NVIDIA.
    Nvidia,
    /// Anyone else, such as a virtual machine.
    Other,
}

/// A disk.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    /// Kernel name, such as `/dev/nvme0n1`. It can change between restarts.
    pub path: String,
    /// Names that don't change.
    pub ids: Vec<String>,
    /// Model.
    pub model: Option<String>,
    /// Serial number.
    pub serial: Option<String>,
    /// Size.
    pub size_bytes: u64,
    /// Can be unplugged, such as a USB stick.
    pub removable: bool,
    /// Filesystem, when the disk has one without partitions.
    pub filesystem: Option<String>,
    /// Is in use right now, apart from its partitions.
    #[serde(default)]
    pub mounted: bool,
    /// Partitions.
    pub partitions: Vec<Partition>,
    /// Volumes inside the disk or its partitions, such as LVM and open LUKS volumes.
    #[serde(default)]
    pub volumes: Vec<Partition>,
}

impl Disk {
    /// Returns the largest partition, which holds the other system in a dual-boot.
    #[must_use]
    pub fn largest_partition(&self) -> Option<&Partition> {
        self.partitions
            .iter()
            .max_by_key(|partition| partition.size_bytes)
    }

    /// Returns whether the disk or anything on it is in use right now. Open LUKS, LVM and RAID
    /// volumes count even when they aren't mounted, because they keep the partition table from being
    /// replaced.
    #[must_use]
    pub fn is_in_use(&self) -> bool {
        self.mounted
            || !self.volumes.is_empty()
            || self.partitions.iter().any(|partition| partition.mounted)
    }

    /// Returns the largest partition with macOS or its data. Older versions use HFS+.
    #[must_use]
    pub fn macos(&self) -> Option<&Partition> {
        let partitions = self.partitions.iter();
        partitions
            .filter(|partition| matches!(partition.filesystem.as_deref(), Some("apfs" | "hfsplus")))
            .max_by_key(|partition| partition.size_bytes)
    }

    /// Returns how much of the disk no partition uses, which may be in several pieces.
    #[must_use]
    pub fn free_bytes(&self) -> u64 {
        let sizes = self.partitions.iter().map(|partition| partition.size_bytes);
        self.size_bytes.saturating_sub(sizes.sum())
    }

    fn holds(&self, path: &str) -> Option<&Partition> {
        self.partitions
            .iter()
            .chain(&self.volumes)
            .find(|partition| partition.is_at(path))
    }
}

/// A partition or volume.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Partition {
    /// Kernel name, such as `/dev/nvme0n1p1`.
    pub path: String,
    /// Names that don't change.
    pub ids: Vec<String>,
    /// Size.
    pub size_bytes: u64,
    /// Space in use. Only known while it's mounted.
    pub used_bytes: Option<u64>,
    /// Filesystem, such as `ntfs` or `BitLocker`.
    pub filesystem: Option<String>,
    /// Label.
    pub label: Option<String>,
    /// Is in use right now.
    pub mounted: bool,
    /// For a volume, the paths of the partitions and volumes it's in. They're lost together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inside: Vec<String>,
}

impl Partition {
    /// Returns whether `path` is one of its names.
    #[must_use]
    pub fn is_at(&self, path: &str) -> bool {
        self.path == path || self.ids.iter().any(|id| id == path)
    }
}
