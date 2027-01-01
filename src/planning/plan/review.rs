//! What to review before applying a plan: the data it erases, the code it runs, and what it needs.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

use super::{
    action::{Manager, PartitionChange, Phase},
    layout,
    packages::{self, Group},
};
use crate::{
    catalog::{Catalog, RepoOwner, Source},
    config::{
        Config,
        desktop::DotfilesMethod,
        security::Account,
        software::{GitSshKey, PackageManager},
        storage::{Disk as DiskConfig, DiskScheme, PartitionAction, UnlockMethod},
        system::Kernel,
        text::{CatalogId, SecretRef},
    },
    detect::{Disk, KeptFolder, Partition},
    resolve::Resolved,
};

/// A disk the plan changes, as it is now.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AffectedDisk {
    /// Its path in the config, or its stable name when the config only names a partition on it.
    pub path: String,
    /// Model.
    pub model: Option<String>,
    /// Serial number.
    pub serial: Option<String>,
    /// Size.
    pub size_bytes: u64,
    /// The filesystem on the disk itself, when it has no partitions.
    pub filesystem: Option<String>,
    /// What's on it.
    pub partitions: Vec<AffectedPartition>,
}

/// A partition on a disk the plan changes, as it is now.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AffectedPartition {
    /// Its path.
    pub path: String,
    /// Size.
    pub size_bytes: u64,
    /// Space in use, when known.
    pub used_bytes: Option<u64>,
    /// Filesystem.
    pub filesystem: Option<String>,
    /// Label.
    pub label: Option<String>,
    /// What happens to it.
    pub fate: PartitionFate,
    /// The folders on it that stay. When it's erased, the rest is lost.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keeps: Vec<String>,
}

/// What happens to an existing partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PartitionFate {
    /// Its data is lost.
    Erase,
    /// Nothing.
    Keep,
    /// It gets smaller and keeps its data.
    Shrink,
}

/// Code from outside the distro.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunsCode {
    /// What it is.
    pub kind: CodeKind,
    /// Where it comes from: a file, an address, a package or a repo.
    pub source: String,
    /// The user it runs as.
    pub user: String,
    /// The config field that adds it.
    pub path: String,
}

/// A kind of code from outside the distro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodeKind {
    /// A script in `post_install`.
    Script,
    /// A dotfiles repository that has, or may have, scripts.
    DotfilesScript,
    /// Kernel source code that isn't from kernel.org.
    KernelSource,
    /// A patch for a kernel compiled from source.
    KernelPatch,
    /// A package repo the distro doesn't run.
    ThirdPartyRepo,
    /// A package from the Arch User Repository.
    AurPackage,
    /// A vendor's install script.
    InstallScript,
    /// A package from npm.
    NpmPackage,
    /// A programming tool that mise or the language's own tool downloads.
    Tool,
    /// A release from a project's site.
    Download,
    /// A Git repository with settings that contain code.
    Repository,
    /// A package that isn't in the catalog.
    CustomPackage,
}

/// Something to provide before a plan can be applied.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    /// What it is.
    pub kind: NeedKind,
    /// The config field it's for.
    pub path: Option<String>,
    /// Why it's needed.
    pub reason: String,
    /// The flag or environment variable that provides it. Without one, name a secret in the config.
    pub provide_with: Option<String>,
}

/// A kind of [`Need`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NeedKind {
    /// Agreement to something risky.
    Confirmation,
    /// A password or key.
    Secret,
}

/// Returns the disks the plan changes. They're only known on the computer being installed.
pub(super) fn affected_disks(resolved: &Resolved) -> Vec<AffectedDisk> {
    let (Some(hardware), Some(config)) = (&resolved.hardware, &resolved.config.disk) else {
        return Vec::new();
    };
    let shrinks = resolved.space_from_other_system().is_some();
    layout::changed_disks(resolved, config)
        .into_iter()
        .filter_map(|path| {
            let disk = hardware.disk(&path)?;
            Some(affected_disk(path, disk, resolved, config, shrinks))
        })
        .collect()
}

