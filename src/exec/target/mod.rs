//! Turns each step of a plan into work on the new system.

pub(super) mod boot;
mod builder;
pub(super) mod chroot;
pub(in crate::exec) mod desktop;
pub(in crate::exec) mod distros;
mod environment;
mod hardening;
pub(in crate::exec) mod hardware;
pub(super) mod init;
pub(in crate::exec) mod network;
pub(in crate::exec) mod packages;
pub(super) mod privacy;
pub(super) mod storage;
pub(super) mod system;
mod ufw;
pub(crate) mod users;

use std::{
    collections::BTreeSet,
    fs,
    io::Read as _,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use self::{
    boot::{Startup, kernel, snapshots},
    chroot::Chroot,
    desktop::{fonts, shell, theme},
    distros::{alpine, apt, fedora, gentoo, inventory},
    hardware::{apple, devices, graphics, printing},
    packages::{apps, mainline, managers, releases, repos},
    storage::{Storage, Unlock},
    users::{
        dotfiles::{self, Dotfiles},
        git::{self, GitSetup},
        handover, private, user_tools,
    },
};
use super::{
    Failure, TARGET,
    command::Runner,
    session::{
        Work,
        journal::{Journal, Layout},
    },
    state::{STATE_FILE, State, with_digests},
    succeeded,
};
use crate::{
    catalog::Catalog,
    config::{
        hardware::Network,
        security::{Account, PrivilegeTool},
        software::Git,
        storage::{Filesystem, HomeEncryption, SwapKind, UnlockMethod},
        system::{DistroName, Init, Locale, SnapshotTool},
    },
    plan::{Action, Manager, PasswordSource, Plan, Step},
    readiness::{Secrets, support::MAINLINE},
    record::secret,
    resolve::{DEFAULT_NETWORK, Resolved},
};

pub(super) const EFI_VARIABLES: &str = "/sys/firmware/efi/efivars";
const SCRIPT: &str = "/var/lib/tuxsculpt/script";

/// Runs the steps of a plan.
pub(in crate::exec) struct Installer<'a> {
    resolved: &'a Resolved,
    plan: &'a Plan,
    /// The names of the packages in the plan.
    packages: BTreeSet<&'a str>,
    secrets: &'a Secrets,
    chroot: Chroot<'a>,
    storage: Storage<'a>,
    installed: Installed,
    git_setup: Option<GitSetup>,
    /// A new key that unlocks the disk.
    recovery_key: Option<String>,
}

/// What's known about the system that an [`Installer`] works on.
pub(in crate::exec) struct Installed {
    /// The partitions it's on. Empty before they're created, and when nobody wrote them down.
    pub(in crate::exec) layout: Layout,
    /// Whether the step for Git creates the SSH key if there is none. A change that isn't about the
    /// key leaves it.
    pub(in crate::exec) may_create_ssh_key: bool,
}

impl<'a> Installer<'a> {
    pub(in crate::exec) fn new(
        runner: &'a dyn Runner,
        resolved: &'a Resolved,
        plan: &'a Plan,
        secrets: &'a Secrets,
    ) -> Self {
        let passphrase = secrets.disk_passphrase(&resolved.config);
        Self {
            resolved,
            plan,
            packages: package_names(plan),
            secrets,
            chroot: Chroot { runner },
            storage: Storage::new(runner, resolved, plan, passphrase)
                .with_unlock(unlock(resolved, secrets)),
            recovery_key: None,
            installed: Installed {
                layout: Layout::default(),
                may_create_ssh_key: true,
            },
            git_setup: None,
        }
    }

    /// Returns one for changing or repairing a system that's there already.
    pub(in crate::exec) fn for_installed(
        runner: &'a dyn Runner,
        resolved: &'a Resolved,
        plan: &'a Plan,
        secrets: &'a Secrets,
        installed: Installed,
    ) -> Self {
        Self {
            installed,
            ..Self::new(runner, resolved, plan, secrets)
        }
    }

    /// Uses the disks that the running system started from.
    pub(in crate::exec) fn use_running(&mut self) -> Result<(), Failure> {
        self.storage.use_running(&self.installed.layout)
    }

