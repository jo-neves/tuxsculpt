//! Detection on Linux, from `/proc`, `/sys`, `/dev` and `lsblk`.

use std::{collections::BTreeMap, fs, path::Path, process::Command};

use serde::{Deserialize, Deserializer};

use super::{Cpu, Disk, Gpu, GpuVendor, Hardware, Partition};
use crate::config::system::Firmware;

const SECURE_BOOT_VARIABLE: &str =
    "sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";
/// PCI class of every display controller.
const DISPLAY_CLASS: &str = "0x03";
/// PCI ID of the controller in Apple's T2 chip.
const APPLE_T2: (&str, &str) = ("106b", "1801");
/// Broadcom's PCI ID.
const BROADCOM: &str = "14e4";
/// Broadcom's Wi-Fi chips in Macs that no driver in Linux works with, or only one that needs
/// firmware that distros can't ship.
const CLOSED_WIFI: [&str; 4] = ["4328", "432b", "4331", "43a0"];
/// The `FaceTime` HD camera, which isn't connected over USB like the older ones.
const FACETIME_CAMERA: &str = "1570";
/// The processor flags that each x86-64 level adds, from the x86-64 psABI. `lm` is 64-bit mode;
/// `pni` is SSE3 and `abm` is LZCNT.
const X86_LEVELS: [&[&str]; 4] = [
    &["lm", "cmov", "cx8", "fpu", "fxsr", "mmx", "syscall", "sse2"],
    &[
        "cx16", "lahf_lm", "popcnt", "pni", "sse4_1", "sse4_2", "ssse3",
    ],
    &[
        "avx", "avx2", "bmi1", "bmi2", "f16c", "fma", "abm", "movbe", "xsave",
    ],
    &["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl"],
];
/// Folders with stable names, best first. Names that come from a filesystem or a partition table are
/// last, because they're lost when the disk is erased.
const NAME_FOLDERS: [&str; 6] = [
    "by-id",
    "by-path",
    "by-partuuid",
    "by-uuid",
    "by-partlabel",
    "by-label",
];
/// `NAME` isn't read, but `lsblk` only puts partitions inside their disks when it's listed.
const LSBLK_COLUMNS: &str =
    "NAME,PATH,KNAME,TYPE,SIZE,MODEL,SERIAL,FSTYPE,LABEL,FSUSED,MOUNTPOINTS,RM";

