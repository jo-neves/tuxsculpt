//! Builds the steps, phase by phase.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{
    Step,
    action::{Action, Manager, PartitionChange, PasswordSource, Phase, PlannedPartition},
    layout,
    packages::{self, Group, Release},
};
use crate::{
    catalog::Catalog,
    config::{
        desktop::DotfilesMethod,
        security::{Account, AmnesicSwap},
        storage::{
            Disk, DiskScheme, Filesystem, ImageFormat, PartitionTable, SwapKind, UnlockMethod,
        },
        system::DistroName,
        text::AbsolutePath,
    },
    resolve::{DEFAULT_NETWORK, Resolved},
    text::count,
};

/// The settings for Git, which get a step of their own.
const GIT_SECTION: &str = "apps.git";
/// What apps need besides their packages, which gets a step of its own.
const APPS_SECTION: &str = "apps.catalog";
/// Sections that only need their settings written, with the phase they belong to.
const SECTIONS: [(&str, Phase, &str); 16] = [
    (
        "locale",
        Phase::Configure,
        "Set the language, time zone, and keyboard",
    ),
    ("network", Phase::Configure, "Set up the network"),
    ("dual_boot", Phase::Configure, "Set up dual-boot"),
    ("apple", Phase::Configure, "Set up Apple hardware"),
    ("hardware", Phase::Packages, "Set up devices"),
    ("graphics", Phase::Packages, "Set up graphics"),
    ("audio", Phase::Packages, "Set up sound"),
    ("printing", Phase::Packages, "Set up printing"),
    ("security", Phase::Packages, "Set up security"),
    ("privacy", Phase::Packages, "Set up privacy"),
    ("snapshots", Phase::Packages, "Set up snapshots"),
    ("desktop", Phase::Desktop, "Set up the desktop"),
    (
        "locale.input_method",
        Phase::Desktop,
        "Set up the input method",
    ),
    ("shell", Phase::Desktop, "Set up the shell"),
    ("fonts", Phase::Desktop, "Set up fonts"),
    ("themes", Phase::Desktop, "Apply the theme"),
];

/// Returns what a recipe installs, for people: "ruff with uv", or the recipe's own name.
fn tool_name(recipe: &str) -> String {
    let (kind, rest) = recipe.split_once(' ').unwrap_or((recipe, ""));
    let with = match kind {
        "composer" => "Composer",
        "coursier" => "Coursier",
        "dotnet-tool" => ".NET",
        "gem" => "RubyGems",
        "ghcup" => "GHCup",
        "go-tool" => "Go",
        "npm" => "npm",
        "opam" => "opam",
        "rust-component" => "rustup",
        "sdkman" => "SDKMAN!",
        "uv-tool" => "uv",
        "uv-python" => return format!("Python {rest}").trim_end().to_owned() + " with uv",
        _ => return recipe.to_owned(),
    };
    format!("{} with {with}", rest.replace(" --version", ""))
}

pub(super) fn steps(resolved: &Resolved, erases_data: bool) -> Vec<Step> {
    let mut builder = Builder {
        resolved,
        // A config only holds text, numbers, lists and maps with text keys, which always convert.
        json: serde_json::to_value(&resolved.config).expect("a config converts to JSON"),
        groups: packages::groups(resolved),
        steps: Vec::new(),
    };
    builder.add(
        Phase::Preflight,
        "preflight.check",
        "Check the computer, the tools, and the network",
        Action::Check,
    );
    if let Some(disk) = &resolved.config.disk {
        builder.storage(disk, erases_data);
    }
    builder.base_system();
    if !resolved.is_apple_silicon() {
        builder.bootloader();
    }
    builder.apps();
    builder.desktop();
    builder.groups();
    builder.services();
    builder.config_management();
    builder.post_install();
    builder.finish();
    builder.steps
}

struct Builder<'a> {
    resolved: &'a Resolved,
    json: Value,
    groups: BTreeMap<Phase, Group>,
    steps: Vec<Step>,
}