fn affected_disk(
    path: String,
    disk: &Disk,
    resolved: &Resolved,
    config: &DiskConfig,
    shrinks: bool,
) -> AffectedDisk {
    let kept = layout::kept_folders(resolved, config);
    let kept_on = |partition: &Partition| -> Vec<&KeptFolder> {
        let kept = kept.iter().copied();
        kept.filter(|folder| partition.is_at(&folder.device))
            .collect()
    };
    // The other system is on the largest partition.
    let largest = disk.largest_partition();
    // Anything on an erased partition is lost with it, so only volumes named in the config count.
    let volumes = disk.volumes.iter().filter(|volume| {
        config.scheme == Some(DiskScheme::Manual)
            && manual_fate(volume, config) == PartitionFate::Erase
    });
    let partitions = disk
        .partitions
        .iter()
        .chain(volumes)
        .map(|partition| AffectedPartition {
            path: partition.path.clone(),
            size_bytes: partition.size_bytes,
            used_bytes: partition.used_bytes,
            filesystem: partition.filesystem.clone(),
            label: partition.label.clone(),
            keeps: kept_on(partition)
                .iter()
                .map(|folder| folder.path.clone())
                .collect(),
            fate: match config.scheme {
                _ if kept_on(partition).iter().any(|folder| !folder.with_system) => {
                    PartitionFate::Keep
                }
                Some(DiskScheme::Manual) => manual_fate(partition, config),
                Some(DiskScheme::DualBoot) if shrinks && largest == Some(partition) => {
                    PartitionFate::Shrink
                }
                Some(DiskScheme::DualBoot) => PartitionFate::Keep,
                Some(DiskScheme::Auto) | None => PartitionFate::Erase,
            },
        })
        .collect();
    AffectedDisk {
        path,
        model: disk.model.clone(),
        serial: disk.serial.clone(),
        size_bytes: disk.size_bytes,
        filesystem: disk.filesystem.clone(),
        partitions,
    }
}

fn manual_fate(partition: &Partition, config: &DiskConfig) -> PartitionFate {
    let is_erased = config.partitions.iter().flatten().any(|marked| {
        matches!(
            marked.action,
            PartitionAction::Format | PartitionAction::Delete
        ) && marked
            .device
            .as_ref()
            .is_some_and(|device| partition.is_at(device.as_str()))
    });
    if is_erased {
        PartitionFate::Erase
    } else {
        PartitionFate::Keep
    }
}

/// Returns whether existing data is at risk. Disks that aren't known may hold data.
pub(super) fn erases_data(resolved: &Resolved, disks: &[AffectedDisk]) -> bool {
    let Some(config) = &resolved.config.disk else {
        return false;
    };
    if resolved.is_image() {
        let path = config.image.as_ref().and_then(|image| image.path.as_ref());
        return path.is_some_and(|path| Path::new(path).exists());
    }
    let risky_partition = disks
        .iter()
        .flat_map(|disk| &disk.partitions)
        .any(|partition| partition.fate != PartitionFate::Keep);
    if risky_partition {
        return true;
    }
    let has_whole_disk_filesystem = disks.iter().any(|disk| disk.filesystem.is_some());
    if config.edits_partitions() {
        // A new partition table replaces a filesystem on the disk itself. The rest covers disks that
        // weren't found, and partitions on them.
        return has_whole_disk_filesystem
            || may_replace_filesystem(resolved, config)
            || layout::partitions(resolved, config)
                .iter()
                .any(|partition| {
                    matches!(
                        partition.change,
                        PartitionChange::Format | PartitionChange::Delete | PartitionChange::Clear
                    )
                });
    }
    if resolved.hardware.is_none() {
        return config.scheme != Some(DiskScheme::DualBoot)
            || resolved.space_from_other_system().is_some();
    }
    let expected = config
        .raid
        .as_ref()
        .and_then(|raid| raid.disks.as_ref())
        .map_or(1, |disks| disks.as_slice().len());
    disks.len() < expected || has_whole_disk_filesystem
}

/// Returns whether a manual layout adds partitions to a disk that wasn't found and may have a
/// filesystem of its own. A disk with partitions doesn't have one.
fn may_replace_filesystem(resolved: &Resolved, config: &DiskConfig) -> bool {
    let devices = || {
        let partitions = config.partitions.iter().flatten();
        partitions.filter_map(|partition| partition.device.as_ref())
    };
    layout::changed_disks(resolved, config).iter().any(|disk| {
        let hardware = resolved.hardware.as_ref();
        let is_known = hardware.is_some_and(|hardware| hardware.disk(disk).is_some());
        !is_known && !devices().any(|device| is_partition_of(device.as_str(), disk))
    })
}