/// Reads the hardware of this computer.
///
/// # Errors
///
/// Fails when `lsblk` is missing or its output can't be read.
pub fn detect() -> Result<Hardware, String> {
    let output = Command::new("lsblk")
        .args(["--json", "--bytes", "--output", LSBLK_COLUMNS])
        .output()
        .map_err(|error| format!("Couldn't run lsblk: {error}."))?;
    tracing::debug!(status = %output.status, "Ran lsblk");
    if !output.status.success() {
        return Err(format!(
            "lsblk failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    read(Path::new("/"), &String::from_utf8_lossy(&output.stdout))
}

/// Reads the hardware from the system files below `root` and the JSON output of `lsblk`.
///
/// # Errors
///
/// Fails when `lsblk` isn't valid output. Missing system files only leave fields empty, because
/// containers and virtual machines don't have all of them.
pub fn read(root: &Path, lsblk: &str) -> Result<Hardware, String> {
    let lsblk: Lsblk = serde_json::from_str(lsblk)
        .map_err(|error| format!("Couldn't read the output of lsblk: {error}."))?;
    let ids = stable_names(root);
    let (vendor, model) = (dmi(root, "sys_vendor"), dmi(root, "product_name"));
    let pci = pci_devices(root);
    let broadcom = || pci.iter().filter(|pci| pci.vendor == BROADCOM);
    let is_uefi = root.join("sys/firmware/efi").exists();
    Ok(Hardware {
        virtual_machine: virtual_machine(vendor.as_deref(), model.as_deref()).map(str::to_owned),
        product: product_name(root, vendor, model),
        cpu: cpu(root),
        memory_bytes: memory(root),
        firmware: if is_uefi {
            Firmware::Uefi
        } else {
            Firmware::Bios
        },
        // The first 4 bytes of an EFI variable are its attributes.
        secure_boot: fs::read(root.join(SECURE_BOOT_VARIABLE))
            .ok()
            .and_then(|bytes| bytes.get(4).map(|&value| value == 1)),
        tpm2: text(root, "sys/class/tpm/tpm0/tpm_version_major").as_deref() == Some("2"),
        apple_t2: pci
            .iter()
            .any(|pci| (pci.vendor.as_str(), pci.device.as_str()) == APPLE_T2),
        broadcom_wifi: broadcom().any(|pci| CLOSED_WIFI.contains(&pci.device.as_str())),
        facetime_camera: broadcom().any(|pci| pci.device == FACETIME_CAMERA),
        gpus: pci
            .iter()
            .filter(|pci| pci.class.starts_with(DISPLAY_CLASS))
            .map(PciDevice::to_gpu)
            .collect(),
        disks: lsblk
            .blockdevices
            .into_iter()
            .filter(BlockDevice::is_disk)
            .map(|device| device.into_disk(&ids))
            .collect(),
    })
}

fn text(root: &Path, file: &str) -> Option<String> {
    let text = fs::read_to_string(root.join(file)).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn dmi(root: &Path, field: &str) -> Option<String> {
    text(root, &format!("sys/class/dmi/id/{field}"))
}

fn product_name(root: &Path, vendor: Option<String>, model: Option<String>) -> Option<String> {
    match (vendor, model) {
        (Some(vendor), Some(model)) => Some(format!("{vendor} {model}")),
        (Some(name), None) | (None, Some(name)) => Some(name),
        // Apple Silicon and other ARM computers have a device tree instead.
        (None, None) => {
            text(root, "proc/device-tree/model").map(|name| name.trim_end_matches('\0').to_owned())
        }
    }
}

fn virtual_machine(vendor: Option<&str>, product: Option<&str>) -> Option<&'static str> {
    match (vendor?, product.unwrap_or_default()) {
        ("QEMU", _) => Some("qemu"),
        ("innotek GmbH", _) => Some("virtualbox"),
        ("Microsoft Corporation", "Virtual Machine") => Some("hyper-v"),
        (vendor, _) if vendor.starts_with("VMware") => Some("vmware"),
        _ => None,
    }
}

fn cpu(root: &Path) -> Cpu {
    let info = text(root, "proc/cpuinfo").unwrap_or_default();
    let fields = || info.lines().filter_map(|line| line.split_once(':'));
    Cpu {
        vendor: fields()
            .find(|(name, _)| name.trim() == "vendor_id")
            .map(|(_, value)| value.trim().to_owned()),
        architecture: std::env::consts::ARCH.to_owned(),
        threads: fields()
            .filter(|(name, _)| name.trim() == "processor")
            .count(),
        x86_level: fields()
            .find(|(name, _)| name.trim() == "flags")
            .and_then(|(_, flags)| x86_level(flags)),
    }
}

/// Returns the highest x86-64 level whose flags, and those of every level below, are all in
/// `flags`. `None` when it isn't a 64-bit x86 processor.
fn x86_level(flags: &str) -> Option<u8> {
    let flags: Vec<_> = flags.split_whitespace().collect();
    let levels = X86_LEVELS
        .iter()
        .take_while(|needed| needed.iter().all(|flag| flags.contains(flag)))
        .count();
    u8::try_from(levels).ok().filter(|&level| level > 0)
}

fn memory(root: &Path) -> Option<u64> {
    let info = text(root, "proc/meminfo")?;
    let total = info
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    let kibibytes: u64 = total.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kibibytes * 1024)
}

struct PciDevice {
    class: String,
    vendor: String,
    device: String,
}

impl PciDevice {
    fn to_gpu(&self) -> Gpu {
        Gpu {
            vendor: match self.vendor.as_str() {
                "1002" => GpuVendor::Amd,
                "8086" => GpuVendor::Intel,
                "10de" => GpuVendor::Nvidia,
                _ => GpuVendor::Other,
            },
            pci_id: format!("{}:{}", self.vendor, self.device),
        }
    }
}

/// Returns the PCI devices in slot order.
fn pci_devices(root: &Path) -> Vec<PciDevice> {
    let folder = root.join("sys/bus/pci/devices");
    let Ok(entries) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut slots: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    slots.sort_unstable();
    slots
        .iter()
        .filter_map(|slot| {
            let id = |name| Some(text(slot, name)?.trim_start_matches("0x").to_owned());
            Some(PciDevice {
                class: text(slot, "class")?,
                vendor: id("vendor")?,
                device: id("device")?,
            })
        })
        .collect()
}

/// Returns the names in `/dev/disk` for each kernel name, such as `nvme0n1`.
fn stable_names(root: &Path) -> BTreeMap<String, Vec<String>> {
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for folder in NAME_FOLDERS {
        let Ok(entries) = fs::read_dir(root.join("dev/disk").join(folder)) else {
            continue;
        };
        let mut links: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        links.sort_unstable();
        for link in links {
            let Ok(target) = fs::read_link(&link) else {
                continue;
            };
            let (Some(device), Some(name)) = (target.file_name(), link.file_name()) else {
                continue;
            };
            names
                .entry(device.to_string_lossy().into_owned())
                .or_default()
                .push(format!("/dev/disk/{folder}/{}", name.to_string_lossy()));
        }
    }
    names
}

#[derive(Deserialize)]
struct Lsblk {
    blockdevices: Vec<BlockDevice>,
}

#[derive(Deserialize)]
struct BlockDevice {
    path: String,
    /// Kernel name, such as `dm-0`. Only differs from the path for mapped volumes.
    kname: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    size: u64,
    model: Option<String>,
    serial: Option<String>,
    fstype: Option<String>,
    label: Option<String>,
    #[serde(default, deserialize_with = "number_or_text")]
    fsused: Option<u64>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    rm: bool,
    #[serde(default)]
    children: Vec<BlockDevice>,
}

impl BlockDevice {
    /// Returns whether it's a disk. Compressed memory calls itself one too.
    fn is_disk(&self) -> bool {
        self.kind == "disk" && !self.path.starts_with("/dev/zram")
    }

    fn ids(&self, names: &BTreeMap<String, Vec<String>>) -> Vec<String> {
        let name = self
            .kname
            .as_deref()
            .unwrap_or_else(|| self.path.trim_start_matches("/dev/"));
        let mut ids = names.get(name).cloned().unwrap_or_default();
        if self.kind == "lvm" {
            ids.extend(lvm_name(&self.path));
        }
        ids
    }

    fn into_disk(self, names: &BTreeMap<String, Vec<String>>) -> Disk {
        let mut volumes = Vec::new();
        self.volumes(names, &[], &mut volumes);
        Disk {
            ids: self.ids(names),
            mounted: self.is_in_use(|child| child.kind != "part"),
            volumes,
            path: self.path,
            model: self.model.map(|model| model.trim().to_owned()),
            serial: self.serial.map(|serial| serial.trim().to_owned()),
            size_bytes: self.size,
            removable: self.rm,
            filesystem: self.fstype,
            partitions: self
                .children
                .iter()
                .filter(|child| child.kind == "part")
                .map(|child| child.to_partition(names, &[]))
                .collect(),
        }
    }

    /// Collects what's inside it, such as LUKS and LVM volumes. `inside` holds the paths that led
    /// here.
    fn volumes(
        &self,
        names: &BTreeMap<String, Vec<String>>,
        inside: &[String],
        found: &mut Vec<Partition>,
    ) {
        for child in &self.children {
            if child.kind != "part" {
                found.push(child.to_partition(names, inside));
            }
            let inside = [inside, std::slice::from_ref(&child.path)].concat();
            child.volumes(names, &inside, found);
        }
    }

    /// Returns whether it, or anything on top of it such as LUKS or LVM, is mounted.
    fn is_mounted(&self) -> bool {
        self.is_in_use(|_| true)
    }

    /// Returns whether it, or one of the children that `counts` accepts, is mounted.
    fn is_in_use(&self, counts: impl Fn(&Self) -> bool) -> bool {
        self.mountpoints.iter().any(Option::is_some)
            || self
                .children
                .iter()
                .any(|child| counts(child) && child.is_mounted())
    }

    fn to_partition(&self, names: &BTreeMap<String, Vec<String>>, inside: &[String]) -> Partition {
        Partition {
            ids: self.ids(names),
            mounted: self.is_mounted(),
            path: self.path.clone(),
            size_bytes: self.size,
            used_bytes: self.fsused,
            filesystem: self.fstype.clone(),
            label: self.label.clone(),
            inside: inside.to_vec(),
        }
    }
}

/// Returns the `/dev/<group>/<volume>` name of an LVM volume at `/dev/mapper/<group>-<volume>`,
/// where a hyphen inside either name is doubled.
fn lvm_name(path: &str) -> Option<String> {
    let name = path.strip_prefix("/dev/mapper/")?.replace("--", "\0");
    let (group, volume) = name.split_once('-')?;
    Some(format!("/dev/{group}/{volume}").replace('\0', "-"))
}

/// `lsblk` writes the used space as text in some versions and as a number in others.
fn number_or_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumberOrText {
        Number(u64),
        Text(String),
    }
    Ok(match Option::deserialize(deserializer)? {
        Some(NumberOrText::Number(number)) => Some(number),
        Some(NumberOrText::Text(text)) => text.parse().ok(),
        None => None,
    })
}