    /// Removes the bootloader that starts when the firmware forgets its entries, so that another one
    /// takes its place. In a dual-boot, it's the other system's.
    pub(in crate::exec) fn clear_fallback(&self) -> Result<(), Failure> {
        let esp = self.storage.find("esp").and_then(|esp| esp.mount);
        let is_shared = self.resolved.config.dual_boot.is_some();
        esp.filter(|_| !is_shared).map_or(Ok(()), |esp| {
            let program = format!("{esp}/EFI/BOOT/BOOTX64.EFI");
            self.chroot
                .run("rm", ["--force", "--", &program])
                .map(|_| ())
        })
    }

    /// Keeps a copy of the other system's fallback bootloader while this one's changes.
    pub(in crate::exec) fn keep_fallback(&self) -> Result<(), Failure> {
        self.storage.keep_fallback()
    }

    /// Puts back what [`Self::keep_fallback`] kept.
    pub(in crate::exec) fn restore_fallback(&self) -> Result<(), Failure> {
        self.storage.restore_fallback()
    }

    /// Returns the names of the packages that have to stay: the ones in the plan, and the ones that
    /// every system gets first.
    pub(in crate::exec) fn wanted_packages(&self) -> BTreeSet<&'a str> {
        let base = match self.resolved.target.distro {
            // Its base system is a package that needs the others.
            DistroName::Arch => vec!["base"],
            DistroName::Debian | DistroName::Ubuntu => apt::base_packages(self.resolved.init),
            DistroName::Fedora => [&fedora::BASE_PACKAGES[..], &["shadow-utils"]].concat(),
            DistroName::Alpine => alpine::BASE_PACKAGES.to_vec(),
            // Portage never removes its base system.
            DistroName::Gentoo => Vec::new(),
        };
        self.packages.iter().copied().chain(base).collect()
    }

    /// Mounts a system that was installed earlier. Returns `false` when there isn't one, and fails
    /// when there is but it can't be unlocked.
    pub(in crate::exec) fn mount_existing(&mut self) -> Result<bool, Failure> {
        if !self.storage.find_existing()? {
            return Ok(false);
        }
        self.storage.open()?;
        self.storage.activate_volumes()?;
        succeeded(self.storage.mount())
    }

    /// Installs the base system, the way its distro does it.
    fn bootstrap(&self) -> Result<(), Failure> {
        let (chroot, resolved) = (self.chroot, self.resolved);
        let disk = resolved.config.disk.as_ref();
        let swap = disk.and_then(|disk| disk.swap.as_ref());
        let fstab = self.storage.fstab()? + &system::swap_file_entry(swap);
        let mut crypttab = self.storage.crypttab()?;
        let kernel_options =
            || self.with_startup(|startup| Ok(boot::kernel_options(resolved, startup)));
        match resolved.target.distro {
            DistroName::Fedora => {
                let options = kernel_options()?;
                fedora::bootstrap(chroot, resolved, &fstab, &crypttab, &options)
            }
            DistroName::Debian | DistroName::Ubuntu => {
                crypttab += &self.storage.root_crypttab()?;
                apt::bootstrap(chroot, resolved, &fstab, &crypttab)
            }
            DistroName::Alpine => {
                let swap = self.storage.encrypted_swap();
                let volumes = alpine::volumes(swap.as_deref(), &self.storage.data_volumes()?);
                alpine::bootstrap(chroot, resolved, &fstab, &volumes)
            }
            DistroName::Gentoo => {
                let swap = self.storage.encrypted_swap();
                let volumes = alpine::volumes(swap.as_deref(), &self.storage.data_volumes()?);
                let options = kernel_options()?;
                gentoo::bootstrap(chroot, resolved, &fstab, &crypttab, &volumes, &options)
            }
            DistroName::Arch => system::bootstrap(chroot, resolved, &fstab, &crypttab),
        }?;
        self.storage.create_keys()
    }

    fn configure(&self, section: &str) -> Result<(), Failure> {
        let config = &self.resolved.config;
        let chroot = self.chroot;
        match section {
            "locale" => config
                .locale
                .as_ref()
                .map_or(Ok(()), |locale| self.configure_locale(locale)),
            "network" => config
                .network
                .as_ref()
                .map_or(Ok(()), |network| self.configure_network(network)),
            DEFAULT_NETWORK => alpine::connect(chroot),
            "security" => config.security.as_ref().map_or(Ok(()), |security| {
                let finds_printers = printing::finds_printers(self.resolved);
                let distro = self.resolved.target.distro;
                let tor_rules = privacy::firewall_rules(self.resolved);
                system::configure_security(chroot, security, distro, finds_printers, &tor_rules)?;
                hardening::configure(chroot, (distro, self.resolved.init), security)
            }),
            "privacy" => privacy::configure(chroot, self.resolved),
            "package_management" => config
                .package_management
                .as_ref()
                .map_or(Ok(()), |options| {
                    packages::configure(chroot, options, self.resolved.target.distro)
                }),
            "gentoo" => gentoo::configure(chroot, self.resolved),
            "apple" => apple::configure(chroot, self.resolved),
            "graphics" => graphics::configure(chroot, self.resolved),
            "hardware" => devices::configure(chroot, self.resolved),
            "locale.input_method" => desktop::input::configure(chroot, self.resolved),
            "audio" => desktop::configure_audio(chroot, self.resolved),
            "desktop" => desktop::configure(chroot, self.resolved),
            "shell" => shell::configure(chroot, self.resolved),
            "printing" => printing::configure(chroot, self.resolved),
            "snapshots" => {
                let tool = config.snapshots.as_ref().and_then(|options| options.tool);
                match tool {
                    // Refused before the first step on systems without btrfs.
                    Some(SnapshotTool::Snapper) => snapshots::configure(chroot),
                    Some(SnapshotTool::Timeshift) => {
                        self.with_startup(|startup| snapshots::configure_timeshift(chroot, startup))
                    }
                    Some(SnapshotTool::None) | None => Ok(()),
                }
            }
            "apps.catalog" => apps::configure(chroot, self.resolved),
            "apps.git" => self.git().map_or(Ok(()), |git| {
                git::configure(chroot, git, self.secrets, self.installed.may_create_ssh_key)
            }),
            "config_management" => handover::configure(chroot, self.resolved, self.plan),
            "fonts" => {
                let fonts = config.fonts.as_ref();
                fonts.map_or(Ok(()), |fonts| {
                    fonts::configure(chroot, self.resolved, fonts)
                })
            }
            "themes" => theme::configure(chroot, self.resolved, &self.packages),
            "boot" => self.with_startup(|startup| {
                boot::configure_kernel_install(chroot, self.resolved, startup)
            }),
            "dual_boot" => config.dual_boot.as_ref().map_or(Ok(()), |dual_boot| {
                system::configure_clock(chroot, self.resolved.init, dual_boot.clock)
            }),
            "disk.swap" => {
                let swap = config.disk.as_ref().and_then(|disk| disk.swap.as_ref());
                let is_btrfs = self.resolved.filesystem == Filesystem::Btrfs;
                let has_openrc = self.resolved.init == Init::Openrc;
                swap.map_or(Ok(()), |swap| match swap.kind {
                    Some(SwapKind::Zram) if has_openrc => alpine::configure_zram(chroot, swap),
                    _ => system::configure_swap(chroot, swap, is_btrfs),
                })
            }
            _ => Err(Failure::problem(
                "not_supported_yet",
                format!("\"{section}\" can't be set up yet."),
            )),
        }
    }

    /// Sets the language, time zone, keyboard and clock, the way the distro does it.
    fn configure_locale(&self, locale: &Locale) -> Result<(), Failure> {
        let (chroot, init) = (self.chroot, self.resolved.init);
        match self.resolved.target.distro {
            DistroName::Arch => system::configure_locale(chroot, init, locale),
            DistroName::Fedora => fedora::configure_locale(chroot, init, locale),
            DistroName::Alpine => alpine::configure_locale(chroot, locale),
            DistroName::Gentoo => gentoo::configure_locale(chroot, self.resolved, locale),
            distro @ (DistroName::Debian | DistroName::Ubuntu) => {
                apt::configure_locale(chroot, distro, init, locale)
            }
        }
    }

    /// Sets the computer's name and how it connects, the way the distro does it.
    fn configure_network(&self, network: &Network) -> Result<(), Failure> {
        let (chroot, init) = (self.chroot, self.resolved.init);
        let distro = self.resolved.target.distro;
        network::configure(chroot, (distro, init), network, self.secrets)?;
        match self.resolved.target.distro {
            DistroName::Arch | DistroName::Fedora => {
                system::configure_network(chroot, init, network)
            }
            DistroName::Alpine => alpine::configure_network(chroot, network),
            DistroName::Gentoo => gentoo::configure_network(chroot, init, network),
            distro @ (DistroName::Debian | DistroName::Ubuntu) => {
                apt::configure_network(chroot, distro, init, network)
            }
        }
    }

    /// Adds the package repo `id`, each kind with its own distro's tools.
    fn add_repo(&self, id: &str) -> Result<(), Failure> {
        let (chroot, resolved) = (self.chroot, self.resolved);
        let from_sources = Catalog::get()
            .repo(id)
            .filter(|repo| !repo.sources(&resolved.target).is_empty());
        if let Some(repo) = from_sources {
            return repos::add(chroot, resolved, id, repo);
        }
        match id {
            "rpmfusion" => fedora::add_rpm_fusion(chroot, resolved),
            "debian-backports" => apt::add_backports(chroot, resolved),
            _ => match id.strip_prefix("debian-") {
                Some(component) => apt::add_component(chroot, resolved, component),
                None => packages::add_repo(chroot, id),
            },
        }
    }

    /// Adds a repo again, for another release of the distro.
    pub(in crate::exec) fn renew_repo(&self, id: &str) -> Result<(), Failure> {
        self.add_repo(id)?;
        if self.resolved.target.distro.uses_apt() {
            repos::leave_to_packages(self.chroot, self.resolved)?;
        }
        Ok(())
    }

    /// Turns off a repo without removing it.
    pub(in crate::exec) fn turn_off_repo(&self, id: &str) -> Result<(), Failure> {
        repos::turn_off(self.chroot, self.resolved.target.distro, id)
    }

    /// Builds the initramfs, then installs the bootloader.
    pub(in crate::exec) fn install_bootloader(&self) -> Result<(), Failure> {
        self.with_startup(|startup| boot::install(self.chroot, self.resolved, startup))
    }

    /// Calls `then` with what's known about the disk for starting from it.
    fn with_startup<T>(
        &self,
        then: impl FnOnce(&Startup) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let storage = &self.storage;
        let luks_id = storage
            .is_encrypted("root")
            .then(|| storage.luks_id("root"))
            .transpose()?;
        let esp = storage.find("esp");
        let esp_mount = esp.as_ref().and_then(|esp| esp.mount).unwrap_or_default();
        let kernels = storage.find("boot");
        let kernels_mount = kernels.as_ref().and_then(|kernels| kernels.mount);
        let windows = storage.windows()?;
        let encryption = self.resolved.config.encryption.as_ref();
        let hibernates = encryption.is_some_and(|encryption| encryption.hibernation == Some(true));
        let resume = hibernates.then(|| storage.resume_device()).transpose()?;
        let (disk, copies) = storage.start_disks()?;
        let esp_ids = storage.ids_of("esp").map(str::to_owned);
        then(&Startup {
            disk,
            copies: &copies,
            all_esp_ids: &esp_ids.collect::<Vec<_>>(),
            arrays: &storage.arrays()?,
            root_id: &storage.root_id()?,
            luks_id: luks_id.as_deref(),
            root_volume: storage.root_volume()?.as_deref(),
            resume: resume.flatten().as_deref(),
            subvolume: storage.root_subvolume(),
            // A T2 chip can crash when Linux changes what it remembers.
            has_firmware_access: !self.resolved.starts_elsewhere()
                && !self.resolved.is_t2()
                && Path::new(EFI_VARIABLES).exists(),
            esp: esp_mount,
            kernels: kernels_mount.unwrap_or(esp_mount),
            kernels_id: kernels.map(|kernels| kernels.id),
            windows: windows.as_ref(),
        })
    }

    fn git(&self) -> Option<&'a Git> {
        self.resolved.config.apps.as_ref()?.git.as_ref()
    }

    /// Finds out what to tell the user about their Git setup, while the system is still mounted.
    pub(in crate::exec) fn look_at_git(&mut self) -> Result<(), Failure> {
        let git = self.git();
        self.git_setup = git.map_or(Ok(None), |git| git::summary(self.chroot, git))?;
        Ok(())
    }

    /// Returns what [`Self::look_at_git`] found.
    pub(in crate::exec) fn into_git_setup(self) -> Option<GitSetup> {
        self.git_setup
    }

    /// Returns the key that unlocks the disk when everything else fails. It's only known now.
    pub(in crate::exec) fn take_recovery_key(&mut self) -> Option<String> {
        self.recovery_key.take()
    }

    /// Adds the keys that need the finished system: the security key, and a recovery key.
    fn add_last_keys(&mut self) -> Result<(), Failure> {
        self.storage.add_security_key()?;
        self.add_recovery_key()
    }

    fn add_recovery_key(&mut self) -> Result<(), Failure> {
        let encryption = self.resolved.config.encryption.as_ref();
        if encryption.is_some_and(|encryption| encryption.recovery_key == Some(true)) {
            let key = recovery_key()?;
            self.storage.add_recovery_key(&key)?;
            self.recovery_key = Some(key);
        }
        Ok(())
    }

    /// Returns the config's user with this name.
    fn account(&self, name: &str) -> Option<&Account> {
        let users = self.resolved.config.users.as_ref()?;
        let accounts = users.accounts.as_ref()?;
        accounts
            .iter()
            .find(|account| account.name.as_str() == name)
    }

    fn create_user(&self, name: &str, source: PasswordSource) -> Result<(), Failure> {
        let options = self.resolved.config.users.as_ref();
        let tool = options
            .and_then(|users| users.privilege_tool)
            .unwrap_or(PrivilegeTool::Sudo);
        let Some(account) = self.account(name) else {
            return Ok(());
        };
        let distro = self.resolved.target.distro;
        users::create(self.chroot, account, tool, distro)?;
        user_tools::update_shell(self.chroot, self.resolved, account)?;
        if source == PasswordSource::Unchanged {
            return Ok(());
        }
        let password = account
            .password
            .as_ref()
            .and_then(|password| self.secrets.get(password));
        users::set_password(self.chroot, account, password, distro)?;
        match password.filter(|_| encrypts_homes(self.resolved)) {
            Some(password) => private::encrypt(self.chroot, name, password, distro),
            None => Ok(()),
        }
    }

    /// Opens a user's home folder again, when it's encrypted.
    fn open_home(&self, name: &str) -> Result<(), Failure> {
        let password = self
            .account(name)
            .and_then(|account| account.password.as_ref());
        let password = password.and_then(|password| self.secrets.get(password));
        match password.filter(|_| encrypts_homes(self.resolved)) {
            Some(password) => private::open(self.chroot, name, password),
            None => Ok(()),
        }
    }

    /// Runs the last step on the new system.
    fn finish(&mut self) -> Result<(), Failure> {
        self.add_last_keys()?;
        self.look_at_git()?;
        self.write_state()?;
        // Last, so that everything written so far gets a label.
        if self.resolved.target.distro == DistroName::Fedora {
            let (labeled, unlabeled) = self.storage.mount_points()?;
            fedora::label_files(self.chroot, &labeled, &unlabeled)?;
        }
        Ok(())
    }

    /// Records what was installed, so that `tuxsculpt` can change it later.
    fn write_state(&self) -> Result<(), Failure> {
        let (chroot, resolved) = (self.chroot, self.resolved);
        let files = with_digests(chroot.runner.files(), |path| {
            PathBuf::from(format!("{TARGET}{path}"))
        });
        let software = inventory::software(chroot, resolved)?;
        let layout = self.storage.layout().clone();
        let state = State::new(self.plan, resolved, layout, files, software);
        let text = serde_json::to_string_pretty(&state).map_err(|error| {
            let message = format!("Couldn't save what was installed: {error}.");
            Failure::problem("state_not_saved", message)
        })?;
        chroot.write(STATE_FILE, "0600", text)?;
        if !self.resolved.is_image() {
            return Ok(());
        }
        // Every copy of an image needs its own. They're created at the first start.
        if self.resolved.target.distro.uses_apt() {
            apt::renew_identity_at_start(self.chroot, self.resolved)?;
        } else {
            self.chroot.write("/etc/machine-id", "0444", "")?;
        }
        let keys = ["/etc/ssh", "-name", "ssh_host_*", "-delete"];
        if self.resolved.has("security.ssh.enable") {
            self.chroot.run("find", keys)?;
        }
        Ok(())
    }
}

