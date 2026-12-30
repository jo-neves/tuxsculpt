//! What a step does, as data. Running the steps is a separate job.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use crate::config::{
    desktop::DotfilesMethod,
    security::LoginShell,
    storage::{Filesystem, ImageFormat, PartitionTable, RaidBackend, RaidLevel, UnlockMethod},
    system::{Bootloader, DistroName, Firmware},
};

/// The order steps run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// Checks that change nothing.
    Preflight,
    /// Copies of the system, to go back to.
    BackUp,
    /// Partitions.
    Partition,
    /// Encryption.
    Encrypt,
    /// Filesystems.
    Format,
    /// Mounting the new system.
    Mount,
    /// The distro's base system.
    Bootstrap,
    /// Settings and packages every system needs.
    Configure,
    /// The bootloader.
    Bootloader,
    /// Apps and tools.
    Packages,
    /// Desktop, shell, themes and dotfiles.
    Desktop,
    /// Services.
    Services,
    /// Tools that manage the system later.
    ConfigManagement,
    /// The user's own files and scripts.
    PostInstall,
    /// Recording what was installed.
    State,
    /// Unmounting.
    Unmount,
}

/// What a step does.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Action {
    /// Check the computer, the tools and the network.
    Check,
    /// Create an empty disk image.
    CreateImage {
        /// File to write.
        path: String,
        /// Size.
        size: String,
    },
    /// Convert a finished disk image.
    FinishImage {
        /// File to write.
        path: String,
        /// Format.
        format: ImageFormat,
    },
    /// Shrink another system's partition.
    Shrink {
        /// Disk.
        disk: String,
        /// Space to free.
        free: String,
    },
    /// Change the partition table.
    Partition {
        /// Disks to change. Can be more than 1 with RAID and manual layouts.
        disks: Vec<String>,
        /// Partition table type.
        table: PartitionTable,
        /// Replace the whole table.
        erase_disk: bool,
        /// Partitions.
        partitions: Vec<PlannedPartition>,
    },
    /// Combine disks.
    Raid {
        /// Level.
        level: RaidLevel,
        /// What combines them.
        backend: RaidBackend,
        /// Disks.
        disks: Vec<String>,
    },
    /// Encrypt partitions with LUKS2.
    Encrypt {
        /// Names of the partitions.
        partitions: Vec<String>,
        /// Ways to unlock them.
        unlock: Vec<UnlockMethod>,
        /// Other encryption settings.
        settings: Value,
    },
    /// Create LVM volumes.
    CreateVolumes {
        /// Names of the partitions to put on volumes.
        partitions: Vec<String>,
    },
    /// Create filesystems.
    Format {
        /// Partitions to format.
        partitions: Vec<PlannedPartition>,
        /// Btrfs subvolumes.
        subvolumes: Value,
    },
    /// Mount the new system.
    Mount,
    /// Install the base system.
    Bootstrap {
        /// Distro.
        distro: DistroName,
        /// Release.
        release: Option<String>,
        /// Mirrors.
        mirrors: Vec<String>,
    },
    /// Add a package repo.
    AddRepo {
        /// ID in the catalog.
        repo: String,
        /// A page about it.
        homepage: String,
    },
    /// Install packages.
    InstallPackages {
        /// Package manager.
        manager: Manager,
        /// Packages.
        packages: Vec<String>,
    },
    /// Remove packages that nothing else needs.
    RemovePackages {
        /// Package manager.
        manager: Manager,
        /// Packages.
        packages: Vec<String>,
    },
    /// Run a vendor's install script.
    RunInstaller {
        /// Address of the script.
        url: String,
        /// The users it runs as, 1 after another. It installs into their home folders.
        users: Vec<String>,
    },
    /// Install programming tools with mise.
    InstallWithMise {
        /// The tools, with their versions. They replace the ones from before.
        tools: Vec<String>,
        /// The users who get them.
        users: Vec<String>,
    },
    /// Install a programming tool the way its own community does.
    InstallTool {
        /// The recipe, with its arguments.
        recipe: String,
        /// The users who get it.
        users: Vec<String>,
    },
    /// Download and install a project's release.
    InstallRelease {
        /// Address of the project.
        url: String,
        /// Version. The latest one when left out.
        version: Option<String>,
    },
    /// Copy a Git repository with settings for users.
    CloneRepository {
        /// Address.
        url: String,
        /// The users who get it.
        users: Vec<String>,
    },
    /// Compile a kernel.
    BuildKernel {
        /// Kernel settings.
        settings: Value,
    },
    /// Apply settings from a config section.
    Configure {
        /// Path of the section.
        section: String,
        /// The section's values.
        settings: Value,
    },
    /// Install the bootloader.
    InstallBootloader {
        /// Bootloader.
        loader: Bootloader,
        /// Firmware type.
        firmware: Firmware,
        /// The rest of the boot settings.
        settings: Value,
    },
    /// Create a user.
    CreateUser {
        /// Name.
        name: String,
        /// Full name.
        full_name: Option<String>,
        /// Terminal shell. The distro's default when left out.
        login_shell: Option<LoginShell>,
        /// Can run commands as root.
        admin: bool,
        /// Where the password comes from. Never the password or its hash.
        password: PasswordSource,
        /// Number of SSH keys that can sign in.
        ssh_keys: usize,
    },
    /// Add a user to groups.
    JoinGroups {
        /// User name.
        user: String,
        /// Groups.
        groups: Vec<String>,
    },
    /// Apply the user's dotfiles.
    ApplyDotfiles {
        /// Repository.
        repo: String,
        /// Branch, tag or commit.
        reference: Option<String>,
        /// How they're applied.
        method: DotfilesMethod,
        /// Folders to apply, for `stow`. All of them when empty.
        packages: Vec<String>,
        /// User who gets them.
        user: String,
    },
    /// Turn services on.
    EnableServices {
        /// Services.
        services: Vec<String>,
    },
    /// Turn services off.
    DisableServices {
        /// Services.
        services: Vec<String>,
    },
    /// Copy a file to the new system.
    CopyFile {
        /// File to copy.
        source: String,
        /// Where to put it.
        destination: String,
        /// User who owns it. `root` when left out.
        owner: Option<String>,
        /// Permissions, such as `0644`. The same as the original when left out.
        mode: Option<String>,
    },
    /// Run a script as root on the new system.
    RunScript {
        /// Script.
        path: String,
    },
    /// Take a snapshot of the system.
    TakeSnapshot,
    /// Install the updates of every package.
    UpdateSystem,
    /// Get everything ready for another release of the distro, without installing any of it.
    PrepareUpgrade {
        /// Distro.
        distro: DistroName,
        /// The new release.
        release: String,
        /// IDs in the catalog of the repos that have to be there for the new release too.
        repos: Vec<String>,
        /// The ones that the config doesn't have anymore. They're turned off if they aren't there.
        dropped_repos: Vec<String>,
    },
    /// Upgrade the system to another release of the distro.
    UpgradeSystem {
        /// Distro.
        distro: DistroName,
        /// The new release.
        release: String,
    },
    /// Wait for a restart, which installs the prepared upgrade.
    Restart,
    /// Remove an upgrade that was prepared for the next restart.
    CancelUpgrade,
    /// Copy the files that start the system, which snapshots don't have.
    BackUpBoot,
    /// Go back to a snapshot.
    RestoreSnapshot {
        /// The change it was taken before.
        change: u32,
    },
    /// Put back the files that a change replaced.
    RestoreFiles {
        /// Their paths.
        paths: Vec<String>,
    },
    /// Remove settings that `tuxsculpt` wrote and that nothing uses anymore.
    RemoveOldSettings,
    /// Record what was installed.
    WriteState,
    /// Unmount the new system.
    Unmount,
}

