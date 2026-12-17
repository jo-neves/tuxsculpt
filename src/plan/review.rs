//! What to review before applying a plan: the data it erases, the code it runs, and what it needs.

use serde::Serialize;
use serde_json::Value;
use serde_with::skip_serializing_none;

use super::{
    action::{Manager, PartitionChange},
    layout, packages,
};
use crate::{
    catalog::{Catalog, RepoOwner},
    config::{
        desktop::DotfilesMethod,
        software::{GitSshKey, PackageManager},
        storage::{Disk as DiskConfig, DiskScheme, PartitionAction, RaidDisks, UnlockMethod},
        text::{CatalogId, DevicePath, DiskTarget},
    },
    detect::{Disk, Partition},
    resolve::Resolved,
};

/// The environment variable for a secret is this plus its name.
const SECRET_VARIABLE_PREFIX: &str = "tuxsculpt_";

/// A disk the plan changes, as it is now.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AffectedDisk {
    /// Its path in the config.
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
    /// A dotfiles repository that has, or may have, an install script.
    DotfilesScript,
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
    /// A release from a project's site.
    Download,
    /// A Git repository with settings that contain code.
    Repository,
    /// A package that isn't in the catalog.
    CustomPackage,
}

/// Something to provide before a plan can be applied.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
    let mut paths: Vec<&str> = Vec::new();
    let target = config.target.as_ref().map(DiskTarget::as_str);
    let raid = config.raid.iter().flat_map(|raid| &raid.disks);
    let raid = raid.flat_map(RaidDisks::as_slice).map(DevicePath::as_str);
    let manual = config
        .partitions
        .iter()
        .flatten()
        .filter_map(|partition| partition.disk.as_ref())
        .map(DevicePath::as_str);
    for path in target.into_iter().chain(raid).chain(manual) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let shrinks = resolved
        .config
        .dual_boot
        .as_ref()
        .is_some_and(|dual_boot| dual_boot.linux_size.is_some());
    paths
        .into_iter()
        .filter_map(|path| {
            let disk = hardware.disk(path)?;
            Some(affected_disk(path, disk, config, shrinks))
        })
        .collect()
}

fn affected_disk(path: &str, disk: &Disk, config: &DiskConfig, shrinks: bool) -> AffectedDisk {
    // The other system is on the largest partition.
    let largest = disk
        .partitions
        .iter()
        .max_by_key(|partition| partition.size_bytes);
    let partitions = disk
        .partitions
        .iter()
        .map(|partition| AffectedPartition {
            path: partition.path.clone(),
            size_bytes: partition.size_bytes,
            used_bytes: partition.used_bytes,
            filesystem: partition.filesystem.clone(),
            label: partition.label.clone(),
            fate: match config.scheme {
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
        path: path.to_owned(),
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
    if resolved.is_image() {
        return false;
    }
    let Some(config) = &resolved.config.disk else {
        return false;
    };
    let risky_partition = disks
        .iter()
        .flat_map(|disk| &disk.partitions)
        .any(|partition| partition.fate != PartitionFate::Keep);
    if risky_partition {
        return true;
    }
    if config.scheme == Some(DiskScheme::Manual) {
        // Covers partitions on disks that weren't found.
        return layout::partitions(resolved, config)
            .iter()
            .any(|partition| {
                matches!(
                    partition.change,
                    PartitionChange::Format | PartitionChange::Delete
                )
            });
    }
    let Some(hardware) = &resolved.hardware else {
        let dual_boot = resolved.config.dual_boot.as_ref();
        return config.scheme != Some(DiskScheme::DualBoot)
            || dual_boot.is_some_and(|dual_boot| dual_boot.linux_size.is_some());
    };
    let expected = config
        .raid
        .as_ref()
        .and_then(|raid| raid.disks.as_ref())
        .map_or(1, |disks| disks.as_slice().len());
    let has_whole_disk_filesystem = disks
        .iter()
        .filter_map(|disk| hardware.disk(&disk.path))
        .any(|disk| disk.filesystem.is_some());
    disks.len() < expected || has_whole_disk_filesystem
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
        && matches!(
            dotfiles.method,
            Some(DotfilesMethod::Script | DotfilesMethod::Auto)
        )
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
    for patch in kernel
        .iter()
        .flat_map(|kernel| kernel.patches.iter().flatten())
    {
        add(CodeKind::KernelPatch, patch, ROOT, "kernel.patches");
    }

    let groups = packages::groups(resolved);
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
    for repo in repos {
        add(
            CodeKind::ThirdPartyRepo,
            repo,
            ROOT,
            "package_management.third_party_repos",
        );
    }
    for group in groups.values() {
        let by_manager = |manager| group.packages.get(&manager).into_iter().flatten();
        for package in by_manager(Manager::Aur) {
            add(CodeKind::AurPackage, package, ROOT, "apps");
        }
        for package in by_manager(Manager::Npm) {
            add(CodeKind::NpmPackage, package, ROOT, "apps");
        }
        for (kind, urls) in [
            (CodeKind::InstallScript, &group.installers),
            (CodeKind::Download, &group.releases),
            (CodeKind::Repository, &group.repositories),
        ] {
            for url in urls {
                add(kind, url, ROOT, "apps");
            }
        }
    }
    let custom = config.apps.as_ref().and_then(|apps| apps.custom.as_ref());
    for (manager, names) in custom.into_iter().flatten() {
        // These are already listed as AUR packages.
        if *manager == PackageManager::Aur {
            continue;
        }
        for name in names {
            add(CodeKind::CustomPackage, name.as_str(), ROOT, "apps.custom");
        }
    }
    found
}

/// Lists the confirmations and secrets the plan needs.
pub(super) fn needs(resolved: &Resolved, erases_data: bool, code: &[RunsCode]) -> Vec<Need> {
    let mut needs = Vec::new();
    if erases_data {
        needs.push(confirmation(
            "disk",
            "It changes disks that hold data, or may hold data. Erased data can't be recovered.",
            "--i-understand-data-risk",
        ));
    }
    let script = code.iter().find(|code| {
        code.kind == CodeKind::Script
            || (code.kind == CodeKind::DotfilesScript && runs_dotfiles_script(resolved))
    });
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

fn runs_dotfiles_script(resolved: &Resolved) -> bool {
    resolved
        .config
        .dotfiles
        .as_ref()
        .is_some_and(|dotfiles| dotfiles.method == Some(DotfilesMethod::Script))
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
                    provide_with: Some(format!("{SECRET_VARIABLE_PREFIX}{name}")),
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

fn confirmation(path: &str, reason: &str, flag: &str) -> Need {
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
