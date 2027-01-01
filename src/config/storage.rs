//! Disks, encryption and dual-boot.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::skip_serializing_none;

use super::{
    check::{Check, deserialize_checked},
    text::{AbsolutePath, DevicePath, DiskTarget, SecretRef, Size},
};

/// Where and how to install. The layout can't be changed after install.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    /// The disk to install to, or `image` to build a disk image.
    pub target: Option<DiskTarget>,
    /// The disk image to build. Only used when `target` is `image`.
    pub image: Option<DiskImage>,
    /// How to lay out the disk.
    pub scheme: Option<DiskScheme>,
    /// Partition table type.
    pub table: Option<PartitionTable>,
    /// Filesystem for the root partition. In a manual layout, that partition's own one wins.
    pub filesystem: Option<Filesystem>,
    /// Btrfs subvolumes.
    pub subvolumes: Option<Vec<Subvolume>>,
    /// Swap space.
    pub swap: Option<Swap>,
    /// Put the system on LVM volumes.
    pub lvm: Option<bool>,
    /// Combine several disks.
    #[serde(default, deserialize_with = "deserialize_checked")]
    pub raid: Option<Raid>,
    /// Folders to keep when reinstalling, such as `/home`.
    pub keep: Option<Vec<AbsolutePath>>,
    /// Partitions to create, keep, format or delete. Only used when `scheme` is `manual`.
    pub partitions: Option<Vec<Partition>>,
}

impl Disk {
    /// Returns the folders to keep when reinstalling.
    #[must_use]
    pub fn kept(&self) -> &[AbsolutePath] {
        self.keep.as_deref().unwrap_or_default()
    }

    /// Returns whether partitions are changed 1 by 1, instead of replacing the partition table.
    #[must_use]
    pub fn edits_partitions(&self) -> bool {
        self.scheme == Some(DiskScheme::Manual) || !self.kept().is_empty()
    }
}

/// A disk image to build.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskImage {
    /// File to write, relative to this config. Replacing one needs `--i-understand-data-risk`.
    pub path: Option<String>,
    /// Image format.
    pub format: Option<ImageFormat>,
    /// Size of the disk inside the image.
    pub size: Option<Size>,
}

/// A disk image format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ImageFormat {
    /// Plain disk contents.
    Raw,
    /// QEMU.
    Qcow2,
    /// Hyper-V.
    Vhdx,
    /// `VMware`.
    Vmdk,
}

/// How to lay out the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DiskScheme {
    /// Use the whole disk with a recommended layout.
    Auto,
    /// Choose every partition yourself.
    Manual,
    /// Install next to the system already on the disk.
    DualBoot,
}

/// Partition table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionTable {
    /// GPT. The right choice for almost every computer.
    Gpt,
    /// MBR, for old BIOS computers.
    Mbr,
}

/// A filesystem.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Filesystem {
    /// ext4.
    Ext4,
    /// Btrfs.
    Btrfs,
    /// XFS.
    Xfs,
    /// F2FS.
    F2fs,
    /// ZFS, where the distro packages it.
    Zfs,
    /// FAT, for the EFI partition.
    Vfat,
}

impl Filesystem {
    /// Returns the filesystem with this kernel driver.
    #[must_use]
    pub fn from_driver(name: &str) -> Option<Self> {
        [
            Self::Ext4,
            Self::Btrfs,
            Self::Xfs,
            Self::F2fs,
            Self::Zfs,
            Self::Vfat,
        ]
        .into_iter()
        .find(|filesystem| filesystem.driver() == name)
    }

    /// Returns the name of its kernel driver, which mounts use too.
    #[must_use]
    pub const fn driver(self) -> &'static str {
        match self {
            Self::Ext4 => "ext4",
            Self::Btrfs => "btrfs",
            Self::Xfs => "xfs",
            Self::F2fs => "f2fs",
            Self::Zfs => "zfs",
            Self::Vfat => "vfat",
        }
    }
}

/// A btrfs subvolume.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subvolume {
    /// Subvolume name, such as `@home`.
    pub name: String,
    /// Where it appears on the new system.
    pub mount: AbsolutePath,
}

/// Swap space.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Swap {
    /// Type of swap.
    #[serde(rename = "type")]
    pub kind: Option<SwapKind>,
    /// Amount of swap. Chosen from the computer's memory when left out.
    pub size: Option<Size>,
}

/// Type of swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SwapKind {
    /// No swap.
    None,
    /// A swap partition.
    Partition,
    /// A swap file.
    File,
    /// Compressed swap in memory.
    Zram,
}

/// Several disks combined into one.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = raid_rules)]
pub struct Raid {
    /// RAID level.
    pub level: Option<RaidLevel>,
    /// What combines the disks.
    pub backend: Option<RaidBackend>,
    /// Every disk in the array, including the target.
    pub disks: Option<RaidDisks>,
}

/// The fewest disks RAID 10 works with.
const RAID10_MIN_DISKS: usize = 4;

impl Check for Raid {
    fn check(&self) -> Result<(), &'static str> {
        let (Some(RaidLevel::Raid10), Some(disks)) = (self.level, &self.disks) else {
            return Ok(());
        };
        if disks.as_slice().len() < RAID10_MIN_DISKS {
            return Err("RAID 10 needs at least 4 disks. Add more disks, or use \"raid1\".");
        }
        Ok(())
    }
}

