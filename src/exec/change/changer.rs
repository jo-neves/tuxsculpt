//! Does the steps of a change on the running system.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use sha2::{Digest, Sha256};

use super::record::{Originals, Record};
use crate::{
    config::{
        Config,
        system::{DistroName, Init},
    },
    exec::{
        Failure,
        command::{Cmd, Runner as _},
        command::{Files, Written},
        journal::Journal,
        preflight::{self, LookUp},
        session::Work,
        state::{State, with_digests},
        target::{
            self, Installer, apple, apt,
            chroot::Chroot,
            desktop, fedora,
            graphics::NVIDIA_FILES,
            init::{self, is_enabled},
            inventory, kernel, snapshots, theme, upgrade, users,
        },
        tracked::{Tracked, copy, digest, exists},
    },
    plan::{
        Action, COMPILED_KERNEL, Change, GIT_STEP, Manager, Plan, Step, takes_snapshots,
        uses_timeshift,
    },
    resolve::GraphicsDriver,
    text::hex,
};

/// The menu that Limine reads when it's started from the fallback slot.
const LIMINE_FALLBACK_MENU: &str = "/boot/efi/EFI/BOOT/limine.conf";

pub(super) struct Changer<'a> {
    pub(super) installer: Installer<'a>,
    pub(super) tracked: &'a Tracked<'a>,
    pub(super) change: &'a Change,
    /// The system's root folder.
    pub(super) root: &'a Path,
    pub(super) record: Record,
    /// For undoing: the state to go back to, and the files as they were.
    pub(super) goal: Option<(State, Originals)>,
    pub(super) look_up: LookUp,
}

