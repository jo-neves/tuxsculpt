//! What computer this is: processor, memory, firmware, graphics cards and disks.

pub mod linux;
pub(crate) mod macos;
mod pci;
pub(crate) mod windows;

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::config::{storage::Filesystem, system::Firmware};

/// The folder of the names that disks get in Windows and macOS. `tuxsculpt` turns them into Linux's
/// own names when it continues there.
pub const PORTABLE_NAMES: &str = "/dev/tuxsculpt/";

/// What the filesystem of an encrypted partition is called.
pub(crate) const LUKS_FILESYSTEM: &str = "crypto_LUKS";

/// The operating system that `tuxsculpt` runs on, when it isn't Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Host {
    /// Windows.
    Windows,
    /// macOS.
    Macos,
}

impl Host {
    /// Returns the system this runs on, or `None` on Linux.
    #[must_use]
    pub fn current() -> Option<Self> {
        // The tests run on any computer.
        #[cfg(debug_assertions)]
        for (variable, host) in [
            ("TUXSCULPT_TEST_WINDOWS", Self::Windows),
            ("TUXSCULPT_TEST_MACOS", Self::Macos),
        ] {
            if std::env::var_os(variable).is_some() {
                return Some(host);
            }
        }
        if cfg!(windows) {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Macos)
        } else {
            None
        }
    }
}

/// Reads the hardware of this computer.
///
/// # Errors
///
/// Says what couldn't be read.
pub fn detect() -> Result<Hardware, String> {
    match Host::current() {
        None => linux::detect(),
        Some(Host::Windows) => windows::detect(),
        Some(Host::Macos) => macos::detect(),
    }
}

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
    /// The system it was detected from, when that isn't Linux. It can do things to its own disk that
    /// Linux can't.
    #[serde(default)]
    pub host: Option<Host>,
    /// Disks, without loop devices and compressed memory.
    pub disks: Vec<Disk>,
    /// The folders in `disk.keep` of the config, where the installed system has them. Left out when
    /// nothing looked for them.
    #[serde(default)]
    pub folders: Option<Vec<KeptFolder>>,
}

/// A folder of an installed system that a new one keeps.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptFolder {
    /// Where it is on both systems, such as `/home`.
    pub path: String,
    /// The partition it's on.
    pub device: String,
    /// The btrfs subvolume it is, when it isn't the whole partition.
    pub subvolume: Option<String>,
    /// Filesystem.
    pub filesystem: Filesystem,
    /// The partition is encrypted.
    #[serde(default)]
    pub encrypted: bool,
    /// The installed system is on the same partition.
    #[serde(default)]
    pub with_system: bool,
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

/// Returns the virtual machine that the computer's manufacturer and model stand for.
fn virtual_machine(vendor: Option<&str>, product: Option<&str>) -> Option<&'static str> {
    match (vendor?, product.unwrap_or_default()) {
        ("QEMU", _) => Some("qemu"),
        ("innotek GmbH", _) => Some("virtualbox"),
        ("Microsoft Corporation", "Virtual Machine") => Some("hyper-v"),
        (vendor, _) if vendor.starts_with("VMware") => Some("vmware"),
        _ => None,
    }
}

/// Returns this processor's x86-64 level by asking the processor, for systems that don't list what it
/// can do.
fn own_x86_level() -> Option<u8> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as has;
        let levels = [
            has!("sse3")
                && has!("ssse3")
                && has!("sse4.1")
                && has!("sse4.2")
                && has!("popcnt")
                && has!("cmpxchg16b"),
            has!("avx")
                && has!("avx2")
                && has!("bmi1")
                && has!("bmi2")
                && has!("f16c")
                && has!("fma")
                && has!("lzcnt")
                && has!("movbe"),
            has!("avx512f")
                && has!("avx512bw")
                && has!("avx512cd")
                && has!("avx512dq")
                && has!("avx512vl"),
        ];
        let higher = levels.into_iter().take_while(|has_all| *has_all).count();
        // Every 64-bit processor has the first level.
        u8::try_from(higher + 1).ok()
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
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
