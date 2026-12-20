//! Turns each step of a plan into work on the new system.

pub(super) mod boot;
mod desktop;
mod dotfiles;
mod graphics;
mod home;
mod packages;
mod palette;
mod shell;
pub(super) mod storage;
pub(super) mod system;
mod theme;
pub(super) mod users;

use std::{collections::BTreeSet, fs, os::unix::fs::PermissionsExt as _, path::Path};

use jiff::Timestamp;
use serde_json::json;

use self::{boot::Startup, dotfiles::Dotfiles, storage::Storage, system::Chroot};
use super::{
    Failure,
    command::Runner,
    journal::{Journal, without_hashes},
    secrets::Secrets,
    succeeded,
};
use crate::{
    catalog::CATALOG_VERSION,
    config::{security::PrivilegeTool, storage::Filesystem},
    plan::{Action, Manager, Plan, Step},
    resolve::Resolved,
};

const EFI_VARIABLES: &str = "/sys/firmware/efi/efivars";
const STATE_FILE: &str = "/var/lib/tuxsculpt/state.json";
/// The version of the state file's format.
const STATE_FORMAT: u32 = 1;
const SCRIPT: &str = "/var/lib/tuxsculpt/script";

/// Runs the steps of a plan.
pub(in crate::exec) struct Installer<'a> {
    resolved: &'a Resolved,
    plan_id: &'a str,
    /// The names of the packages in the plan.
    packages: BTreeSet<&'a str>,
    secrets: &'a Secrets,
    chroot: Chroot<'a>,
    storage: Storage<'a>,
}

impl<'a> Installer<'a> {
    pub(in crate::exec) fn new(
        runner: &'a dyn Runner,
        resolved: &'a Resolved,
        plan: &'a Plan,
        secrets: &'a Secrets,
    ) -> Self {
        let encryption = resolved.config.encryption.as_ref();
        let passphrase =
            encryption.and_then(|encryption| secrets.get(encryption.passphrase.as_ref()?));
        Self {
            resolved,
            plan_id: &plan.plan_id,
            packages: package_names(plan),
            secrets,
            chroot: Chroot { runner },
            storage: Storage::new(runner, resolved, plan, passphrase),
        }
    }

    /// Writes down which partitions were created.
    pub(in crate::exec) fn remember_partitions(&self, journal: &mut Journal) {
        self.storage.remember_partitions(journal);
    }

    /// Returns whether the partitions are the ones in the journal.
    pub(in crate::exec) fn has_partitions_of(&self, journal: &Journal) -> bool {
        self.storage.has_partitions_of(journal)
    }

    /// Unmounts and locks everything.
    pub(in crate::exec) fn release(&mut self) -> Result<(), Failure> {
        self.storage.release()
    }

    /// Mounts a system that was installed earlier. Returns `false` when there isn't one, and fails
    /// when there is but it can't be unlocked.
    pub(in crate::exec) fn mount_existing(&mut self) -> Result<bool, Failure> {
        if !self.storage.find_existing()? {
            return Ok(false);
        }
        self.storage.open()?;
        succeeded(self.storage.mount())
    }

