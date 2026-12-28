//! What an installed system mounts, from its `/etc/fstab`.

/// A line of `/etc/fstab`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) source: String,
    pub(super) path: String,
    pub(super) filesystem: String,
    pub(super) options: String,
}

impl Entry {
    /// Returns whether the system starts without it.
    pub(super) fn is_optional(&self) -> bool {
        let mut options = self.options.split(',');
        options.any(|option| matches!(option, "nofail" | "noauto"))
    }

    /// Returns whether the system's own files are there, instead of someone's data.
    pub(super) fn is_part_of_system(&self) -> bool {
        self.is_in(&["/boot", "/efi", "/usr", "/var"])
    }

    /// Returns whether a change by `tuxsculpt` can have files there: also the users' settings, what
    /// packages put in `/opt`, and Snapper's snapshots.
    pub(super) fn can_have_changes(&self) -> bool {
        self.is_part_of_system() || self.is_in(&["/home", "/opt", "/root", "/.snapshots"])
    }

    fn is_in(&self, folders: &[&str]) -> bool {
        folders.iter().any(|folder| {
            let rest = self.path.strip_prefix(folder);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    /// Returns the btrfs subvolume it mounts.
    pub(super) fn subvolume(&self) -> Option<&str> {
        let mut options = self.options.split(',');
        options.find_map(|option| option.strip_prefix("subvol="))
    }
}

/// Reads `/etc/fstab`, with parents before what's inside them.
pub(super) fn parse(text: &str) -> Vec<Entry> {
    let mut entries: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mut next = || fields.next().map(|field| field.replace("\\040", " "));
            Some(Entry {
                source: next()?,
                path: next()?,
                filesystem: next()?,
                options: next().unwrap_or_else(|| "defaults".to_owned()),
            })
        })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_are_read_with_parents_first() {
        let entries = parse(
            "# A comment\n\nUUID=2 /boot/efi vfat umask=0077 0 2\nUUID=1 /my\\040data ext4 nofail\n\
             UUID=1 / btrfs rw,subvol=/@ 0 0\nUUID=3 none swap\nbroken line\n",
        );
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["/", "/boot/efi", "/my data", "none"]);
        assert_eq!(entries[0].subvolume(), Some("/@"));
        assert!(entries[1].is_part_of_system() && !entries[1].is_optional());
        assert!(!entries[2].is_part_of_system() && entries[2].is_optional());
    }
}
