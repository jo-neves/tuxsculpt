//! The disks of this computer, and what's on them.

use std::fs;

use serde::Deserialize;

use crate::exec::{
    Failure,
    command::{Cmd, Runner},
};

const COLUMNS: &str = "PATH,TYPE,FSTYPE,UUID,PARTUUID,LABEL,PARTLABEL,MOUNTPOINTS";

/// A partition, a volume or a whole disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct Device {
    pub(super) path: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) fstype: Option<String>,
    uuid: Option<String>,
    pub(super) partuuid: Option<String>,
    label: Option<String>,
    partlabel: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    /// The disk it's on.
    #[serde(skip)]
    pub(super) disk: String,
}

impl Device {
    /// Returns the volume at `path` that this encrypted partition has inside. `tags` is what
    /// `blkid --output export` says about it.
    pub(super) fn unlocked(&self, path: String, tags: &str) -> Self {
        let tag = |name: &str| {
            let mut tags = tags.lines().filter_map(|line| line.split_once('='));
            // Special characters have a backslash before them.
            tags.find(|(tag, _)| *tag == name)
                .map(|(_, value)| value.replace('\\', ""))
        };
        Self {
            path,
            fstype: tag("TYPE"),
            uuid: tag("UUID"),
            label: tag("LABEL"),
            disk: self.disk.clone(),
            ..Self::default()
        }
    }

    /// Returns whether it has a filesystem that a system can be on, and isn't in use.
    pub(super) fn may_have_system(&self) -> bool {
        let is_root = matches!(
            self.fstype.as_deref(),
            Some("ext4" | "xfs" | "btrfs" | "f2fs")
        );
        is_root && self.mountpoints.iter().flatten().next().is_none()
    }

    pub(super) fn is_locked(&self) -> bool {
        self.fstype.as_deref() == Some("crypto_LUKS")
    }

    /// Returns whether a source in `/etc/fstab` means this device.
    pub(super) fn is(&self, source: &str) -> bool {
        let same = |value: &Option<String>, name: &str| {
            let name = name.trim_matches('"');
            value
                .as_deref()
                .is_some_and(|value| value.eq_ignore_ascii_case(name))
        };
        match source.split_once('=') {
            Some(("UUID", id)) => same(&self.uuid, id),
            Some(("PARTUUID", id)) => same(&self.partuuid, id),
            Some(("LABEL", label)) => same(&self.label, label),
            Some(("PARTLABEL", label)) => same(&self.partlabel, label),
            _ => match source
                .strip_prefix("/dev/disk/by-")
                .and_then(|link| link.split_once('/'))
            {
                // Compared by value, because udev may not have made the link of a disk that was
                // just unlocked.
                Some(("uuid", id)) => same(&self.uuid, id),
                Some(("partuuid", id)) => same(&self.partuuid, id),
                Some(("label", label)) => same(&self.label, &without_escapes(label)),
                Some(("partlabel", label)) => same(&self.partlabel, &without_escapes(label)),
                _ => self.path == source || is_same_file(&self.path, source),
            },
        }
    }
}

/// Undoes how udev writes a space in the name of a link.
fn without_escapes(label: &str) -> String {
    label.replace("\\x20", " ")
}

/// Returns whether 2 names below `/dev`, such as `/dev/disk/by-id/…`, lead to the same device.
fn is_same_file(path: &str, source: &str) -> bool {
    source.starts_with("/dev/")
        && fs::canonicalize(source)
            .is_ok_and(|source| fs::canonicalize(path).is_ok_and(|path| path == source))
}

#[derive(Deserialize)]
struct Listed {
    blockdevices: Vec<Nested>,
}

#[derive(Deserialize)]
struct Nested {
    #[serde(flatten)]
    device: Device,
    #[serde(default)]
    children: Vec<Nested>,
}

impl Nested {
    fn collect(self, disk: &str, found: &mut Vec<Device>) {
        found.push(Device {
            disk: disk.to_owned(),
            ..self.device
        });
        for child in self.children {
            child.collect(disk, found);
        }
    }
}

/// Lists every disk, partition and volume, each one before what's on it.
pub(super) fn list(runner: &dyn Runner) -> Result<Vec<Device>, Failure> {
    let output = runner.run(&Cmd::new(
        "lsblk",
        ["--json", "--paths", "--output", COLUMNS],
    ))?;
    let listed: Listed = serde_json::from_str(&output).map_err(|error| {
        let message = format!("Couldn't read the list of disks: {error}.");
        Failure::problem("disk_not_read", message)
    })?;
    let mut found = Vec::new();
    for device in listed.blockdevices {
        let disk = device.device.path.clone();
        device.collect(&disk, &mut found);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_known_by_all_its_names() {
        let device = Device {
            path: "/dev/sda2".to_owned(),
            uuid: Some("root-1".to_owned()),
            partuuid: Some("part-2".to_owned()),
            label: Some("My disk".to_owned()),
            ..Device::default()
        };
        for source in [
            "/dev/sda2",
            "UUID=root-1",
            "PARTUUID=\"PART-2\"",
            // Ubuntu's installer writes these.
            "/dev/disk/by-uuid/root-1",
            "/dev/disk/by-partuuid/part-2",
            "/dev/disk/by-label/My\\x20disk",
        ] {
            assert!(device.is(source), "{source}");
        }
        for source in ["/dev/sda1", "/dev/disk/by-uuid/other", "tmpfs", "none"] {
            assert!(!device.is(source), "{source}");
        }
        let null = Device {
            path: "/dev/null".to_owned(),
            ..Device::default()
        };
        assert!(null.is("/dev/../dev/null"));
    }
}