    /// Does what a step says.
    pub(in crate::exec) fn perform(&mut self, step: &Step) -> Result<(), Failure> {
        let chroot = self.chroot;
        let config = &self.resolved.config;
        match &step.action {
            // Done before the first step, when nothing can be left half finished.
            Action::Check => Ok(()),
            Action::CreateImage { size, .. } => self.storage.create_image(size),
            Action::FinishImage { path, format } => self.storage.finish_image(path, *format),
            Action::Partition { .. } => self.storage.partition(),
            Action::Encrypt { .. } => self.storage.encrypt(),
            Action::Format { .. } => self.storage.format(),
            Action::Mount => self.storage.mount(),
            Action::Unmount => self.storage.release(),
            Action::Bootstrap { .. } => {
                let swap = config.disk.as_ref().and_then(|disk| disk.swap.as_ref());
                let fstab = self.storage.fstab()? + &system::swap_file_entry(swap);
                system::bootstrap(chroot, self.resolved, &fstab, &self.storage.crypttab())
            }
            Action::AddRepo { repo, .. } => packages::add_repo(chroot, repo),
            Action::InstallPackages { manager, packages } => match manager {
                Manager::Aur => {
                    let options = config.package_management.as_ref();
                    let helper = options.and_then(|options| options.aur_helper);
                    packages::install_from_aur(chroot, packages, helper)
                }
                Manager::Flatpak => packages::install_flatpaks(chroot, packages),
                // The other managers are refused before the first step.
                _ => system::install_packages(chroot, packages),
            },
            Action::Configure { section, .. } => self.configure(section),
            Action::InstallBootloader { .. } => self.install_bootloader(),
            Action::CreateUser { name, .. } => self.create_user(name),
            Action::JoinGroups { user, groups } => users::join_groups(chroot, user, groups),
            Action::EnableServices { services } => {
                system::enable_services(chroot, services.iter().map(String::as_str))
            }
            Action::DisableServices { services } => {
                system::disable_services(chroot, services.iter().map(String::as_str))
            }
            Action::CopyFile {
                source,
                destination,
                owner,
                mode,
            } => {
                let (contents, original_mode) = read(source)?;
                let mode = mode.clone().unwrap_or(original_mode);
                let owner = owner.as_deref().unwrap_or("root");
                users::create_home_folders(chroot, owner, destination)?;
                chroot.write_as(owner, destination, &mode, contents)
            }
            Action::RunScript { path } => {
                let (contents, _) = read(path)?;
                chroot.write(SCRIPT, "0700", contents)?;
                let result = chroot.run(SCRIPT, []);
                // Also when the install is cancelled, because the script may hold secrets.
                let remove = Chroot::command("rm", ["--force", "--", SCRIPT]);
                chroot.runner.run(&remove.must_finish())?;
                result.map(|_| ())
            }
            Action::CloneRepository { url } => {
                dotfiles::install_neovim_setup(chroot, self.resolved, url)
            }
            Action::ApplyDotfiles {
                repo,
                reference,
                method,
                packages,
                user,
            } => dotfiles::apply(
                chroot,
                &Dotfiles {
                    user,
                    repo,
                    reference: reference.as_deref(),
                    method: *method,
                    packages,
                },
            ),
            Action::WriteState => self.write_state(),
            // Refused before the first step.
            _ => Err(Failure::problem(
                "not_supported_yet",
                format!("This step can't run yet: {}.", step.description),
            )),
        }
    }

    /// Makes the new system available again after an interruption, for a step that's done.
    pub(in crate::exec) fn restore(&mut self, step: &Step) -> Result<(), Failure> {
        match &step.action {
            Action::CreateImage { .. } => self.storage.attach_image(),
            Action::Partition { .. } => self.storage.find_partitions(),
            Action::Encrypt { .. } => self.storage.open(),
            Action::Mount => self.storage.mount(),
            Action::Unmount => self.storage.release(),
            _ => Ok(()),
        }
    }