/// What installs packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Manager {
    /// The distro's own package manager.
    Native,
    /// The Arch User Repository.
    Aur,
    /// Flatpak.
    Flatpak,
    /// Snap.
    Snap,
    /// Homebrew.
    Homebrew,
    /// Nix.
    Nix,
}

/// Where a user's password comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PasswordSource {
    /// The one the user already has.
    Unchanged,
    /// A secret.
    Secret,
    /// A hash in the config.
    Hash,
    /// There's none, so the user can't sign in with a password.
    None,
}

/// A partition in the new layout.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedPartition {
    /// A short name that other steps use.
    pub name: String,
    /// What happens to it.
    pub change: PartitionChange,
    /// The existing partition.
    pub device: Option<String>,
    /// The disk it's on, when it isn't the target.
    pub disk: Option<String>,
    /// Size. The remaining space when left out.
    pub size: Option<String>,
    /// Filesystem.
    pub filesystem: Option<Filesystem>,
    /// Where it appears on the new system.
    pub mount: Option<String>,
    /// Label.
    pub label: Option<String>,
    /// The btrfs subvolume to mount, when it isn't the whole filesystem.
    pub subvolume: Option<String>,
    /// Is encrypted already, so the passphrase only unlocks it.
    pub locked: Option<bool>,
    /// The btrfs subvolumes that stay when the rest is erased.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keeps: Vec<String>,
}

impl PlannedPartition {
    /// Returns whether it's encrypted already and only has to be unlocked.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.locked == Some(true)
    }
}

/// What happens to a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionChange {
    /// It's new.
    Create,
    /// It's used as it is.
    Keep,
    /// It's erased and used.
    Format,
    /// Everything on it is erased, except the subvolumes to keep.
    Clear,
    /// It's deleted.
    Delete,
}