impl Changer<'_> {
    fn chroot(&self) -> Chroot<'_> {
        Chroot {
            runner: self.tracked,
        }
    }

    fn distro(&self) -> DistroName {
        self.change.resolved.target.distro
    }

    fn sets_up_git(&self) -> bool {
        let steps = &self.change.plan.steps;
        steps.iter().any(|step| step.id == GIT_STEP)
    }

    fn save(&self) -> Result<(), Failure> {
        self.record
            .save(self.root)
            .map_err(|error| not_saved(&error))
    }

    /// Remembers what's there before the change, unless an interrupted run already did.
    fn look_around(&mut self) -> Result<(), Failure> {
        if self.record.software.is_none() {
            let software = inventory::software(self.chroot(), &self.change.resolved)?;
            self.record.software = Some(software);
            self.save()?;
        }
        Ok(())
    }

    fn take_snapshot(&mut self) -> Result<(), Failure> {
        let description = format!("Before tuxsculpt change {}", self.record.number);
        self.record.snapshot = Some(snapshots::take(self.chroot(), &description, None)?);
        self.save()
    }

    /// Copies `/boot`, with the EFI partition in it. It can be on partitions without snapshots.
    fn back_up_boot(&self) -> Result<(), Failure> {
        let copy = self.boot_copy(self.record.number);
        let run = |program, args: &[&str]| self.chroot().run(program, args.iter().copied());
        run("rm", &["--recursive", "--force", "--", &copy])?;
        run("cp", &["--archive", "--", "/boot", &copy]).map(|_| ())
    }

    fn boot_copy(&self, number: u32) -> String {
        Record::folder(self.root, number)
            .join("boot")
            .display()
            .to_string()
    }

    fn turn_off(&mut self, services: &[String]) -> Result<(), Failure> {
        let backend = init::backend(self.distro(), self.change.resolved.init)?;
        let enabled = backend.enabled(self.chroot())?;
        let on: Vec<_> = services
            .iter()
            .filter(|service| is_enabled(&enabled, service))
            .cloned()
            .collect();
        // First, so that undoing also works when this fails.
        for service in &on {
            if !self.record.turned_off.contains(service) {
                self.record.turned_off.push(service.clone());
            }
        }
        self.save()?;
        if on.is_empty() {
            return Ok(());
        }
        let names: Vec<_> = on.iter().map(String::as_str).collect();
        backend.disable(self.chroot(), &names)
    }

    /// Turns off what sets the clock, when the config says so and it was on before. It's turned on by
    /// the step for the language and the time, so no step for services has it.
    fn stop_clock_sync(&mut self) -> Result<(), Failure> {
        let ntp = |config: &Config| config.locale.as_ref().and_then(|locale| locale.ntp);
        let was_on = ntp(&self.record.before.applied.config) == Some(true);
        if !was_on || ntp(&self.change.resolved.config) != Some(false) {
            return Ok(());
        }
        // Each distro has 1 of them.
        let services = ["systemd-timesyncd", "chronyd", "chrony"].map(str::to_owned);
        self.turn_off(&services)
    }

    /// Returns whether removing `packages` leaves units turned on that `tuxsculpt` turned on itself.
    /// Other distros' packages turn them off again.
    fn stops_pipewire(&self, packages: &[String]) -> bool {
        self.distro() == DistroName::Gentoo
            && self.change.resolved.init == Init::Systemd
            && packages.iter().any(|name| name == "media-video/pipewire")
    }

    /// Removes the settings of drivers that nothing needs anymore: NVIDIA's once it's gone, and the
    /// ones of a Mac's keys. The initramfs is built next, which would fail for the modules that aren't
    /// there, or keep a copy of the old settings.
    fn remove_driver_settings(&mut self) -> Result<(), Failure> {
        let resolved = &self.change.resolved;
        let has_nvidia = resolved.graphics.iter().any(GraphicsDriver::is_nvidia);
        let apple = resolved.config.apple.as_ref();
        let has_keys = apple.is_some_and(|apple| apple.fn_keys.is_some());
        let files = &self.record.before.files;
        let nvidia = NVIDIA_FILES.into_iter().filter(|_| !has_nvidia);
        let unused = nvidia
            .chain((!has_keys).then_some(apple::KEYS_FILE))
            .filter(|path| files.contains_key(*path) && !self.is_in_goal(path))
            .map(str::to_owned)
            .collect();
        self.remove_settings(unused)
    }

    /// Points every repo at the new release. Each file stays a part of the step that installed it, so
    /// that later changes keep it.
    fn renew_repos(&self) -> Result<(), Failure> {
        self.tracked.start("system.bootstrap");
        upgrade::write_repos(self.chroot(), &self.change.resolved)?;
        let steps = self.change.plan.steps.iter();
        let repos = steps.flat_map(|step| match &step.action {
            Action::PrepareUpgrade {
                repos,
                dropped_repos,
                ..
            } => [&repos[..], dropped_repos].concat(),
            _ => Vec::new(),
        });
        for repo in repos.filter(|repo| !self.record.turned_off_repos.contains(repo)) {
            self.tracked.start(&format!("repo.{repo}"));
            self.installer.renew_repo(&repo)?;
        }
        Ok(())
    }

    /// Turns off the repos in `dropped` that have nothing for the new release. The distro's tool would
    /// fail because of them, and the config doesn't ask for them.
    fn turn_off_repos(&mut self, dropped: &[String]) -> Result<(), Failure> {
        for repo in dropped {
            if !self.record.turned_off_repos.contains(repo) {
                if preflight::has_release(repo, &self.change.resolved, self.look_up) {
                    continue;
                }
                self.record.turned_off_repos.push(repo.clone());
                self.save()?;
            }
            self.tracked.start(&format!("repo.{repo}"));
            self.installer.turn_off_repo(repo)?;
        }
        Ok(())
    }

    /// Installs the updates of every package, which an upgrade starts with.
    fn update(&self) -> Result<(), Failure> {
        let before = &self.record.before.applied.config;
        if let Some(release) = moved_ubuntu(before, &self.change.plan, self.look_up)
            && !has_mirrors(before)
        {
            self.tracked.start("system.bootstrap");
            apt::use_old_releases(self.chroot(), &release)?;
        }
        upgrade::update(self.chroot(), self.distro())
    }

    fn prepare_upgrade(&mut self, dropped: &[String]) -> Result<(), Failure> {
        self.turn_off_repos(dropped)?;
        // Ubuntu's own tool has to start from the old repos, and dnf's fit every release.
        if matches!(self.distro(), DistroName::Debian | DistroName::Alpine) {
            self.renew_repos()?;
        }
        upgrade::prepare(self.chroot(), &self.change.resolved)
    }

    fn upgrade(&mut self, release: &str) -> Result<(), Failure> {
        let distro = self.distro();
        if distro == DistroName::Fedora {
            return upgrade::install(self.chroot(), distro);
        }
        // First, because after a failure nothing says which packages are new.
        self.record.has_new_release = true;
        self.save()?;
        if distro == DistroName::Ubuntu {
            if !upgrade::is_installed(self.root, release) {
                apt::run_ubuntu_upgrade(self.chroot())?;
            }
            self.renew_repos()?;
            upgrade::update(self.chroot(), distro)?;
        } else {
            upgrade::install(self.chroot(), distro)?;
        }
        if upgrade::is_installed(self.root, release) {
            return Ok(());
        }
        let message = format!("The upgrade ended, and the system still isn't {distro} {release}.");
        Err(Failure::problem("upgrade_not_installed", message))
    }

    /// Protects the bootloader that another system has in the fallback slot. Limine's menu next to it
    /// shows that it's this system's own.
    fn keep_fallback(&self) -> Result<(), Failure> {
        if self.record.before.files.contains_key(LIMINE_FALLBACK_MENU) {
            return Ok(());
        }
        self.installer.keep_fallback()
    }

    fn install_bootloader(&mut self, step: &Step) -> Result<(), Failure> {
        let boot = self.record.before.applied.config.boot.as_ref();
        if boot.and_then(|boot| boot.loader) != Some(self.change.resolved.loader) {
            self.installer.clear_fallback()?;
        }
        // Writing the menu again belongs to the same step.
        self.tracked.start("boot.install");
        self.installer.perform(step)
    }

    fn restore_files(&self, paths: &[String]) -> Result<(), Failure> {
        let originals = self.goal.as_ref().map(|(_, originals)| originals);
        for path in paths {
            let original = originals.and_then(|originals| originals.get(path));
            let current = self.tracked.path(path);
            let result = self.tracked.keep(path).and_then(|()| match original {
                Some(Some(original)) => copy(original, &current),
                Some(None) if exists(&current) => fs::remove_file(&current),
                _ => Ok(()),
            });
            result.map_err(|error| {
                let message = format!("Couldn't put back {path}: {error}.");
                Failure::problem("file_not_restored", message)
            })?;
        }
        Ok(())
    }

    fn restore_snapshot(&self, number: u32) -> Result<(), Failure> {
        let record = Record::read(self.root, number).map_err(|error| unreadable(number, &error))?;
        let Some(before) = record.snapshot else {
            let message = format!("Change {number} has no snapshot.");
            return Err(Failure::problem("no_snapshot", message));
        };
        snapshots::go_back(self.chroot(), self.root, before, record.snapshot_after)?;
        let copied = PathBuf::from(self.boot_copy(number));
        let restored = restore_folder(&copied, &self.root.join("boot"));
        restored.map_err(|error| {
            let message = format!("Couldn't put back the files that start the system: {error}.");
            Failure::problem("boot_not_restored", message)
        })?;
        // The accounts stay as they are, but a shell that came later is gone.
        users::replace_missing_shells(self.chroot(), self.distro())
    }

    /// Returns the files that no step of the new setup writes, by their paths.
    fn unused_files(&self) -> Vec<String> {
        let files = self.record.before.files.keys();
        let unused = files.filter(|path| {
            self.writers(path).is_empty() && !self.is_in_goal(path) && !self.is_of_kept_user(path)
        });
        unused.cloned().collect()
    }

    fn is_in_goal(&self, path: &str) -> bool {
        let goal = self.goal.as_ref();
        goal.is_some_and(|(state, _)| state.files.contains_key(path))
    }

    /// Returns the steps that still write a file that was there before the change, including ones
    /// that took it over.
    fn writers(&self, path: &str) -> BTreeSet<String> {
        let written = self.tracked.files();
        let has = |steps: &[Step], id: &str| steps.iter().any(|step| step.id == id);
        let old = self.record.before.files.get(path);
        let old = old.into_iter().flat_map(|file| &file.steps);
        let still = old.filter(|id| {
            let wrote = written
                .get(path)
                .is_some_and(|file| file.steps.contains(*id));
            if has(&self.change.plan.steps, id) {
                return wrote;
            }
            // Repos and users stay when the config leaves them out.
            has(&self.change.complete.steps, id)
                || id.starts_with("repo.")
                || id.starts_with("users.")
        });
        let writers = written.get(path).into_iter().flat_map(|file| &file.steps);
        let new = writers.filter(|id| has(&self.change.complete.steps, id));
        still.chain(new).cloned().collect()
    }

    /// Returns whether a file is in the home of a user who isn't in the config anymore.
    fn is_of_kept_user(&self, path: &str) -> bool {
        let home = path.strip_prefix("/home/");
        let Some(name) = home.and_then(|home| home.split('/').next()) else {
            return false;
        };
        let users = self.change.resolved.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        !accounts
            .into_iter()
            .flatten()
            .any(|account| account.name.as_str() == name)
    }

    /// Removes the downloaded releases that nothing asks for anymore.
    fn remove_releases(&self) -> Result<(), Failure> {
        let before = releases(&self.record.before.applied.steps);
        let mut had: BTreeSet<_> = before.map(str::to_owned).collect();
        // A change that didn't finish isn't in the state, but may have unpacked one.
        for number in self
            .record
            .undoes
            .into_iter()
            .flat_map(|first| first..self.record.number)
        {
            let undone =
                Record::read(self.root, number).map_err(|error| unreadable(number, &error))?;
            had.extend(releases(&undone.after.steps).map(str::to_owned));
        }
        let wanted: BTreeSet<_> = releases(&self.change.complete.steps).collect();
        had.iter()
            .filter(|url| !wanted.contains(url.as_str()))
            .try_for_each(|url| target::releases::remove(self.chroot(), self.distro(), url))
    }

    fn remove_old_settings(&mut self) -> Result<(), Failure> {
        self.remove_releases()?;
        let unused = self.unused_files();
        let has_dconf = unused
            .iter()
            .any(|path| path.starts_with(theme::DCONF_FOLDER));
        let has_keys = unused.iter().any(|path| path == apple::KEYS_FILE);
        self.remove_settings(unused)?;
        if has_dconf {
            theme::update_dconf(self.chroot())?;
        }
        // On other computers, the step for the bootloader did it.
        if has_keys && self.change.resolved.is_apple_silicon() {
            apple::update_asahi_initramfs(self.chroot())?;
        }
        Ok(())
    }

    /// Removes files that were written before, unless someone edited them.
    fn remove_settings(&mut self, unused: Vec<String>) -> Result<(), Failure> {
        for path in unused {
            let file = &self.record.before.files[&path];
            let current = self.tracked.path(&path);
            if path == theme::ENVIRONMENT && !file.is_new && exists(&current) {
                theme::remove_qt_theme(self.chroot())?;
                continue;
            }
            // Something else's file, which was there before tuxsculpt wrote it.
            if !file.is_new || !exists(&current) {
                continue;
            }
            if digest(&current).as_deref() != Some(file.digest.as_str()) {
                tracing::warn!(path, "Kept a file that was edited");
                if !self.record.kept.contains(&path) {
                    self.record.kept.push(path);
                }
                continue;
            }
            let removed = self
                .tracked
                .keep(&path)
                .and_then(|()| fs::remove_file(&current));
            removed.map_err(|error| {
                let message = format!("Couldn't remove {path}: {error}.");
                Failure::problem("file_not_removed", message)
            })?;
        }
        self.save()
    }

    /// Returns every file that `tuxsculpt` wrote, as it is after the change.
    fn files(&self) -> Files {
        let written = with_digests(self.tracked.files(), |path| self.tracked.path(path));
        if let Some((goal, originals)) = &self.goal {
            let mut files = goal.files.clone();
            // The rest is what it was, with the digest it had.
            let again = written
                .into_iter()
                .filter(|(path, _)| !originals.contains_key(path));
            for (path, file) in again {
                let is_new = files.get(&path).map_or(file.is_new, |old| old.is_new);
                files.insert(path, Written { is_new, ..file });
            }
            return files;
        }
        let mut files = self.record.before.files.clone();
        let unused = self.unused_files();
        for path in &unused {
            files.remove(path);
        }
        // One of those can have other people's lines, and was only written to take ours out.
        let written = written
            .into_iter()
            .filter(|(path, _)| !unused.contains(path));
        for (path, mut file) in written {
            if let Some(old) = files.get(&path) {
                file.steps.extend(self.writers(&path));
                file.is_new = old.is_new;
            }
            files.insert(path, file);
        }
        // Some are gone on purpose, such as the menu entry of a kernel that was removed.
        for path in self.tracked.files().keys() {
            if !exists(&self.tracked.path(path)) {
                files.remove(path);
            }
        }
        files
    }

    /// Records what the system is now. The change is finished once that's saved.
    fn finish(&mut self) -> Result<(), Failure> {
        self.installer.restore_fallback()?;
        if self.distro() == DistroName::Fedora {
            self.label_files()?;
        }
        let versions = inventory::versions(self.chroot(), self.distro())?;
        self.record.versions = Some(hex(&Sha256::digest(versions)));
        // The change may have removed Snapper.
        let can_take = takes_snapshots(&self.change.applied.config);
        if can_take && self.record.snapshot.is_some() && self.record.snapshot_after.is_none() {
            let description = format!("After tuxsculpt change {}", self.record.number);
            let taken = snapshots::take(self.chroot(), &description, self.record.snapshot)?;
            self.record.snapshot_after = Some(taken);
        }
        self.save()?;

        let number = self.record.number;
        let mut state = self.record.before.clone();
        state.files = self.files();
        let now = inventory::software(self.chroot(), &self.change.resolved)?;
        if let Some(before) = &self.record.software {
            state.software = state.software.after_change(before, &now);
        }
        state.applied = self.change.applied.clone();
        // Going back to before a migration makes it necessary again.
        state.catalog_version = self
            .goal
            .as_ref()
            .map_or(self.record.catalog_version, |(goal, _)| {
                goal.catalog_version
            });
        state.changed = Some(Timestamp::now());
        state.last_change = number;
        match self.record.undoes {
            Some(first) => state.changes.retain(|other| *other < first),
            None => state.changes.push(number),
        }
        state.save(self.root).map_err(|error| not_saved(&error))?;
        // Only the last change can use its copy.
        for other in 1..number {
            let copy = Record::folder(self.root, other).join("boot");
            if let Err(error) = remove_folder(&copy) {
                tracing::warn!(%error, copy = %copy.display(), "Couldn't remove an old copy");
            }
        }
        Ok(())
    }

    /// Gives the files that were written the labels that `SELinux` expects.
    fn label_files(&self) -> Result<(), Failure> {
        let files = self.tracked.files();
        let written = files.keys().filter(|path| exists(&self.tracked.path(path)));
        let paths: Vec<_> = written.map(String::as_str).collect();
        if paths.is_empty() {
            return Ok(());
        }
        let label = Cmd::new("restorecon", ["--"].into_iter().chain(paths));
        self.tracked.run(&label).map(|_| ())
    }
}