/// Returns whether a partition is on a disk, by their names: `/dev/sda1`, `/dev/nvme0n1p1` or
/// `/dev/disk/by-id/…-part1`.
fn is_partition_of(partition: &str, disk: &str) -> bool {
    partition.strip_prefix(disk).is_some_and(|end| {
        let number = end
            .strip_prefix("-part")
            .or_else(|| end.strip_prefix('p'))
            .unwrap_or(end);
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Lists the code from outside the distro that a config runs or installs.
pub(super) fn runs_code(resolved: &Resolved) -> Vec<RunsCode> {
    const ROOT: &str = "root";
    let config = &resolved.config;
    let mut found = Vec::new();
    let mut add = |kind, source: &str, user: &str, path: &str| {
        found.push(RunsCode {
            kind,
            source: source.to_owned(),
            user: user.to_owned(),
            path: path.to_owned(),
        });
    };

    let post_install = config.post_install.as_ref();
    for script in post_install
        .iter()
        .flat_map(|section| section.scripts.iter().flatten())
    {
        add(CodeKind::Script, script, ROOT, "post_install.scripts");
    }
    if let Some(dotfiles) = &config.dotfiles
        && let Some(repo) = &dotfiles.repo
        && dotfiles.method.is_some_and(may_run_scripts)
    {
        let user = dotfiles.user.as_ref().map_or(ROOT, |user| user.as_str());
        add(
            CodeKind::DotfilesScript,
            repo.as_str(),
            user,
            "dotfiles.repo",
        );
    }
    let kernel = config.kernel.as_ref();
    if let Some(repository) = kernel.and_then(Kernel::repository) {
        add(CodeKind::KernelSource, repository, ROOT, "kernel.from");
    }
    for patch in kernel
        .iter()
        .flat_map(|kernel| kernel.patches.iter().flatten())
    {
        add(CodeKind::KernelPatch, patch, ROOT, "kernel.patches");
    }

    let admin = accounts(config).iter().find(|one| one.admin == Some(true));
    let homebrew_user = admin.map_or(ROOT, |account| account.name.as_str());
    let groups = packages::groups(resolved);
    for repo in third_party_repos(config, &groups) {
        add(
            CodeKind::ThirdPartyRepo,
            repo,
            ROOT,
            "package_management.third_party_repos",
        );
    }
    for (phase, group) in &groups {
        let path = if *phase == Phase::Bootloader {
            "boot.loader"
        } else {
            "apps"
        };
        let by_manager = |manager| group.packages.get(&manager).into_iter().flatten();
        for package in by_manager(Manager::Aur) {
            add(CodeKind::AurPackage, package, ROOT, path);
        }
        if let Some(url) = &group.homebrew {
            add(CodeKind::InstallScript, url, homebrew_user, path);
        }
        for url in &group.repositories {
            add(CodeKind::Repository, url, ROOT, path);
        }
        for release in &group.releases {
            add(CodeKind::Download, &release.url, ROOT, path);
        }
    }
    for (kind, source, field) in for_users(resolved) {
        for account in accounts(config) {
            add(kind, &source, account.name.as_str(), &field);
        }
    }
    for account in home_manager_users(config) {
        add(
            CodeKind::Repository,
            "https://github.com/nix-community/home-manager",
            account.name.as_str(),
            "config_management.nix.home_manager",
        );
    }
    let custom = config.apps.as_ref().and_then(|apps| apps.custom.as_ref());
    for (manager, names) in custom.into_iter().flatten() {
        // These are already listed as AUR packages.
        if *manager == PackageManager::Aur {
            continue;
        }
        let user = match manager {
            PackageManager::Homebrew => homebrew_user,
            _ => ROOT,
        };
        for name in names {
            add(CodeKind::CustomPackage, name.as_str(), user, "apps.custom");
        }
    }
    found
}

/// Returns the accounts that Home Manager is set up for.
fn home_manager_users(config: &Config) -> &[Account] {
    let tools = config.config_management.as_ref();
    let nix = tools.and_then(|tools| tools.nix.as_ref());
    if nix.is_none_or(|nix| nix.home_manager != Some(true)) {
        return &[];
    }
    accounts(config)
}

fn accounts(config: &Config) -> &[Account] {
    let users = config.users.as_ref();
    users
        .and_then(|users| users.accounts.as_deref())
        .unwrap_or_default()
}

/// Returns what's installed with the permissions of each user, and the option that asks for it.
fn for_users(resolved: &Resolved) -> Vec<(CodeKind, String, String)> {
    let mut found: Vec<(CodeKind, String, String)> = Vec::new();
    for selection in &resolved.selections {
        for source in packages::sources(resolved, selection) {
            let (kind, name) = match source {
                Source::Script(url) => (CodeKind::InstallScript, url),
                Source::Npm(package) => (CodeKind::NpmPackage, package),
                Source::Mise(tool) => (CodeKind::Tool, format!("mise {tool}")),
                Source::Recipe(recipe) => (CodeKind::Tool, recipe),
                _ => continue,
            };
            if !found.iter().any(|(_, other, _)| *other == name) {
                found.push((kind, name, selection.field.clone()));
            }
        }
    }
    found
}

/// Returns the repos the distro doesn't run: the ones that packages come from, and the ones the config
/// allows.
fn third_party_repos<'a>(config: &'a Config, groups: &'a BTreeMap<Phase, Group>) -> Vec<&'a str> {
    let allowed = config
        .package_management
        .as_ref()
        .and_then(|packages| packages.third_party_repos.as_ref());
    let mut repos: Vec<&str> = allowed
        .into_iter()
        .flatten()
        .map(CatalogId::as_str)
        .chain(
            groups
                .values()
                .flat_map(|group| group.repos.keys().map(String::as_str)),
        )
        .filter(|id| {
            Catalog::get()
                .repo(id)
                .is_some_and(|repo| repo.owner != RepoOwner::Official)
        })
        .collect();
    repos.sort_unstable();
    repos.dedup();
    repos
}

/// Lists the confirmations and secrets the plan needs.
pub(super) fn needs(resolved: &Resolved, erases_data: bool, code: &[RunsCode]) -> Vec<Need> {
    let mut needs = Vec::new();
    if erases_data {
        let (path, reason) = if resolved.is_image() {
            (
                "disk.image.path",
                "It replaces a disk image that already exists. Its data can't be recovered.",
            )
        } else {
            (
                "disk",
                "It changes disks that hold data, or may hold data. Erased data can't be recovered.",
            )
        };
        needs.push(confirmation(path, reason, "--i-understand-data-risk"));
    }
    let script = code
        .iter()
        .find(|code| matches!(code.kind, CodeKind::Script | CodeKind::DotfilesScript));
    if let Some(script) = script {
        needs.push(confirmation(
            &script.path,
            "It runs scripts. Read them first.",
            "--allow-scripts",
        ));
    }

    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_value(&resolved.config).expect("a config converts to JSON");
    named_secrets(&json, "", &mut needs);

    if let Some(encryption) = &resolved.config.encryption {
        let uses_passphrase = encryption
            .unlock
            .as_ref()
            .is_none_or(|methods| methods.contains(&UnlockMethod::Passphrase));
        if encryption.luks == Some(true) && uses_passphrase && encryption.passphrase.is_none() {
            needs.push(unnamed_secret(
                "encryption.passphrase",
                "The disk needs a passphrase.",
            ));
        }
    }
    let git = resolved
        .config
        .apps
        .as_ref()
        .and_then(|apps| apps.git.as_ref());
    let needs_passphrase = git.is_some_and(|git| {
        git.ssh_key == Some(GitSshKey::Generate) && git.ssh_key_passphrase.is_none()
    });
    if needs_passphrase {
        needs.push(unnamed_secret(
            "apps.git.ssh_key_passphrase",
            "The new SSH key needs a passphrase, or \"none\".",
        ));
    }
    needs
}

/// Returns whether applying dotfiles this way can run scripts from their repository. chezmoi and
/// yadm run them by themselves, and `auto` may choose any method.
fn may_run_scripts(method: DotfilesMethod) -> bool {
    match method {
        DotfilesMethod::Auto
        | DotfilesMethod::Chezmoi
        | DotfilesMethod::Script
        | DotfilesMethod::Yadm => true,
        DotfilesMethod::Bare | DotfilesMethod::Copy | DotfilesMethod::Stow => false,
    }
}

/// Finds every `{ "secret": "<name>" }` in a config.
fn named_secrets(value: &Value, path: &str, needs: &mut Vec<Need>) {
    match value {
        Value::Object(fields) => {
            if let Some(Value::String(name)) = fields.get("secret") {
                needs.push(Need {
                    kind: NeedKind::Secret,
                    path: Some(path.to_owned()),
                    reason: format!("The config uses the secret \"{name}\"."),
                    provide_with: Some(format!("{}{name}", SecretRef::VARIABLE_PREFIX)),
                });
                return;
            }
            for (name, value) in fields {
                let path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                named_secrets(value, &path, needs);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                named_secrets(item, &format!("{path}[{index}]"), needs);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

pub(super) fn confirmation(path: &str, reason: &str, flag: &str) -> Need {
    Need {
        kind: NeedKind::Confirmation,
        path: Some(path.to_owned()),
        reason: reason.to_owned(),
        provide_with: Some(flag.to_owned()),
    }
}

fn unnamed_secret(path: &str, reason: &str) -> Need {
    Need {
        kind: NeedKind::Secret,
        path: Some(path.to_owned()),
        reason: reason.to_owned(),
        provide_with: None,
    }
}