/// Adds the rule in [`Raid::check`] to the schema.
fn raid_rules(schema: &mut schemars::Schema) {
    schema.insert(
        "if".to_owned(),
        json!({ "properties": { "level": { "const": "raid10" } }, "required": ["level"] }),
    );
    schema.insert(
        "then".to_owned(),
        json!({ "properties": { "disks": { "minItems": RAID10_MIN_DISKS } } }),
    );
}

/// The disks in an array: 2 or more, each listed once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Vec<DevicePath>", into = "Vec<DevicePath>")]
#[schemars(!try_from, !into)]
pub struct RaidDisks(#[schemars(length(min = 2), extend("uniqueItems" = true))] Vec<DevicePath>);

impl RaidDisks {
    /// Returns the disks.
    #[must_use]
    pub fn as_slice(&self) -> &[DevicePath] {
        &self.0
    }
}

impl TryFrom<Vec<DevicePath>> for RaidDisks {
    type Error = &'static str;

    fn try_from(disks: Vec<DevicePath>) -> Result<Self, Self::Error> {
        if disks.len() < 2 {
            return Err("RAID needs at least 2 disks. Add another disk, or remove \"raid\".");
        }
        let unique: HashSet<_> = disks.iter().collect();
        if unique.len() < disks.len() {
            return Err("The same disk is listed twice in \"raid\". List each disk once.");
        }
        Ok(Self(disks))
    }
}

impl From<RaidDisks> for Vec<DevicePath> {
    fn from(disks: RaidDisks) -> Self {
        disks.0
    }
}

/// RAID level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RaidLevel {
    /// Faster and larger, but losing 1 disk loses everything.
    Raid0,
    /// Every disk holds a full copy.
    Raid1,
    /// Copies spread over 4 or more disks.
    Raid10,
}

/// What combines the disks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RaidBackend {
    /// Linux software RAID.
    Mdadm,
    /// The filesystem's own RAID, on btrfs and ZFS.
    Native,
}

/// A partition in a manual layout.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Partition {
    /// What to do with the partition.
    pub action: PartitionAction,
    /// The existing partition. Required unless `action` is `create`.
    pub device: Option<DevicePath>,
    /// The disk to create the partition on. The install target when left out.
    pub disk: Option<DevicePath>,
    /// Where it appears on the new system.
    pub mount: Option<AbsolutePath>,
    /// Size of a new partition. Uses the remaining space when left out.
    pub size: Option<Size>,
    /// Filesystem for a new or formatted partition. Required with `mount`, except for `/`.
    pub filesystem: Option<Filesystem>,
    /// Partition label.
    pub label: Option<String>,
}

/// What to do with a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionAction {
    /// Create a new partition.
    Create,
    /// Use an existing partition without changing its data.
    Keep,
    /// Erase an existing partition and use it.
    Format,
    /// Delete an existing partition.
    Delete,
}

/// Disk encryption. Can't be changed after install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Encryption {
    /// Encrypt the whole system with LUKS2.
    pub luks: Option<bool>,
    /// Ways to unlock the disk.
    pub unlock: Option<Vec<UnlockMethod>>,
    /// Passphrase for the disk. Asked for when left out.
    pub passphrase: Option<SecretRef>,
    /// Keyfile that unlocks the disk.
    pub keyfile: Option<SecretRef>,
    /// TPM2 registers that must match before the disk unlocks by itself.
    pub tpm2_pcrs: Option<Vec<Tpm2Pcr>>,
    /// Create a recovery key and show it once.
    pub recovery_key: Option<bool>,
    /// Also encrypt `/boot`. Needs GRUB, and makes unlocking slower.
    pub encrypted_boot: Option<bool>,
    /// Encrypt swap.
    pub encrypted_swap: Option<bool>,
    /// Allow hibernation. Needs swap inside the encrypted disk.
    pub hibernation: Option<bool>,
    /// Encrypt home folders only, instead of the whole system.
    pub home: Option<HomeEncryption>,
}

/// A TPM2 register number, from 0 to 23.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "u8", into = "u8")]
#[schemars(!try_from, !into)]
pub struct Tpm2Pcr(#[schemars(range(max = 23))] u8);

impl Tpm2Pcr {
    /// Returns the register number.
    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Tpm2Pcr {
    type Error = &'static str;

    fn try_from(register: u8) -> Result<Self, Self::Error> {
        if register > 23 {
            return Err("Use a TPM2 register number from 0 to 23.");
        }
        Ok(Self(register))
    }
}

impl From<Tpm2Pcr> for u8 {
    fn from(register: Tpm2Pcr) -> Self {
        register.0
    }
}

/// A way to unlock an encrypted disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UnlockMethod {
    /// Type a passphrase.
    Passphrase,
    /// A key stored in a file.
    Keyfile,
    /// The computer's TPM2 chip.
    Tpm2,
    /// A FIDO2 security key.
    Fido2,
}

/// How home folders are encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HomeEncryption {
    /// fscrypt.
    Fscrypt,
    /// systemd-homed. Needs systemd.
    SystemdHomed,
}

/// Installing next to another system.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DualBoot {
    /// The system to keep.
    pub system: Option<OtherSystem>,
    /// Space to free for Linux.
    pub linux_size: Option<Size>,
    /// How the computer's clock stores time.
    pub clock: Option<Clock>,
}

/// The system to keep next to Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum OtherSystem {
    /// Windows.
    Windows,
    /// macOS.
    Macos,
}

/// How the computer's clock stores time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Clock {
    /// UTC, with a small change in Windows.
    Utc,
    /// Local time.
    Local,
}