/// Returns the release of Ubuntu that `plan` upgrades from, if Ubuntu moved its packages.
pub(super) fn moved_ubuntu(before: &Config, plan: &Plan, look_up: LookUp) -> Option<String> {
    let distro = before.distro.as_ref()?;
    let mut steps = plan.steps.iter();
    let is_upgrade = steps.any(|step| matches!(step.action, Action::PrepareUpgrade { .. }));
    if distro.name != Some(DistroName::Ubuntu) || !is_upgrade {
        return None;
    }
    let release = distro.release.as_ref()?;
    let index = apt::old_release_index(release)?;
    (look_up(&index) == Some(true)).then(|| release.clone())
}

/// Returns whether a config chose mirrors for the distro's own packages.
pub(super) fn has_mirrors(config: &Config) -> bool {
    let distro = config.distro.as_ref();
    let mirrors = distro.and_then(|distro| distro.mirrors.as_ref());
    mirrors.is_some_and(|mirrors| !mirrors.is_empty())
}

impl Work for Changer<'_> {
    fn perform(&mut self, step: &Step) -> Result<(), Failure> {
        match &step.action {
            Action::Check => {
                self.look_around()?;
                self.keep_fallback()
            }
            Action::TakeSnapshot => self.take_snapshot(),
            Action::BackUpBoot => self.back_up_boot(),
            Action::DisableServices { services } => self.turn_off(services),
            Action::RemovePackages { manager, packages } => {
                if *manager == Manager::Flatpak {
                    return inventory::remove_flatpaks(self.chroot(), packages);
                }
                if self.stops_pipewire(packages) {
                    desktop::stop_pipewire(self.chroot())?;
                }
                let wanted = self.installer.wanted_packages();
                let is_compiled = |name: &&String| *name == COMPILED_KERNEL;
                if packages.iter().any(|name| is_compiled(&name)) {
                    kernel::remove(self.chroot(), self.distro())?;
                }
                let packages = packages.iter().filter(|name| !is_compiled(name));
                let packages: Vec<_> = packages.cloned().collect();
                inventory::remove(self.chroot(), self.distro(), &packages, &wanted)?;
                users::replace_missing_shells(self.chroot(), self.distro())
            }
            Action::Configure { section, .. } if section == "locale" => {
                self.stop_clock_sync()?;
                self.installer.perform(step)
            }
            Action::InstallBootloader { .. } => {
                self.remove_driver_settings()?;
                self.installer.use_running(&self.record.before.layout)?;
                self.install_bootloader(step)
            }
            Action::Configure { section, .. } if section == "boot" => {
                self.installer.use_running(&self.record.before.layout)?;
                self.installer.perform(step)
            }
            Action::Configure { section, .. }
                if section == "snapshots" && uses_timeshift(&self.change.applied.config) =>
            {
                self.installer.use_running(&self.record.before.layout)?;
                self.installer.perform(step)
            }
            Action::UpdateSystem => self.update(),
            Action::PrepareUpgrade { dropped_repos, .. } => self.prepare_upgrade(dropped_repos),
            Action::UpgradeSystem { release, .. } => self.upgrade(release),
            // The change only gets here after the restart.
            Action::Restart => Ok(()),
            Action::CancelUpgrade => fedora::cancel_upgrade(self.chroot()),
            Action::RestoreFiles { paths } => self.restore_files(paths),
            Action::RestoreSnapshot { change } => self.restore_snapshot(*change),
            Action::RemoveOldSettings => self.remove_old_settings(),
            Action::WriteState => {
                if self.sets_up_git() {
                    self.installer.look_at_git()?;
                }
                self.finish()
            }
            _ => self.installer.perform(step),
        }
    }

    fn restore(&mut self, _step: &Step) -> Result<(), Failure> {
        Ok(())
    }

    fn release(&mut self) -> Result<(), Failure> {
        Ok(())
    }

    fn remember_partitions(&self, _journal: &mut Journal) {}

    fn has_partitions_of(&self, _journal: &Journal) -> bool {
        true
    }
}

