//! The disks of this computer, and what's on them.

use std::fs;

use serde::Deserialize;

use super::{
    Failure,
    command::{Cmd, Runner},
};

/// Without the name, `lsblk` doesn't say which disk a partition is on.
const COLUMNS: &str = "NAME,PATH,TYPE,FSTYPE,UUID,PARTUUID,LABEL,PARTLABEL,MOUNTPOINTS";

/// How a disk is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum Access {
    /// Changes nothing, not even what a filesystem repairs by itself.
    ReadOnly,
    ReadWrite,
}

/// A partition, a volume or a whole disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(in crate::exec) struct Device {
    pub(in crate::exec) path: String,
    #[serde(rename = "type")]
    pub(in crate::exec) kind: String,
    pub(in crate::exec) fstype: Option<String>,
    uuid: Option<String>,
    pub(in crate::exec) partuuid: Option<String>,
    label: Option<String>,
    partlabel: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    /// The disk it's on.
    #[serde(skip)]
    pub(in crate::exec) disk: String,
    /// The other disks it's on, when it combines several.
    #[serde(skip)]
    other_disks: Vec<String>,
}

impl Device {
    /// Returns the volume at `path` that this encrypted partition has inside. `tags` is what
    /// `blkid --output export` says about it.
    pub(in crate::exec) fn unlocked(&self, path: String, tags: &str) -> Self {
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
            other_disks: self.other_disks.clone(),
            ..Self::default()
        }
    }

    /// Remembers that it's on this disk too.
    fn add_disk(&mut self, disk: &str) {
        self.other_disks.push(disk.to_owned());
    }

    /// Returns every disk it's on.
    pub(in crate::exec) fn disks(&self) -> Vec<&str> {
        let others = self.other_disks.iter().map(String::as_str);
        std::iter::once(self.disk.as_str()).chain(others).collect()
    }

    /// Returns whether it has a filesystem that a system can be on, and isn't in use.
    pub(in crate::exec) fn may_have_system(&self) -> bool {
        let is_root = matches!(
            self.fstype.as_deref(),
            Some("ext4" | "xfs" | "btrfs" | "f2fs")
        );
        is_root && self.mountpoints.iter().flatten().next().is_none()
    }

    pub(in crate::exec) fn is_locked(&self) -> bool {
        self.fstype.as_deref() == Some("crypto_LUKS")
    }

    /// Returns whether a source in `/etc/fstab` means this device.
    pub(in crate::exec) fn is(&self, source: &str) -> bool {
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

/// Returns the options to mount a filesystem with.
pub(in crate::exec) fn mount_options(filesystem: &str, access: Access) -> &'static str {
    if access == Access::ReadWrite {
        return "rw";
    }
    // Without these, even a read-only mount repairs the filesystem after a crash, or fails when the
    // device is read-only too.
    match filesystem {
        "ext4" => "ro,noload",
        "xfs" | "f2fs" => "ro,norecovery",
        "btrfs" => "ro,rescue=nologreplay",
        _ => "ro",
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
        // An array is listed below each of its disks.
        let known = found
            .iter_mut()
            .find(|known| known.path == self.device.path);
        if let Some(known) = known {
            known.add_disk(disk);
            for child in self.children {
                child.collect(disk, found);
            }
            return;
        }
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
pub(in crate::exec) fn list(runner: &dyn Runner) -> Result<Vec<Device>, Failure> {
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
    fn an_array_is_listed_once_with_all_its_disks() {
        let array = || {
            let inside = serde_json::json!({ "path": "/dev/mapper/root", "type": "crypt" });
            serde_json::json!({ "path": "/dev/md127", "type": "raid1", "children": [inside] })
        };
        let disks = ["/dev/sda", "/dev/sdb"]
            .map(|path| serde_json::json!({ "path": path, "type": "disk", "children": [array()] }));
        let listed = serde_json::json!({ "blockdevices": disks }).to_string();
        let runner = crate::exec::testing::Recorder::default().answer("lsblk", &listed);
        let found = list(&runner).unwrap();
        runner.find("--output NAME,");
        let paths: Vec<_> = found.iter().map(|device| device.path.as_str()).collect();
        assert_eq!(
            paths,
            ["/dev/sda", "/dev/md127", "/dev/mapper/root", "/dev/sdb"]
        );
        assert_eq!(found[1].disks(), ["/dev/sda", "/dev/sdb"]);
        assert_eq!(found[2].disks(), ["/dev/sda", "/dev/sdb"]);
    }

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
