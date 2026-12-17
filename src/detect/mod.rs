//! What computer this is: processor, memory, firmware, graphics cards and disks.

pub mod linux;

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::config::system::Firmware;

/// The parts of a computer that affect an install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Returns whether this is an Apple computer with Apple's own processor.
    #[must_use]
    pub fn is_apple_silicon(&self) -> bool {
        self.cpu.architecture == "aarch64"
            && self
                .product
                .as_deref()
                .is_some_and(|product| product.contains("Apple"))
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
    /// Partitions.
    pub partitions: Vec<Partition>,
}

/// A partition.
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
}

impl Partition {
    /// Returns whether `path` is one of its names.
    #[must_use]
    pub fn is_at(&self, path: &str) -> bool {
        self.path == path || self.ids.iter().any(|id| id == path)
    }
}