/// Returns the addresses of the releases that the steps download.
fn releases(steps: &[Step]) -> impl Iterator<Item = &str> {
    steps.iter().filter_map(|step| match &step.action {
        Action::InstallRelease { url, .. } => Some(url.as_str()),
        _ => None,
    })
}

pub(super) fn unreadable(number: u32, error: &io::Error) -> Failure {
    let message = format!("Couldn't read what change {number} did: {error}.");
    Failure::problem("invalid_change", message)
}

fn not_saved(error: &io::Error) -> Failure {
    let message = format!("Couldn't save what was changed: {error}.");
    Failure::problem("state_not_saved", message)
}

/// Removes a folder, if it's there.
fn remove_folder(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Makes `to` the same as the copy in `from`. Removes first, because boot partitions are small.
fn restore_folder(from: &Path, to: &Path) -> io::Result<()> {
    // Before anything is removed, because without a copy nothing could be put back.
    let originals = fs::read_dir(from)?;
    for entry in fs::read_dir(to)? {
        let entry = entry?;
        let original = from.join(entry.file_name());
        // Mount points can't be removed, and are always in the copy.
        if exists(&original) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    for entry in originals {
        let (entry, target) = entry.map(|entry| {
            let target = to.join(entry.file_name());
            (entry, target)
        })?;
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&target)?;
            restore_folder(&entry.path(), &target)?;
        } else if fs::read(&target).ok() != Some(fs::read(entry.path())?) {
            copy(&entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use super::*;

    #[test]
    fn a_restored_folder_is_like_its_copy() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("copy"), root.path().join("boot"));
        let write = |folder: &Path, name: &str, text: &str| {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        for (name, text) in [("vmlinuz", "old"), ("efi/loader.conf", "old"), ("gone", "")] {
            write(&from, name, text);
        }
        write(&to, "vmlinuz", "new");
        write(&to, "efi/loader.conf", "new");
        write(&to, "efi/limine/limine.conf", "new");
        write(&to, "initramfs", "new");
        // It can be a mount point, which can't be removed.
        let efi = fs::metadata(to.join("efi")).unwrap().ino();

        restore_folder(&from, &to).unwrap();
        let read = |name: &str| fs::read_to_string(to.join(name)).ok();
        assert_eq!(read("vmlinuz").unwrap(), "old");
        assert_eq!(read("efi/loader.conf").unwrap(), "old");
        assert_eq!(read("gone").unwrap(), "");
        assert!(!to.join("efi/limine").exists() && !to.join("initramfs").exists());
        assert_eq!(fs::metadata(to.join("efi")).unwrap().ino(), efi);

        restore_folder(&root.path().join("missing"), &to).unwrap_err();
        assert_eq!(read("vmlinuz").unwrap(), "old");
    }
}