impl Installer<'_> {
    fn install_packages(&self, manager: Manager, packages: &[String]) -> Result<(), Failure> {
        let chroot = self.chroot;
        match manager {
            Manager::Aur => {
                let options = self.resolved.config.package_management.as_ref();
                let helper = options.and_then(|options| options.aur_helper);
                return packages::install_from_aur(chroot, packages, helper);
            }
            Manager::Flatpak => return packages::install_flatpaks(chroot, packages),
            Manager::Snap => {
                let distro = self.resolved.target.distro;
                return managers::install_snaps(chroot, distro, packages);
            }
            Manager::Homebrew => {
                return managers::install_with_homebrew(chroot, self.resolved, packages);
            }
            // Packages of Nix are refused before the first step.
            Manager::Nix | Manager::Native => {}
        }
        match self.resolved.target.distro {
            distro if distro.uses_apt() => {
                apt::install_packages(chroot, packages)?;
                repos::leave_to_packages(chroot, self.resolved)
            }
            DistroName::Fedora => fedora::install_packages(chroot, packages),
            DistroName::Alpine => alpine::install_packages(chroot, packages),
            DistroName::Gentoo => gentoo::install_packages(chroot, packages),
            _ => system::install_packages(chroot, packages),
        }
    }
}

impl Work for Installer<'_> {
    fn perform(&mut self, step: &Step) -> Result<(), Failure> {
        let chroot = self.chroot;
        match &step.action {
            // Done before the first step, when nothing can be left half finished.
            Action::Check => Ok(()),
            Action::CreateImage { size, .. } => self.storage.create_image(size),
            Action::FinishImage { path, format } => self.storage.finish_image(path, *format),
            Action::Partition { .. } => self.storage.partition(),
            Action::Raid { .. } => self.storage.combine(),
            Action::Encrypt { .. } => self.storage.encrypt(),
            Action::CreateVolumes { .. } => self.storage.create_volumes(),
            Action::Format { .. } => self.storage.format(),
            Action::Shrink { .. } => self.storage.shrink(),
            Action::Mount => self.storage.mount(),
            Action::Unmount => self.storage.release(),
            Action::Bootstrap { .. } => self.bootstrap(),
            Action::AddRepo { repo, .. } => self.add_repo(repo),
            Action::BuildKernel { .. } => kernel::build(chroot, self.resolved, &|packages| {
                self.install_packages(Manager::Native, packages)
            }),
            Action::InstallPackages { manager, packages } => {
                self.install_packages(*manager, packages)
            }
            Action::Configure { section, .. } => self.configure(section),
            // Unknown ones are refused before the first step.
            Action::InstallRelease { url, version } if url == MAINLINE => {
                mainline::install(chroot, version.as_deref().unwrap_or_default())
            }
            Action::InstallRelease { url, .. } => {
                releases::install(chroot, self.resolved.target.distro, url)
            }
            // It has a folder that every user shares, so it's for nobody in particular.
            Action::RunInstaller { url, users } if users.is_empty() => {
                managers::install_homebrew(chroot, self.resolved, url)
            }
            Action::RunInstaller { url, users } => {
                user_tools::run_installer(chroot, self.resolved, users, url)
            }
            Action::InstallWithMise { tools, users } => {
                user_tools::install_with_mise(chroot, self.resolved, users, tools)
            }
            Action::InstallTool { recipe, users } => {
                user_tools::install(chroot, self.resolved, users, recipe)
            }
            Action::InstallBootloader { .. } => self.install_bootloader(),
            Action::CreateUser { name, password, .. } => self.create_user(name, *password),
            Action::JoinGroups { user, groups } => users::join_groups(chroot, user, groups),
            Action::EnableServices { services } => {
                init::backend(self.resolved.target.distro, self.resolved.init)?
                    .enable(chroot, &names(services))
            }
            Action::DisableServices { services } => {
                init::backend(self.resolved.target.distro, self.resolved.init)?
                    .disable(chroot, &names(services))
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
                if self.account(owner).is_some() {
                    return chroot.write_for_user(owner, destination, &mode, contents);
                }
                // A system account may have no group of the same name.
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
            Action::CloneRepository { url, users } => {
                dotfiles::install_neovim_setup(chroot, users, url)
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
            Action::WriteState => self.finish(),
            // Refused before the first step.
            _ => Err(Failure::problem(
                "not_supported_yet",
                format!("This step can't run yet: {}.", step.description),
            )),
        }
    }

    fn restore(&mut self, step: &Step) -> Result<(), Failure> {
        match &step.action {
            Action::CreateImage { .. } => self.storage.attach_image(),
            Action::Partition { .. } => self.storage.find_partitions(),
            Action::Raid { .. } => self.storage.assemble(),
            Action::Encrypt { .. } => self.storage.open(),
            Action::CreateVolumes { .. } => self.storage.activate_volumes(),
            Action::Mount => {
                self.storage.mount()?;
                match self.resolved.target.distro {
                    DistroName::Arch => system::unlock_packages(self.chroot),
                    _ => Ok(()),
                }
            }
            Action::CreateUser { name, .. } => self.open_home(name),
            Action::Unmount => self.storage.release(),
            Action::WriteState => {
                // The one from before was never shown.
                self.add_recovery_key()?;
                self.look_at_git()
            }
            _ => Ok(()),
        }
    }

    fn remember_partitions(&self, journal: &mut Journal) {
        self.storage.remember_partitions(journal);
    }

    fn has_partitions_of(&self, journal: &Journal) -> bool {
        self.storage.has_partitions_of(journal)
    }

    fn release(&mut self) -> Result<(), Failure> {
        self.storage.release()
    }
}

/// Returns the ways in the config to unlock the disk besides its passphrase.
fn unlock(resolved: &Resolved, secrets: &Secrets) -> Unlock {
    let Some(encryption) = &resolved.config.encryption else {
        return Unlock::default();
    };
    let methods = encryption.unlock.as_deref().unwrap_or_default();
    let keyfile = encryption.keyfile.as_ref();
    let keyfile = keyfile.filter(|_| methods.contains(&UnlockMethod::Keyfile));
    Unlock {
        keyfile: keyfile.and_then(|keyfile| secrets.get(keyfile).map(str::to_owned)),
        methods: methods.to_vec(),
        encrypts_boot: encryption.encrypted_boot == Some(true),
        encrypts_homes: encrypts_homes(resolved),
    }
}

fn encrypts_homes(resolved: &Resolved) -> bool {
    let encryption = resolved.config.encryption.as_ref();
    encryption.and_then(|encryption| encryption.home) == Some(HomeEncryption::Fscrypt)
}

/// Returns a new random key that can be typed: 8 groups of 8 letters, which are in the same place on
/// most keyboards.
fn recovery_key() -> Result<String, Failure> {
    const LETTERS: [u8; 16] = *b"cbdefghijklnrtuv";
    let mut random = [0; 32];
    let read = fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut random));
    read.map_err(|error| {
        let message = format!("Couldn't create a recovery key: {error}.");
        Failure::problem("no_recovery_key", message)
    })?;
    let groups: Vec<String> = random
        .chunks(4)
        .map(|bytes| {
            let halves = bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
            halves
                .map(|half| char::from(LETTERS[usize::from(half)]))
                .collect()
        })
        .collect();
    let key = groups.join("-");
    secret::never_show([key.clone()]);
    Ok(key)
}

/// Borrows each of `items` as a `&str`, the form the init backends take.
fn names(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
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