impl Builder<'_> {
    fn add(&mut self, phase: Phase, id: &str, description: &str, action: Action) {
        self.steps.push(Step {
            id: id.to_owned(),
            phase,
            description: description.to_owned(),
            destroys_data: false,
            action,
        });
    }

    /// Returns the config's values at `path`, such as `apps.git`.
    fn settings(&self, path: &str) -> Value {
        let pointer = format!("/{}", path.replace('.', "/"));
        self.json.pointer(&pointer).cloned().unwrap_or_default()
    }

    /// Adds steps for the sections of a phase that the config sets.
    fn sections(&mut self, phase: Phase) {
        for (section, section_phase, description) in SECTIONS {
            let settings = self.settings(section);
            let is_empty = settings.as_object().is_none_or(serde_json::Map::is_empty);
            if section_phase == phase && !is_empty {
                self.configure(phase, section, description);
            }
        }
    }

    fn configure(&mut self, phase: Phase, section: &str, description: &str) {
        let action = Action::Configure {
            section: section.to_owned(),
            settings: self.settings(section),
        };
        self.add(phase, &format!("configure.{section}"), description, action);
    }

    fn storage(&mut self, disk: &Disk, erases_data: bool) {
        let resolved = self.resolved;
        let partitions = layout::partitions(resolved, disk);
        let target = disk
            .target
            .as_ref()
            .map_or_default(|target| target.as_str().to_owned());
        let is_image = resolved.is_image();
        let disks = match layout::changed_disks(resolved, disk) {
            disks if disks.is_empty() => vec![target.clone()],
            disks => disks,
        };
        if let Some(image) = disk.image.as_ref().filter(|_| is_image) {
            let path = image.path.clone().unwrap_or_default();
            let size = image.size.clone().map_or_default(String::from);
            self.add(
                Phase::Partition,
                "image.create",
                &format!("Create a {size} disk image"),
                Action::CreateImage { path, size },
            );
            if erases_data {
                self.mark_destructive();
            }
        }
        let free = resolved
            .space_from_other_system()
            .cloned()
            .map(String::from);
        if let Some(free) = free.filter(|_| disk.scheme == Some(DiskScheme::DualBoot)) {
            self.add(
                Phase::Partition,
                "disk.shrink",
                &format!("Shrink the other system to free {free}"),
                Action::Shrink { disk: target, free },
            );
            self.mark_destructive();
        }
        let erase_disk = matches!(disk.scheme, Some(DiskScheme::Auto) | None)
            && !disk.edits_partitions()
            && !is_image;
        let place = if is_image {
            "the disk image".to_owned()
        } else {
            disks.join(" and ")
        };
        let changes = partitions
            .iter()
            .filter(|partition| partition.change != PartitionChange::Keep)
            .count();
        let description = if erase_disk && erases_data {
            format!("Erase {place} and create {}", count(changes, "partition"))
        } else if disk.edits_partitions() {
            format!("Change {} on {place}", count(changes, "partition"))
        } else {
            format!("Create {} on {place}", count(changes, "partition"))
        };
        self.add(
            Phase::Partition,
            "disk.partition",
            &description,
            Action::Partition {
                disks: disks.clone(),
                table: disk.table.unwrap_or(PartitionTable::Gpt),
                erase_disk,
                partitions: partitions.clone(),
            },
        );
        if erases_data && !is_image && disk.scheme != Some(DiskScheme::DualBoot) {
            self.mark_destructive();
        }
        self.volumes(disk, &partitions, disks);
        self.filesystems(disk, &partitions, erases_data);
    }

    /// Adds RAID over `disks`, encryption and LVM.
    fn volumes(&mut self, disk: &Disk, partitions: &[PlannedPartition], disks: Vec<String>) {
        if let Some(raid) = &disk.raid
            && let (Some(level), Some(backend)) = (raid.level, raid.backend)
        {
            self.add(
                Phase::Partition,
                "disk.raid",
                &format!("Combine {}", count(disks.len(), "disk")),
                Action::Raid {
                    level,
                    backend,
                    disks,
                },
            );
        }
        let encryption = self.resolved.config.encryption.as_ref();
        let encrypts_swap =
            encryption.is_none_or(|encryption| encryption.encrypted_swap != Some(false));
        let encrypts_boot =
            encryption.is_some_and(|encryption| encryption.encrypted_boot == Some(true));
        let protected: Vec<String> = partitions
            .iter()
            .filter(|partition| holds_private_data(partition, encrypts_swap, encrypts_boot))
            .map(|partition| partition.name.clone())
            .collect();
        if layout::is_encrypted(encryption) {
            let unlock = encryption
                .and_then(|encryption| encryption.unlock.clone())
                .unwrap_or_else(|| vec![UnlockMethod::Passphrase]);
            let unlocked = partitions.iter().filter(|partition| partition.is_locked());
            let description = if protected.is_empty() {
                format!("Unlock {}", count(unlocked.count(), "encrypted partition"))
            } else {
                format!("Encrypt {}", count(protected.len(), "partition"))
            };
            let action = Action::Encrypt {
                partitions: protected,
                unlock,
                settings: self.settings("encryption"),
            };
            self.add(Phase::Encrypt, "disk.encrypt", &description, action);
        } else if self.forgets_swap() {
            // Its key is made up on each start, so nothing unlocks it.
            let action = Action::Encrypt {
                partitions: vec!["swap".to_owned()],
                unlock: Vec::new(),
                settings: self.settings("privacy.amnesic"),
            };
            let description = "Encrypt swap with a new key on each start";
            self.add(Phase::Encrypt, "disk.encrypt", description, action);
        }
        if disk.lvm == Some(true) {
            let swap = layout::swap_size(self.resolved, disk);
            self.add(
                Phase::Encrypt,
                "disk.volumes",
                "Create LVM volumes",
                Action::CreateVolumes { swap },
            );
        }
    }

    /// Returns whether swap can't be read after a restart, even when the disk isn't encrypted.
    fn forgets_swap(&self) -> bool {
        let privacy = self.resolved.config.privacy.as_ref();
        let amnesic = privacy.and_then(|privacy| privacy.amnesic.as_ref());
        amnesic.is_some_and(|amnesic| amnesic.swap == Some(AmnesicSwap::RandomKey))
    }

    fn filesystems(&mut self, disk: &Disk, partitions: &[PlannedPartition], erases_data: bool) {
        let formatted: Vec<_> = partitions
            .iter()
            .filter(|partition| {
                matches!(
                    partition.change,
                    PartitionChange::Create | PartitionChange::Format | PartitionChange::Clear
                ) && (partition.filesystem.is_some() || partition.name == "swap")
            })
            .cloned()
            .collect();
        let formats_existing = formatted
            .iter()
            .any(|partition| partition.change != PartitionChange::Create);
        let mut description = format!("Format {}", count(formatted.len(), "partition"));
        let keeps = formatted
            .iter()
            .any(|partition| !partition.keeps.is_empty());
        if keeps {
            let folders: Vec<_> = disk.kept().iter().map(AbsolutePath::as_str).collect();
            description = format!("Erase the old system except {}", folders.join(" and "));
        }
        let subvolumes = layout::subvolumes(self.resolved, disk);
        let action = Action::Format {
            partitions: formatted,
            // They only hold text, which always converts.
            subvolumes: serde_json::to_value((!subvolumes.is_empty()).then_some(subvolumes))
                .expect("subvolumes convert to JSON"),
        };
        self.add(Phase::Format, "disk.format", &description, action);
        if formats_existing && erases_data {
            self.mark_destructive();
        }
        self.add(
            Phase::Mount,
            "disk.mount",
            "Mount the new system",
            Action::Mount,
        );
    }

    fn mark_destructive(&mut self) {
        if let Some(step) = self.steps.last_mut() {
            step.destroys_data = true;
        }
    }

    fn base_system(&mut self) {
        let resolved = self.resolved;
        let target = &resolved.target;
        let release = (!target.release.is_empty()).then(|| target.release.clone());
        let name = release.as_ref().map_or_else(
            || target.distro.to_string(),
            |release| format!("{} {release}", target.distro),
        );
        let mirrors = resolved
            .config
            .distro
            .as_ref()
            .and_then(|distro| distro.mirrors.as_ref());
        self.add(
            Phase::Bootstrap,
            "system.bootstrap",
            &format!("Install the {name} base system"),
            Action::Bootstrap {
                distro: target.distro,
                release,
                mirrors: mirrors
                    .into_iter()
                    .flatten()
                    .map(|mirror| mirror.as_str().to_owned())
                    .collect(),
            },
        );
        // These decide where packages come from, so they're first. Other settings come after the
        // packages, which would otherwise replace them or refuse to install.
        if resolved.config.package_management.is_some() {
            self.configure(
                Phase::Configure,
                "package_management",
                "Set up the package managers",
            );
        }
        if target.distro == DistroName::Gentoo {
            self.portage();
        }
        self.repos();
        self.packages(Phase::Configure, "system");
        self.sections(Phase::Configure);
        if resolved.has(DEFAULT_NETWORK) && target.distro == DistroName::Alpine {
            // On its own, because someone may set a fixed address in its file, which a new name for
            // the computer shouldn't replace. The others need no settings.
            let description = "Set up the wired connection";
            self.configure(Phase::Configure, DEFAULT_NETWORK, description);
        }
        let swap = resolved
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.swap.as_ref())
            .and_then(|swap| swap.kind);
        if matches!(swap, Some(SwapKind::File | SwapKind::Zram)) {
            self.configure(Phase::Configure, "disk.swap", "Set up swap");
        }
        if let Some(kernel) = resolved.compiled_kernel() {
            let version = kernel.version.as_deref().unwrap_or_default();
            let description = format!("Compile Linux {version}");
            let action = Action::BuildKernel {
                settings: self.settings("kernel"),
            };
            self.add(Phase::Configure, "kernel.build", &description, action);
        }
    }

    /// Adds the step for Gentoo's package manager. Unlike other settings, there's always something to
    /// set up.
    fn portage(&mut self) {
        let mut settings = self.settings("gentoo");
        if !settings.is_object() {
            settings = Value::Object(serde_json::Map::new());
        }
        settings["profile"] = self.resolved.gentoo_profile().into();
        let action = Action::Configure {
            section: "gentoo".to_owned(),
            settings,
        };
        let description = "Set up Portage and update the base system";
        self.add(Phase::Configure, "configure.gentoo", description, action);
    }

    /// Adds every repo the packages come from, and the ones the config allows, because custom
    /// packages may come from those.
    fn repos(&mut self) {
        let allowed = self
            .resolved
            .config
            .package_management
            .as_ref()
            .and_then(|packages| packages.third_party_repos.as_ref());
        let ids: BTreeSet<String> = self
            .groups
            .values()
            .flat_map(|group| group.repos.keys().cloned())
            .chain(allowed.into_iter().flatten().cloned().map(String::from))
            .collect();
        for id in ids {
            let Some(repo) = Catalog::get().repo(&id) else {
                continue;
            };
            self.add(
                Phase::Configure,
                &format!("repo.{id}"),
                &format!("Add the {} repo", repo.name),
                Action::AddRepo {
                    repo: id,
                    homepage: repo.homepage.clone(),
                },
            );
        }
    }

    /// Adds the step that installs one manager's packages. `prefix` starts its ID.
    fn install(&mut self, phase: Phase, prefix: &str, manager: Manager, packages: Vec<String>) {
        let (id, from) = match manager {
            Manager::Native if phase == Phase::Packages => ("native", ""),
            Manager::Native => ("packages", ""),
            Manager::Aur => ("aur", " from the Arch User Repository"),
            Manager::Flatpak => ("flatpak", " from Flathub"),
            Manager::Snap => ("snap", " from the Snap Store"),
            Manager::Homebrew => ("homebrew", " with Homebrew"),
            Manager::Nix => ("nix", " with Nix"),
        };
        let description = format!("Install {}{from}", count(packages.len(), "package"));
        self.add(
            phase,
            &format!("{prefix}.{id}"),
            &description,
            Action::InstallPackages { manager, packages },
        );
    }
    /// Returns the names of the users in the config.
    fn users(&self) -> Vec<String> {
        let users = self.resolved.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        let names = accounts.into_iter().flatten();
        names
            .map(|account| account.name.as_str().to_owned())
            .collect()
    }

    /// Installs what goes into the users' home folders. The scripts come first, because they bring
    /// tools such as uv, and npm last, because Node.js may come from mise.
    fn for_users(
        &mut self,
        phase: Phase,
        prefix: &str,
        users: &[String],
        (installers, mise, recipes, npm): (Vec<String>, Vec<String>, Vec<String>, Vec<String>),
    ) {
        if users.is_empty() {
            return;
        }
        for (index, url) in installers.into_iter().enumerate() {
            self.add(
                phase,
                &format!("{prefix}.installer.{}", index + 1),
                &format!("Run the installer from {url}"),
                Action::RunInstaller {
                    url,
                    users: users.to_vec(),
                },
            );
        }
        if !mise.is_empty() {
            let description = format!("Install {} with mise", count(mise.len(), "tool"));
            let action = Action::InstallWithMise {
                tools: mise,
                users: users.to_vec(),
            };
            self.add(phase, &format!("{prefix}.mise"), &description, action);
        }
        let npm = npm.into_iter().map(|package| format!("npm {package}"));
        for (index, recipe) in recipes.into_iter().chain(npm).enumerate() {
            self.add(
                phase,
                &format!("{prefix}.tool.{}", index + 1),
                &format!("Install {}", tool_name(&recipe)),
                Action::InstallTool {
                    recipe,
                    users: users.to_vec(),
                },
            );
        }
    }

    /// Adds the steps that install a phase's packages. `prefix` starts their IDs.
    fn packages(&mut self, phase: Phase, prefix: &str) {
        let Some(mut group) = self.groups.remove(&phase) else {
            return;
        };
        // An installer below sets up Homebrew.
        let homebrew = group.packages.remove(&Manager::Homebrew);
        for (manager, packages) in group.packages {
            if manager == Manager::Flatpak {
                self.flathub(phase, prefix);
            }
            self.install(phase, prefix, manager, packages);
        }
        for (repo, packages) in group.repos {
            let name = Catalog::get()
                .repo(&repo)
                .map_or(repo.as_str(), |repo| repo.name.as_str());
            let description = format!("Install {} from {name}", count(packages.len(), "package"));
            self.add(
                phase,
                &format!("{prefix}.repo.{repo}"),
                &description,
                Action::InstallPackages {
                    manager: Manager::Native,
                    packages,
                },
            );
        }
        if let Some(url) = group.homebrew {
            self.add(
                phase,
                &format!("{prefix}.installer.homebrew"),
                &format!("Run the installer from {url}"),
                Action::RunInstaller {
                    url,
                    users: Vec::new(),
                },
            );
        }
        for (index, Release { url, version }) in group.releases.into_iter().enumerate() {
            let what = version.as_ref().map_or_else(
                || "the latest release".to_owned(),
                |version| format!("version {version}"),
            );
            self.add(
                phase,
                &format!("{prefix}.release.{}", index + 1),
                &format!("Install {what} from {url}"),
                Action::InstallRelease { url, version },
            );
        }
        let users = self.users();
        // After the packages, which bring what these need.
        self.for_users(
            phase,
            prefix,
            &users,
            (group.installers, group.mise, group.recipes, group.npm),
        );
        for (index, url) in group.repositories.into_iter().enumerate() {
            self.add(
                phase,
                &format!("{prefix}.repository.{}", index + 1),
                &format!("Copy the settings from {url}"),
                Action::CloneRepository {
                    url,
                    users: users.clone(),
                },
            );
        }
        if let Some(packages) = homebrew {
            self.install(phase, prefix, Manager::Homebrew, packages);
        }
    }

    /// Adds the step that adds Flathub. `prefix` starts its ID, so that each phase gets its own.
    fn flathub(&mut self, phase: Phase, prefix: &str) {
        self.add(
            phase,
            &format!("{prefix}.flathub"),
            "Add Flathub",
            Action::AddRepo {
                repo: "flathub".to_owned(),
                homepage: "https://flathub.org".to_owned(),
            },
        );
    }

    fn bootloader(&mut self) {
        if self.resolved.uses_kernel_install() {
            // Before the package, whose scripts already add each kernel to the boot menu.
            self.configure(
                Phase::Bootloader,
                "boot",
                "Set the options that each new kernel starts with",
            );
        }
        self.packages(Phase::Bootloader, "boot");
        let action = Action::InstallBootloader {
            loader: self.resolved.loader,
            firmware: self.resolved.target.firmware,
            settings: self.settings("boot"),
        };
        self.add(
            Phase::Bootloader,
            "boot.install",
            "Install the bootloader",
            action,
        );
    }

    fn apps(&mut self) {
        let has_flatpak_apps = self
            .groups
            .get(&Phase::Packages)
            .is_some_and(|group| group.packages.contains_key(&Manager::Flatpak));
        let users = self.resolved.config.users.as_ref();
        for account in users
            .and_then(|users| users.accounts.as_ref())
            .into_iter()
            .flatten()
        {
            self.user(account);
        }
        self.packages(Phase::Packages, "packages");
        self.app_files();
        self.sections(Phase::Packages);
        let wants_flathub = self
            .resolved
            .config
            .package_management
            .as_ref()
            .is_some_and(|packages| packages.flathub == Some(true));
        if wants_flathub && !has_flatpak_apps {
            self.flathub(Phase::Packages, "packages");
        }
        let git = self
            .resolved
            .config
            .apps
            .as_ref()
            .and_then(|apps| apps.git.as_ref());
        if let Some(user) = git.and_then(|git| git.user.as_ref()) {
            let description = format!("Set up Git for {}", user.as_str());
            self.configure(Phase::Packages, GIT_SECTION, &description);
        }
    }

    /// Adds the step for menu entries and services that no package brings. Its settings list them, so
    /// that a change runs it again only when they're different.
    fn app_files(&mut self) {
        let web_apps = self.resolved.web_apps();
        let ollama_service = self.resolved.needs_ollama_service();
        if web_apps.is_empty() && !ollama_service {
            return;
        }
        let action = Action::Configure {
            section: APPS_SECTION.to_owned(),
            settings: json!({ "web_apps": web_apps, "ollama_service": ollama_service }),
        };
        let id = format!("configure.{APPS_SECTION}");
        self.add(Phase::Packages, &id, "Set up apps", action);
    }

    fn user(&mut self, account: &Account) {
        let name = account.name.as_str();
        self.add(
            Phase::Packages,
            &format!("users.{name}"),
            &format!("Create the user {name}"),
            Action::CreateUser {
                name: name.to_owned(),
                full_name: account.full_name.clone().map(String::from),
                login_shell: account.login_shell,
                admin: account.admin == Some(true),
                password: match (&account.password, &account.password_hash) {
                    (Some(_), _) => PasswordSource::Secret,
                    (None, Some(_)) => PasswordSource::Hash,
                    (None, None) => PasswordSource::None,
                },
                ssh_keys: account.ssh_keys.as_ref().map_or(0, Vec::len),
            },
        );
    }

    fn desktop(&mut self) {
        self.packages(Phase::Desktop, "desktop");
        self.sections(Phase::Desktop);
        let Some(dotfiles) = &self.resolved.config.dotfiles else {
            return;
        };
        let (Some(repo), Some(user)) = (&dotfiles.repo, &dotfiles.user) else {
            return;
        };
        let description = format!("Apply the dotfiles for {}", user.as_str());
        self.add(
            Phase::Desktop,
            "dotfiles.apply",
            &description,
            Action::ApplyDotfiles {
                repo: repo.as_str().to_owned(),
                reference: dotfiles.reference.clone().map(String::from),
                method: dotfiles.method.unwrap_or(DotfilesMethod::Auto),
                packages: dotfiles
                    .packages
                    .iter()
                    .flatten()
                    .map(|package| package.as_str().to_owned())
                    .collect(),
                user: user.as_str().to_owned(),
            },
        );
    }

    /// Adds users to their groups. Packages create some of them, such as `docker`, but users come
    /// before packages, because some package managers don't run as root.
    fn groups(&mut self) {
        let users = self.resolved.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        for account in accounts.into_iter().flatten() {
            let groups: Vec<_> = account
                .groups
                .iter()
                .flatten()
                .map(|group| group.as_str().to_owned())
                .collect();
            if groups.is_empty() {
                continue;
            }
            let user = account.name.as_str();
            self.add(
                Phase::Services,
                &format!("users.{user}.groups"),
                &format!(
                    "Add {user} to {}: {}",
                    count(groups.len(), "group"),
                    groups.join(", ")
                ),
                Action::JoinGroups {
                    user: user.to_owned(),
                    groups,
                },
            );
        }
    }

    fn services(&mut self) {
        let resolved = self.resolved;
        let options = resolved.config.services.as_ref();
        let chosen = options.and_then(|services| services.enable.as_ref());
        let from_catalog = resolved
            .selections
            .iter()
            .filter_map(|selection| Catalog::get().entry(&selection.key))
            .flat_map(|entry| {
                entry
                    .services(resolved.target.distro, resolved.init)
                    .iter()
                    .cloned()
            });
        let from_config = chosen
            .into_iter()
            .flatten()
            .map(|service| service.as_str().to_owned());
        let enable = unique(from_catalog.chain(from_config));
        if !enable.is_empty() {
            self.add(
                Phase::Services,
                "services.enable",
                &format!(
                    "Turn on {}: {}",
                    count(enable.len(), "service"),
                    enable.join(", ")
                ),
                Action::EnableServices { services: enable },
            );
        }
        let disable = unique(
            options
                .and_then(|services| services.disable.as_ref())
                .into_iter()
                .flatten()
                .map(|service| service.as_str().to_owned()),
        );
        if !disable.is_empty() {
            self.add(
                Phase::Services,
                "services.disable",
                &format!(
                    "Turn off {}: {}",
                    count(disable.len(), "service"),
                    disable.join(", ")
                ),
                Action::DisableServices { services: disable },
            );
        }
    }

    fn config_management(&mut self) {
        if self.resolved.config.config_management.is_some() {
            self.configure(
                Phase::ConfigManagement,
                "config_management",
                "Set up config management",
            );
        }
    }

    fn post_install(&mut self) {
        let Some(post_install) = &self.resolved.config.post_install else {
            return;
        };
        for file in post_install.files.iter().flatten() {
            let destination = file.destination.as_str();
            self.add(
                Phase::PostInstall,
                // Not a number, because that would change when another file is left out.
                &format!("post_install.file.{destination}"),
                &format!("Copy {} to {destination}", file.source),
                Action::CopyFile {
                    source: file.source.clone(),
                    destination: destination.to_owned(),
                    owner: file.owner.clone().map(String::from),
                    mode: file.mode.clone().map(String::from),
                },
            );
        }
        for (index, script) in post_install.scripts.iter().flatten().enumerate() {
            self.add(
                Phase::PostInstall,
                &format!("post_install.script.{}", index + 1),
                &format!("Run {script} as root"),
                Action::RunScript {
                    path: script.clone(),
                },
            );
        }
    }

    fn finish(&mut self) {
        self.add(
            Phase::State,
            "state.write",
            "Record what was installed",
            Action::WriteState,
        );
        self.add(
            Phase::Unmount,
            "disk.unmount",
            "Unmount the new system",
            Action::Unmount,
        );
        let image = self
            .resolved
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.image.as_ref());
        let Some(image) = image.filter(|_| self.resolved.is_image()) else {
            return;
        };
        let path = image.path.clone().unwrap_or_default();
        self.add(
            Phase::Unmount,
            "image.finish",
            &format!("Write the disk image to {path}"),
            Action::FinishImage {
                path,
                format: image.format.unwrap_or(ImageFormat::Raw),
            },
        );
    }
}

/// Returns `names` in order, without repeats. Init backends can fail on a repeated service, such as
/// `rc-update del` removing one a second time.
fn unique(names: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = Vec::new();
    for name in names {
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    seen
}

/// Returns whether a partition is encrypted when the config asks for encryption.
fn holds_private_data(
    partition: &PlannedPartition,
    encrypts_swap: bool,
    encrypts_boot: bool,
) -> bool {
    /// The firmware reads these.
    const EFI: [&str; 2] = ["/boot/efi", "/efi"];
    if !matches!(
        partition.change,
        PartitionChange::Create | PartitionChange::Format
    ) {
        return false;
    }
    if partition.name == "swap" {
        return encrypts_swap;
    }
    partition.filesystem != Some(Filesystem::Vfat)
        && partition
            .mount
            .as_deref()
            .is_some_and(|mount| !EFI.contains(&mount) && (mount != "/boot" || encrypts_boot))
}