    fn configure(&self, section: &str) -> Result<(), Failure> {
        let config = &self.resolved.config;
        let chroot = self.chroot;
        match section {
            "locale" => config
                .locale
                .as_ref()
                .map_or(Ok(()), |locale| system::configure_locale(chroot, locale)),
            "network" => config
                .network
                .as_ref()
                .map_or(Ok(()), |network| system::configure_network(chroot, network)),
            "security" => config.security.as_ref().map_or(Ok(()), |security| {
                system::configure_security(chroot, security)
            }),
            "package_management" => config
                .package_management
                .as_ref()
                .map_or(Ok(()), |options| packages::configure(chroot, options)),
            "graphics" => graphics::configure(chroot, self.resolved),
            // Its packages and services are all it needs.
            "hardware" => Ok(()),
            "audio" => desktop::configure_audio(chroot, self.resolved),
            "desktop" => desktop::configure(chroot, self.resolved),
            "shell" => shell::configure(chroot, self.resolved),
            "fonts" => {
                let fonts = config.fonts.as_ref();
                fonts
                    .and_then(|fonts| fonts.rendering.as_ref())
                    .map_or(Ok(()), |rendering| {
                        desktop::configure_fonts(chroot, rendering)
                    })
            }
            "themes" => theme::configure(chroot, self.resolved, &self.packages),
            "disk.swap" => {
                let swap = config.disk.as_ref().and_then(|disk| disk.swap.as_ref());
                let is_btrfs = self.resolved.filesystem == Filesystem::Btrfs;
                swap.map_or(Ok(()), |swap| {
                    system::configure_swap(chroot, swap, is_btrfs)
                })
            }
            _ => Err(Failure::problem(
                "not_supported_yet",
                format!("\"{section}\" can't be set up yet."),
            )),
        }
    }

    fn install_bootloader(&self) -> Result<(), Failure> {
        let storage = &self.storage;
        let luks_id = storage
            .is_encrypted("root")
            .then(|| storage.luks_id("root"))
            .transpose()?;
        let startup = Startup {
            disk: storage.device()?,
            root_id: &storage.root_id()?,
            luks_id: luks_id.as_deref(),
            subvolume: storage.root_subvolume(),
            has_firmware_access: !self.resolved.is_image() && Path::new(EFI_VARIABLES).exists(),
        };
        boot::install(self.chroot, self.resolved, &startup)
    }

    fn create_user(&self, name: &str) -> Result<(), Failure> {
        let options = self.resolved.config.users.as_ref();
        let tool = options
            .and_then(|users| users.privilege_tool)
            .unwrap_or(PrivilegeTool::Sudo);
        let accounts = options.and_then(|users| users.accounts.as_ref());
        let account = accounts
            .into_iter()
            .flatten()
            .find(|account| account.name.as_str() == name);
        let Some(account) = account else {
            return Ok(());
        };
        let password = account
            .password
            .as_ref()
            .and_then(|password| self.secrets.get(password));
        users::create(self.chroot, account, tool, password)
    }

    /// Records what was installed, so that `tuxsculpt` can change it later.
    fn write_state(&self) -> Result<(), Failure> {
        let state = json!({
            "format": STATE_FORMAT,
            "version": env!("CARGO_PKG_VERSION"),
            "catalog_version": CATALOG_VERSION,
            "plan_id": self.plan_id,
            "installed": Timestamp::now(),
            "config": without_hashes(&self.resolved.config),
        });
        self.chroot
            .write(STATE_FILE, "0600", format!("{state:#}\n"))?;
        if !self.resolved.is_image() {
            return Ok(());
        }
        // Every copy of an image needs its own. They're created at the first start.
        self.chroot.write("/etc/machine-id", "0444", "")?;
        let keys = ["/etc/ssh", "-name", "ssh_host_*", "-delete"];
        if self.resolved.has("security.ssh.enable") {
            self.chroot.run("find", keys)?;
        }
        Ok(())
    }
}

fn package_names(plan: &Plan) -> BTreeSet<&str> {
    let names = plan.steps.iter().filter_map(|step| match &step.action {
        Action::InstallPackages { packages, .. } => Some(packages),
        _ => None,
    });
    names.flatten().map(String::as_str).collect()
}

/// Returns a file's contents and its permissions, such as `0644`.
fn read(path: &str) -> Result<(Vec<u8>, String), Failure> {
    let contents = fs::read(path).and_then(|contents| {
        let mode = fs::metadata(path)?.permissions().mode() & 0o7777;
        Ok((contents, format!("{mode:04o}")))
    });
    contents.map_err(|error| {
        Failure::problem("file_not_found", format!("Couldn't read {path}: {error}."))
    })
}
