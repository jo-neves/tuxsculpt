//! Repairs installed systems that don't start, from another system such as the live ISO.

mod check;
mod fstab;
pub(super) mod interrupted;
pub(super) mod kept;
pub(super) mod mount;
pub(crate) mod repair;

use std::{
    env,
    fs::{self, File},
    io::{self, Read as _},
    path::Path,
    process::{Command, ExitStatus},
};

use serde::Serialize;
use serde_json::json;

use self::{
    check::Facts,
    fstab::Entry,
    mount::{Access, Mounts},
    repair::{OPEN_SOURCE_GRAPHICS, Repair},
};
use super::{
    CONFIRM, FOLDER, Failure, MISSING_SECRET, Reason, Stop, TARGET,
    cancel::Cancel,
    command::{Cmd, Runner, System, hide_secrets},
    devices::{self, Device},
    needs_root, no_signals, preflight, prepare, records,
    state::State,
    target::{EFI_VARIABLES, Installer, chroot::Chroot, fedora, graphics::NVIDIA_FILES},
};
use crate::{
    config::{Config, system::DistroName},
    detect::linux,
    diagnostic::Diagnostic,
    plan::{Mode, Plan},
    readiness::Secrets,
    record::log,
    resolve::{Resolved, resolve},
};

/// Where a system is mounted while it's only looked at.
pub(super) const LOOK: &str = "/run/tuxsculpt/rescue";
/// The code of a BIOS bootloader at the start of the disk. The partition table comes after it.
const BOOT_CODE_BYTES: usize = 440;
/// Where the root folder is on btrfs: the filesystem itself, and the usual names of its subvolume.
const ROOT_SUBVOLUMES: [Option<&str>; 4] = [None, Some("@"), Some("root"), Some("@rootfs")];

/// Something that repairs a system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Fix {
    /// Go back to before the last change.
    Undo,
    /// Replace NVIDIA's driver.
    OpenSourceGraphics,
    /// Replace the compiled kernel with the distro's own.
    FallbackKernel,
    /// Build the initramfs again.
    Initramfs,
    /// Install the bootloader again.
    Bootloader,
}

impl Fix {
    /// Returns its name on the command line.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::OpenSourceGraphics => "open-source-graphics",
            Self::FallbackKernel => "fallback-kernel",
            Self::Initramfs => "initramfs",
            Self::Bootloader => "bootloader",
        }
    }
}

/// An installed system, and what's wrong with it.
#[derive(Debug, Serialize)]
pub(crate) struct FoundSystem {
    /// The partition with its root folder.
    pub(crate) device: String,
    pub(crate) name: String,
    /// Whether `tuxsculpt` installed it.
    pub(crate) managed: bool,
    pub(crate) problems: Vec<Diagnostic>,
    /// What can be done about them.
    pub(crate) fixes: Vec<Fix>,
}

/// What's on the disks of this computer.
#[derive(Debug, Serialize)]
pub(crate) struct Survey {
    pub(crate) systems: Vec<FoundSystem>,
    /// Encrypted partitions that couldn't be looked into.
    pub(crate) locked: Vec<String>,
}

/// A repaired system.
#[derive(Debug, Serialize)]
pub(crate) struct Repaired {
    pub(crate) device: String,
    pub(crate) fixed: Vec<Fix>,
    /// What's still wrong.
    pub(crate) problems: Vec<Diagnostic>,
}

/// An installed system on a disk.
struct Installation {
    /// The partition, which may be encrypted.
    device: Device,
    subvolume: Option<&'static str>,
    /// What the system calls its unlocked disk.
    volume: Option<String>,
    distro: Option<DistroName>,
    fstab: Vec<Entry>,
    crypttab: String,
    found: FoundSystem,
}

/// Finds the installed systems and what's wrong with them. Changes nothing on the disks.
pub(crate) fn look(secrets: &Secrets, passphrase: &str) -> Result<Survey, Stop> {
    let _lock = start("Looking for installed systems needs root access.")?;
    let system = system()?;
    let (found, locked) =
        survey(&system, Path::new(LOOK), secrets.by_name(passphrase)).map_err(stop)?;
    Ok(Survey {
        systems: found.into_iter().map(|system| system.found).collect(),
        locked,
    })
}

/// Repairs the system on `device`, or the only one there is. Fixes run in the order that needs the
/// least work twice, whatever the order in `fixes`.
pub(crate) fn fix(
    device: Option<&str>,
    fixes: &[Fix],
    agreed: bool,
    secrets: &Secrets,
    passphrase: &str,
) -> Result<Repaired, Stop> {
    let _lock = start("Repairing a system needs root access.")?;
    let system = system()?;
    let passphrase = secrets.by_name(passphrase);
    let installation = choose(&system, device, passphrase)?;
    let order = [
        Fix::Undo,
        Fix::OpenSourceGraphics,
        Fix::FallbackKernel,
        Fix::Initramfs,
        Fix::Bootloader,
    ];
    let fixes: Vec<_> = order
        .into_iter()
        .filter(|fix| fixes.contains(fix))
        .collect();
    if let Some(fix) = fixes
        .iter()
        .find(|fix| !installation.found.fixes.contains(fix))
    {
        let message = format!(
            "\"{}\" can't be used for {}.",
            fix.name(),
            installation.found.name
        );
        let names: Vec<_> = installation
            .found
            .fixes
            .iter()
            .map(|fix| fix.name())
            .collect();
        let advice = if names.is_empty() {
            "Use \"tuxsculpt rescue --shell\" to repair it by hand.".to_owned()
        } else {
            format!("Use one of these: {}.", names.join(", "))
        };
        let problem = Diagnostic::general("fix_unavailable", message).fix(advice);
        return Err(Stop::new(Reason::InvalidConfig, vec![problem]));
    }
    if !agreed {
        let message = format!(
            "This changes how {} on {} starts.",
            installation.found.name, installation.found.device
        );
        let problem = Diagnostic::general("needs_confirmation", message);
        return Err(Stop::new(
            Reason::NeedsConfirmation,
            vec![problem.fix(format!("If that's OK, add {CONFIRM}."))],
        ));
    }
    let mut mounts = Mounts::new(&system, TARGET);
    let result = open(
        &mut mounts,
        &system,
        &installation,
        passphrase,
        parts(&fixes),
    )
    .and_then(|()| repair(&system, &system.cancel, &installation, &fixes, secrets));
    let result = result.and(mounts.release());
    result.map_err(|failure| {
        let mut stop = stop(failure);
        for problem in &mut stop.problems {
            let log = Path::new(FOLDER).join(log::FILE_NAME);
            let details = format!("The details are in {}.", log.display());
            problem.fix.get_or_insert(details);
        }
        stop
    })?;
    // Looks again, so that a fix that didn't help isn't reported as one that did.
    let device = installation.found.device;
    let again = choose(&system, Some(&device), passphrase)?;
    Ok(Repaired {
        device,
        fixed: fixes,
        problems: again.found.problems,
    })
}

/// Opens a shell inside the system on `device`, or the only one there is. Returns its exit status.
pub(crate) fn shell(
    device: Option<&str>,
    secrets: &Secrets,
    passphrase: &str,
) -> Result<ExitStatus, Stop> {
    let _lock = start("Opening another system needs root access.")?;
    let system = system()?;
    let passphrase = secrets.by_name(passphrase);
    let installation = choose(&system, device, passphrase)?;
    let mut mounts = Mounts::new(&system, TARGET);
    let parts = Entry::can_have_changes;
    let result = open(&mut mounts, &system, &installation, passphrase, parts).and_then(|()| {
        eprintln!(
            "This is a shell inside {} on {}. Leave it with \"exit\".",
            installation.found.name, installation.found.device
        );
        let mut shell = Command::new("arch-chroot");
        shell.arg(TARGET);
        // Whatever the shell starts would see the passphrase too.
        hide_secrets(&mut shell, env::vars_os().map(|(name, _)| name));
        shell.status().map_err(|error| {
            let message = format!("Couldn't open a shell: {error}.");
            Failure::problem("rescue_failed", message)
        })
    });
    let released = mounts.release();
    result
        .and_then(|status| released.map(|()| status))
        .map_err(stop)
}

/// Makes sure nothing else is changing a system.
fn start(needs: &str) -> Result<super::lock::Lock, Stop> {
    if !preflight::is_root() {
        return Err(Stop::not_ready(needs_root(needs)));
    }
    let lock = prepare()?;
    if let Err(error) = log::add_folder(Path::new(FOLDER)) {
        eprintln!("Couldn't create a log in {FOLDER}: {error}. The rescue continues without it.");
    }
    Ok(lock)
}

fn system() -> Result<System, Stop> {
    let cancel = Cancel::on_signals().map_err(|error| no_signals(&error))?;
    Ok(System { cancel })
}

fn stop(failure: Failure) -> Stop {
    let reason = match failure {
        Failure::Cancelled => Reason::Cancelled,
        Failure::Problem(_) => Reason::Failed,
    };
    Stop::new(reason, vec![failure.into_diagnostic()])
}

/// Returns the system on `device`, or the only one there is.
fn choose(
    runner: &dyn Runner,
    device: Option<&str>,
    passphrase: Option<&str>,
) -> Result<Installation, Stop> {
    let (mut systems, locked) = survey(runner, Path::new(LOOK), passphrase).map_err(stop)?;
    if let Some(device) = device {
        // Names like /dev/disk/by-id/… are links.
        let real = fs::canonicalize(device);
        systems.retain(|system| {
            system.found.device == device
                || real
                    .as_ref()
                    .is_ok_and(|real| *real == Path::new(&system.found.device))
        });
    }
    if systems.len() > 1 {
        let names = systems
            .iter()
            .map(|system| format!("{} ({})", system.found.device, system.found.name));
        let names: Vec<_> = names.collect();
        let message = format!("There's more than 1 system: {}.", names.join(", "));
        let problem = Diagnostic::general("several_systems", message);
        return Err(Stop::new(
            Reason::InvalidConfig,
            vec![problem.fix("Choose one with \"--system\", such as \"--system /dev/sda2\".")],
        ));
    }
    systems.pop().ok_or_else(|| {
        if locked.is_empty() {
            let message = "No installed Linux was found.".to_owned();
            let problem = Diagnostic::general("no_system", message);
            return Stop::not_ready(
                problem
                    .fix("Check that its disk is connected. \"tuxsculpt detect\" lists the disks."),
            );
        }
        let message = format!("These disks are encrypted: {}.", locked.join(", "));
        Stop::new(
            Reason::NeedsConfirmation,
            vec![Diagnostic::general(MISSING_SECRET, message)],
        )
    })
}

/// Looks for systems on every filesystem that isn't in use. Also returns the encrypted partitions
/// that the passphrase doesn't unlock.
fn survey(
    runner: &dyn Runner,
    folder: &Path,
    passphrase: Option<&str>,
) -> Result<(Vec<Installation>, Vec<String>), Failure> {
    let devices = devices::list(runner)?;
    let firmware_entries = if Path::new(EFI_VARIABLES).exists() {
        runner.run(&Cmd::new("efibootmgr", ["--verbose"])).ok()
    } else {
        None
    };
    // One that's open is in use, and what's inside comes next in the list.
    let is_closed = |device: &Device| {
        let mut after = devices.iter().skip_while(|other| *other != device);
        device.is_locked() && after.nth(1).is_none_or(|next| next.kind != "crypt")
    };
    let (mut systems, mut locked) = (Vec::new(), Vec::new());
    for device in &devices {
        if !device.is_locked() && !device.may_have_system() {
            continue;
        }
        if device.is_locked() && !is_closed(device) {
            continue;
        }
        let mount = folder.display().to_string();
        let mut mounts = Mounts::new(runner, &mount);
        let mut inside = device.clone();
        if device.is_locked() {
            let unlocked = passphrase
                .map(|passphrase| mounts.unlock(device, None, passphrase, Access::ReadOnly));
            match unlocked {
                Some(Ok(unlocked)) if unlocked.may_have_system() => inside = unlocked,
                Some(Err(Failure::Cancelled)) => return Err(Failure::Cancelled),
                // Something else is in it, such as swap.
                Some(Ok(_)) => {
                    mounts.release()?;
                    continue;
                }
                Some(Err(Failure::Problem(_))) | None => {
                    locked.push(device.path.clone());
                    mounts.release()?;
                    continue;
                }
            }
        }
        let mut known = devices.clone();
        if inside != *device {
            known.push(inside.clone());
        }
        let look = Look {
            runner,
            folder,
            devices: &known,
            has_locked: devices
                .iter()
                .any(|other| other != device && is_closed(other)),
            firmware_entries: firmware_entries.as_deref(),
        };
        let found = look.at(&mut mounts, device, &inside);
        mounts.release()?;
        match found {
            Ok(found) => systems.extend(found),
            Err(Failure::Cancelled) => return Err(Failure::Cancelled),
            // Another filesystem on the disk can be damaged.
            Err(Failure::Problem(problem)) => {
                tracing::warn!(
                    device = device.path,
                    reason = problem.message,
                    "Couldn't look"
                );
            }
        }
    }
    Ok((systems, locked))
}

/// Looks at one filesystem after another.
struct Look<'a> {
    runner: &'a dyn Runner,
    folder: &'a Path,
    devices: &'a [Device],
    has_locked: bool,
    firmware_entries: Option<&'a str>,
}

impl Look<'_> {
    /// Returns the system on `device`, whose filesystem is on `inside`, if there's one.
    fn at(
        &self,
        mounts: &mut Mounts,
        device: &Device,
        inside: &Device,
    ) -> Result<Option<Installation>, Failure> {
        let is_btrfs = inside.fstype.as_deref() == Some("btrfs");
        mounts.root(inside, None, Access::ReadOnly)?;
        let subvolume = ROOT_SUBVOLUMES
            .into_iter()
            .take(if is_btrfs { ROOT_SUBVOLUMES.len() } else { 1 })
            .find(|name| {
                let root = name.map_or(self.folder.to_owned(), |name| self.folder.join(name));
                release_file(&root).is_some()
            });
        let Some(subvolume) = subvolume else {
            return Ok(None);
        };
        if subvolume.is_some() {
            // Other subvolumes go below it.
            self.runner.run(&Cmd::new(
                "umount",
                ["--", &self.folder.display().to_string()],
            ))?;
            mounts.root(inside, subvolume, Access::ReadOnly)?;
        }
        let read = |path: &str| read_inside(self.folder, path);
        let fstab = fstab::parse(&read("etc/fstab").unwrap_or_default());
        let parts = Entry::is_part_of_system;
        mount_parts(
            mounts,
            &fstab,
            self.devices,
            inside,
            Access::ReadOnly,
            parts,
        )?;
        let release = release_file(self.folder).unwrap_or_default();
        let distro = distro(&release);
        // One that a newer version wrote can still be repaired like any other system.
        let state = State::read(self.folder).ok().flatten();
        let (has_nvidia, has_changes) = state.as_ref().map_or((false, false), |state| {
            let has_nvidia = NVIDIA_FILES
                .iter()
                .any(|file| state.files.contains_key(*file));
            (has_nvidia, !state.changes.is_empty())
        });
        let applied = state.as_ref().map(|state| &state.applied.config);
        let has_fallback = applied.is_some_and(|config| with_fallback_kernel(config).is_some());
        let mut problems = check::problems(
            self.folder,
            &Facts {
                fstab: &fstab,
                devices: self.devices,
                has_locked: self.has_locked,
                boot_code: &boot_code(&device.disk),
                firmware_entries: self.firmware_entries,
                has_nvidia,
            },
        );
        let is_known = distro.is_some();
        if !is_known {
            for problem in &mut problems {
                problem.fix = Some("Repair it with \"tuxsculpt rescue --shell\".".to_owned());
            }
        }
        let fixes = [
            (Fix::Undo, is_known && has_changes),
            (Fix::OpenSourceGraphics, is_known && has_nvidia),
            (Fix::FallbackKernel, is_known && has_fallback),
            (Fix::Initramfs, is_known),
            (Fix::Bootloader, is_known),
        ]
        .into_iter()
        .filter_map(|(fix, is_available)| is_available.then_some(fix))
        .collect();
        let found = FoundSystem {
            device: device.path.clone(),
            name: field(&release, "PRETTY_NAME").unwrap_or_else(|| "Linux".to_owned()),
            managed: state.is_some(),
            problems,
            fixes,
        };
        let crypttab = read("etc/crypttab").unwrap_or_default();
        Ok(Some(Installation {
            volume: device.is_locked().then(|| volume_name(&crypttab, device)),
            crypttab,
            device: device.clone(),
            subvolume,
            distro,
            fstab,
            found,
        }))
    }
}

/// Returns what has to be mounted for `fixes`. `tuxsculpt` takes files on a part that isn't there for
/// removed ones, and then refuses to undo a change.
fn parts(fixes: &[Fix]) -> fn(&Entry) -> bool {
    let changes = |fix: &Fix| {
        matches!(
            fix,
            Fix::Undo | Fix::OpenSourceGraphics | Fix::FallbackKernel
        )
    };
    if fixes.iter().any(changes) {
        Entry::can_have_changes
    } else {
        Entry::is_part_of_system
    }
}

/// Mounts the other filesystems that `is_needed` chooses.
fn mount_parts(
    mounts: &Mounts,
    fstab: &[Entry],
    devices: &[Device],
    root: &Device,
    access: Access,
    is_needed: fn(&Entry) -> bool,
) -> Result<(), Failure> {
    let root_source = fstab.iter().find(|entry| entry.path == "/");
    for entry in fstab.iter().filter(|entry| is_needed(entry)) {
        // Another subvolume of the same filesystem. The list may not have what's inside an unlocked
        // disk.
        let is_root = root_source.is_some_and(|root| root.source == entry.source);
        let device = if is_root {
            Some(root)
        } else {
            devices.iter().find(|device| device.is(&entry.source))
        };
        let Some(device) = device else {
            continue;
        };
        if !mounts.part(entry, device, access)? {
            tracing::warn!(path = entry.path, "Couldn't mount a part of the system");
        }
    }
    Ok(())
}

/// Mounts a system to change it, with the other filesystems that `is_needed` chooses.
fn open(
    mounts: &mut Mounts,
    runner: &dyn Runner,
    installation: &Installation,
    passphrase: Option<&str>,
    is_needed: fn(&Entry) -> bool,
) -> Result<(), Failure> {
    let mut inside = installation.device.clone();
    if let Some(volume) = &installation.volume {
        // Tools that build an initramfs look at the name, so it has to be the system's own.
        let passphrase = passphrase.unwrap_or_default();
        inside = mounts.unlock(
            &installation.device,
            Some(volume),
            passphrase,
            Access::ReadWrite,
        )?;
    }
    mounts.root(&inside, installation.subvolume, Access::ReadWrite)?;
    let devices = devices::list(runner)?;
    mount_parts(
        mounts,
        &installation.fstab,
        &devices,
        &inside,
        Access::ReadWrite,
        is_needed,
    )
}

/// Does each fix on the mounted system, and leaves it ready to start, even after a failure.
fn repair(
    runner: &dyn Runner,
    cancel: &Cancel,
    installation: &Installation,
    fixes: &[Fix],
    secrets: &Secrets,
) -> Result<(), Failure> {
    let Some(distro) = installation.distro else {
        return Ok(());
    };
    let chroot = Chroot { runner };
    let shares_dns = chroot.share_dns_if_missing(Path::new(TARGET))?;
    let root = Path::new(TARGET);
    let mut result = do_fixes(runner, cancel, root, installation, distro, fixes, secrets);
    if shares_dns {
        result = result.and(chroot.stop_sharing_dns());
    }
    // A fix that stopped halfway may have written files without a label too.
    if distro == DistroName::Fedora {
        result = result.and(label(chroot, &installation.fstab));
    }
    result
}

fn do_fixes(
    runner: &dyn Runner,
    cancel: &Cancel,
    root: &Path,
    installation: &Installation,
    distro: DistroName,
    fixes: &[Fix],
    secrets: &Secrets,
) -> Result<(), Failure> {
    let repair = Repair {
        runner,
        root,
        distro,
        disks: installation.device.disks(),
        fstab: &installation.fstab,
        has_t2: linux::detect().is_ok_and(|hardware| hardware.apple_t2),
    };
    // Read for each fix, because the ones before it can change the system's config.
    let state = || State::read(root).map_err(|problem| Failure::Problem(Box::new(problem)));
    for fix in fixes {
        cancel.check()?;
        eprintln!("{}…", doing(*fix));
        match fix {
            Fix::Undo => repair.undo()?,
            Fix::OpenSourceGraphics => {
                if let Some(state) = state()? {
                    let config = &state.applied.config;
                    repair.apply(config, &OPEN_SOURCE_GRAPHICS, state.is_outdated())?;
                }
            }
            Fix::FallbackKernel => {
                if let Some(state) = state()?
                    && let Some(config) = with_fallback_kernel(&state.applied.config)
                {
                    repair.apply(&config, &[], state.is_outdated())?;
                }
            }
            Fix::Initramfs => repair.initramfs()?,
            Fix::Bootloader => match state()
                .ok()
                .flatten()
                .and_then(|state| Some((known(&state)?, state.layout)))
            {
                Some(((plan, resolved), layout)) => {
                    let mut installer = Installer::new(runner, &resolved, &plan, secrets);
                    repair.known_bootloader(&mut installer, &layout)?;
                }
                None => repair.bootloader()?,
            },
        }
    }
    Ok(())
}

/// Labels Fedora's files, if it uses `SELinux`.
fn label(chroot: Chroot, fstab: &[Entry]) -> Result<(), Failure> {
    let has_labels = Path::new(TARGET)
        .join(fedora::SELINUX_CONTEXTS.trim_start_matches('/'))
        .exists();
    if !has_labels {
        return Ok(());
    }
    // What isn't connected may have no folder.
    let is_there = |entry: &&Entry| {
        let folder = entry.path.strip_prefix('/');
        folder.is_some_and(|folder| Path::new(TARGET).join(folder).exists())
    };
    let (labeled, unlabeled): (Vec<_>, Vec<_>) = fstab
        .iter()
        .filter(is_there)
        .partition(|entry| matches!(entry.filesystem.as_str(), "ext4" | "xfs" | "btrfs" | "f2fs"));
    let paths = |entries: Vec<&Entry>| -> Vec<String> {
        entries.iter().map(|entry| entry.path.clone()).collect()
    };
    fedora::label_files(chroot, &paths(labeled), &paths(unlabeled))
}

/// Returns the config of a system with a compiled kernel, with only the fallback kernel that's
/// installed next to it. `None` when it doesn't have both.
fn with_fallback_kernel(config: &Config) -> Option<Config> {
    let kernel = config.kernel.as_ref()?;
    if !kernel.is_from_source() || kernel.fallback_kernel == Some(false) {
        return None;
    }
    let selections = resolve(config, None)?.selections;
    let mut variants = selections
        .iter()
        .filter_map(|selection| selection.key.strip_prefix("kernel.official."));
    let kernel =
        json!({ "build": "precompiled", "source": "official", "variant": variants.next()? });
    Some(Config {
        kernel: serde_json::from_value(kernel).ok(),
        ..config.clone()
    })
}

fn doing(fix: Fix) -> &'static str {
    match fix {
        Fix::Undo => "Undoing the last change",
        Fix::OpenSourceGraphics => "Switching to the open-source graphics driver",
        Fix::FallbackKernel => "Switching to the distro's own kernel",
        Fix::Initramfs => "Building the initramfs",
        Fix::Bootloader => "Installing the bootloader",
    }
}

/// Returns what `tuxsculpt` planned for a system it installed. `None` when its disk isn't in this
/// computer under the same name, or this version doesn't understand the config anymore.
fn known(state: &State) -> Option<(Plan, Resolved)> {
    let resolved = resolve(&state.applied.config, linux::detect().ok().as_ref())?;
    // Without the hardware, the config's disk isn't here.
    resolved.hardware.as_ref()?;
    let plan = Plan {
        mode: Mode::Manage,
        plan_id: state.applied.plan_id.clone(),
        catalog_version: crate::catalog::CATALOG_VERSION,
        erases_data: false,
        disks: Vec::new(),
        steps: state.applied.steps.clone(),
        runs_code: Vec::new(),
        needs: Vec::new(),
        warnings: Vec::new(),
    };
    Some((plan, resolved))
}

/// Reads a text file of the system in `root`. `None` when it's a link to somewhere outside.
fn read_inside(root: &Path, path: &str) -> Option<String> {
    let real = fs::canonicalize(root.join(path)).ok()?;
    let root = fs::canonicalize(root).ok()?;
    real.starts_with(root)
        .then(|| records::read_file(&real).ok())
        .flatten()
}

/// Returns the file that says which distro is in `root`.
fn release_file(root: &Path) -> Option<String> {
    ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|path| read_inside(root, path))
}

fn field(release: &str, name: &str) -> Option<String> {
    let mut fields = release.lines().filter_map(|line| line.split_once('='));
    let (_, value) = fields.find(|(field, _)| *field == name)?;
    Some(value.trim().trim_matches(['"', '\'']).to_owned())
}

fn distro(release: &str) -> Option<DistroName> {
    let id = field(release, "ID")?;
    DistroName::ALL
        .into_iter()
        .find(|distro| distro.to_string().eq_ignore_ascii_case(&id))
}

/// Returns what a system calls an encrypted partition when it's unlocked.
fn volume_name(crypttab: &str, device: &Device) -> String {
    let names = crypttab.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        Some((fields.next()?, fields.next()?))
    });
    names
        .filter(|(name, _)| !name.starts_with('#'))
        .find(|(_, source)| device.is(source))
        // What tuxsculpt names it. The initramfs of some distros needs no such file.
        .map_or("root", |(name, _)| name)
        .to_owned()
}

/// Reads what a BIOS computer runs first. Empty when the disk can't be read.
fn boot_code(disk: &str) -> Vec<u8> {
    let mut code = vec![0; BOOT_CODE_BYTES];
    let read: io::Result<()> = File::open(disk).and_then(|mut disk| disk.read_exact(&mut code));
    match read {
        Ok(()) => code,
        // Not zeros, which would mean that there's no bootloader.
        Err(_) => vec![1],
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::{
        config::system::Firmware,
        exec::{
            command::{Cmd, Files},
            testing::{Recorder, dual_boot, plan_for, resolved, windows_computer},
        },
        plan::Applied,
    };

    const DEBIAN: &str = "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nID=debian\n";

    fn disks(root: &serde_json::Value) -> String {
        json!({ "blockdevices": [{
            "path": "/dev/sda", "type": "disk", "fstype": null, "uuid": null, "partuuid": null,
            "label": null, "partlabel": null, "mountpoints": [null],
            "children": [
                { "path": "/dev/sda1", "type": "part", "fstype": "vfat", "uuid": "AAAA-1",
                  "partuuid": "part-1", "label": null, "partlabel": null, "mountpoints": [null] },
                root,
            ],
        }] })
        .to_string()
    }

    fn part(fstype: &str, mounted: Option<&str>) -> serde_json::Value {
        json!({ "path": "/dev/sda2", "type": "part", "fstype": fstype, "uuid": "root-1",
                "partuuid": "part-2", "label": null, "partlabel": null, "mountpoints": [mounted] })
    }

    fn debian_at(folder: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let etc = root.path().join(folder).join("etc");
        fs::create_dir_all(&etc).unwrap();
        fs::write(etc.join("os-release"), DEBIAN).unwrap();
        fs::write(
            etc.join("fstab"),
            "UUID=root-1 / ext4 rw 0 1\nUUID=AAAA-1 /boot/efi vfat rw 0 2\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn a_system_is_found_without_changing_its_disk() {
        let runner = Recorder::default().answer("lsblk", &disks(&part("ext4", None)));
        let root = debian_at("");
        let (systems, locked) = survey(&runner, root.path(), None).unwrap();
        assert_eq!(locked, [""; 0]);
        let found = &systems[0].found;
        assert_eq!(found.device, "/dev/sda2");
        assert_eq!(found.name, "Debian GNU/Linux 13 (trixie)");
        assert!(!found.managed);
        assert_eq!(found.fixes, [Fix::Initramfs, Fix::Bootloader]);
        assert_eq!(found.problems[0].code, "no_kernel");
        let lines = runner.lines();
        let mounts = lines.iter().filter(|line| line.starts_with("mount "));
        assert_eq!(mounts.clone().count(), 2, "{lines:#?}");
        assert!(mounts.clone().all(|line| line.contains("ro")), "{lines:#?}");
        assert!(lines.last().unwrap().starts_with("umount --recursive"));
    }

    #[test]
    fn the_running_system_is_left_alone() {
        let runner = Recorder::default().answer("lsblk", &disks(&part("ext4", Some("/"))));
        let root = debian_at("");
        let (systems, _) = survey(&runner, root.path(), None).unwrap();
        assert!(systems.is_empty());
        assert!(!runner.lines().concat().contains("mount"));
    }

    #[test]
    fn the_root_can_be_in_a_btrfs_subvolume() {
        let runner = Recorder::default().answer("lsblk", &disks(&part("btrfs", None)));
        let root = debian_at("@");
        let (systems, _) = survey(&runner, root.path(), None).unwrap();
        assert_eq!(systems[0].subvolume, Some("@"));
        runner.find("ro,rescue=nologreplay,subvol=@ -- /dev/sda2");
    }

    #[test]
    fn encrypted_disks_need_their_passphrase() {
        let answers = || {
            Recorder::default()
                .answer("lsblk", &disks(&part("crypto_LUKS", None)))
                .answer("blkid", "TYPE=ext4\n")
        };
        let root = debian_at("");
        let runner = answers();
        let (systems, locked) = survey(&runner, root.path(), None).unwrap();
        assert!(systems.is_empty());
        assert_eq!(locked, ["/dev/sda2"]);
        let runner = answers().fail("cryptsetup open");
        let (_, locked) = survey(&runner, root.path(), Some("wrong one")).unwrap();
        assert_eq!(locked, ["/dev/sda2"]);
        let runner = answers();
        let (systems, locked) = survey(&runner, root.path(), Some("correct horse")).unwrap();
        assert_eq!(locked, [""; 0]);
        assert_eq!(systems[0].volume.as_deref(), Some("root"));
        runner.find("cryptsetup open --readonly");
        let lines = runner.lines();
        assert!(
            lines.last().unwrap().contains("cryptsetup close"),
            "{lines:#?}"
        );
        assert!(!lines.concat().contains("correct horse"));
    }

    #[test]
    fn what_an_encrypted_disk_has_inside_is_in_this_computer() {
        let root = debian_at("");
        let codes = |inside: &str| {
            let runner = Recorder::default()
                .answer("lsblk", &disks(&part("crypto_LUKS", None)))
                .answer("blkid", &format!("UUID={inside}\nTYPE=ext4\n"));
            fs::write(root.path().join("etc/fstab"), "UUID=inside / ext4 rw 0 1\n").unwrap();
            let (systems, _) = survey(&runner, root.path(), Some("correct horse")).unwrap();
            let problems = systems[0].found.problems.iter();
            problems.map(|problem| problem.code).collect::<Vec<_>>()
        };
        assert!(!codes("inside").contains(&"fstab_disk_missing"));
        assert!(codes("another").contains(&"fstab_disk_missing"));
    }

    #[test]
    fn the_unlocked_disk_gets_the_name_the_system_uses() {
        let device: Device = serde_json::from_value(part("crypto_LUKS", None)).unwrap();
        let name = |crypttab: &str| volume_name(crypttab, &device);
        assert_eq!(
            name("# comment\ncrypt_disk UUID=root-1 none luks\n"),
            "crypt_disk"
        );
        assert_eq!(name("other UUID=x none luks\n"), "root");
    }

    #[test]
    fn a_distro_that_is_not_known_only_gets_a_shell() {
        let runner = Recorder::default().answer("lsblk", &disks(&part("ext4", None)));
        let root = debian_at("");
        fs::write(root.path().join("etc/os-release"), "ID=slackware\n").unwrap();
        let (systems, _) = survey(&runner, root.path(), None).unwrap();
        assert_eq!(systems[0].found.fixes, []);
        let fix = systems[0].found.problems[0].fix.as_deref().unwrap();
        assert!(fix.contains("--shell"), "{fix}");
    }

    #[test]
    fn links_out_of_the_system_are_not_read() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("etc")).unwrap();
        std::os::unix::fs::symlink("/etc/os-release", root.path().join("etc/os-release")).unwrap();
        assert_eq!(release_file(root.path()), None);
    }

    fn repairs(root: &Path, distro: DistroName, fix: impl Fn(&Repair)) -> Recorder {
        repairs_on(root, distro, false, fix)
    }

    fn repairs_on(
        root: &Path,
        distro: DistroName,
        has_t2: bool,
        fix: impl Fn(&Repair),
    ) -> Recorder {
        let runner = Recorder::default()
            .answer("find /boot", "vmlinuz-6.12\n")
            .answer("find /usr/lib/modules", "/usr/lib/modules/7.3\n")
            .fail("test -e");
        let fstab = fstab::parse("UUID=root-1 / ext4 rw\nUUID=AAAA-1 /boot/efi vfat rw\n");
        fix(&Repair {
            runner: &runner,
            root,
            distro,
            disks: vec!["/dev/sda"],
            fstab: &fstab,
            has_t2,
        });
        runner
    }

    /// A newer live system would otherwise be refused on the system it repairs.
    #[test]
    fn an_outdated_system_is_migrated_with_the_changed_config() {
        let root = tempfile::tempdir().unwrap();
        for (is_outdated, command) in [(false, "rescue apply"), (true, "rescue migrate")] {
            let runner = repairs_on(root.path(), DistroName::Arch, false, |repair| {
                let config = Config::default();
                repair
                    .apply(&config, &OPEN_SOURCE_GRAPHICS, is_outdated)
                    .unwrap();
            });
            assert!(runner.find(command).to_string().contains("graphics.policy"));
        }
    }

    #[test]
    fn each_distro_builds_its_initramfs_with_its_own_tool() {
        let root = tempfile::tempdir().unwrap();
        for (distro, command) in [
            (DistroName::Arch, "mkinitcpio --allpresets"),
            (DistroName::Debian, "update-initramfs -c -k 6.12"),
            (DistroName::Ubuntu, "update-initramfs -c -k 6.12"),
            (
                DistroName::Fedora,
                "dracut --force /boot/initramfs-7.3.img 7.3",
            ),
            (DistroName::Alpine, "mkinitfs -o /boot/initramfs-6.12"),
        ] {
            repairs(root.path(), distro, |repair| repair.initramfs().unwrap()).find(command);
        }
    }

    #[test]
    fn an_initramfs_that_exists_is_kept_until_the_new_one_is_ready() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("boot")).unwrap();
        fs::write(root.path().join("boot/initrd.img-6.12"), "old").unwrap();
        let runner = repairs(root.path(), DistroName::Debian, |repair| {
            repair.initramfs().unwrap();
        });
        runner.find("update-initramfs -u -k 6.12");
        assert!(!runner.lines().concat().contains("rm --force"));
    }

    #[test]
    fn systemd_boot_gets_the_new_initramfs_too() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("etc/kernel")).unwrap();
        fs::write(root.path().join("etc/kernel/entry-token"), "debian\n").unwrap();
        let runner = repairs(root.path(), DistroName::Debian, |repair| {
            repair.initramfs().unwrap();
        });
        runner.find("kernel-install add 6.12 /boot/vmlinuz-6.12 /boot/initrd.img-6.12");
    }

    #[test]
    fn a_system_from_another_installer_gets_the_bootloader_it_uses() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("etc/default")).unwrap();
        fs::write(root.path().join("etc/default/grub"), "GRUB_TIMEOUT=5\n").unwrap();
        let runner = repairs(root.path(), DistroName::Debian, |repair| {
            repair.bootloader().unwrap();
        });
        runner.find("grub-install --target=x86_64-efi --efi-directory=/boot/efi --removable");
        runner.find("grub-mkconfig --output=/boot/grub/grub.cfg");
        // Its settings are someone else's.
        assert!(!runner.lines().concat().contains("/etc/default/grub"));
        let runner = repairs(root.path(), DistroName::Fedora, |repair| {
            repair.bootloader().unwrap();
        });
        runner.find("dnf reinstall --assumeyes -- shim-x64 grub2-efi-x64");
        assert!(!runner.lines().concat().contains("grub2-install"));
    }

    #[test]
    fn a_t2_chip_keeps_its_memory_when_the_bootloader_is_repaired() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("boot/efi/loader")).unwrap();
        let repair = |repair: &Repair| repair.bootloader().unwrap();
        let runner = repairs_on(root.path(), DistroName::Arch, true, repair);
        runner.find("bootctl --no-variables --esp-path=/boot/efi install");

        fs::create_dir_all(root.path().join("etc/default")).unwrap();
        fs::write(root.path().join("etc/default/grub"), "GRUB_TIMEOUT=5\n").unwrap();
        let runner = repairs_on(root.path(), DistroName::Arch, true, repair);
        let lines = runner.lines();
        let mut installs = lines.iter().filter(|line| line.contains("grub-install"));
        assert!(
            installs.all(|line| line.contains("--no-nvram")),
            "{lines:?}"
        );
        runner.find("--removable --no-nvram");
    }

    #[test]
    fn systemd_boot_never_replaces_a_bootloader_that_is_not_known() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("usr/bin")).unwrap();
        fs::write(root.path().join("usr/bin/bootctl"), "x").unwrap();
        let runner = repairs(root.path(), DistroName::Arch, |repair| {
            let Err(Failure::Problem(problem)) = repair.bootloader() else {
                panic!("it was replaced");
            };
            assert_eq!(problem.code, "unknown_bootloader");
        });
        assert!(!runner.lines().concat().contains("bootctl"));
        fs::create_dir_all(root.path().join("boot/efi/loader")).unwrap();
        let runner = repairs(root.path(), DistroName::Arch, |repair| {
            repair.bootloader().unwrap();
        });
        runner.find("bootctl --esp-path=/boot/efi install");
    }

    /// The Debian of [`debian_at`], as a survey finds it.
    fn debian() -> Installation {
        let runner = Recorder::default().answer("lsblk", &disks(&part("ext4", None)));
        let root = debian_at("");
        let (mut systems, _) = survey(&runner, root.path(), None).unwrap();
        systems.pop().unwrap()
    }

    #[test]
    fn a_change_is_undone_with_the_users_files_there() {
        let mut system = debian();
        system.fstab =
            fstab::parse("UUID=root-1 / btrfs subvol=/@\nUUID=root-1 /home btrfs subvol=/@home\n");
        let mounted = |fixes: &[Fix]| {
            let runner = Recorder::default().answer("lsblk", &disks(&part("btrfs", None)));
            let mut mounts = Mounts::new(&runner, TARGET);
            open(&mut mounts, &runner, &system, None, parts(fixes)).unwrap();
            runner.lines().concat().contains("subvol=/@home")
        };
        assert!(mounted(&[Fix::Undo, Fix::Initramfs]));
        assert!(mounted(&[Fix::OpenSourceGraphics]));
        assert!(mounted(&[Fix::FallbackKernel]));
        // Fedora's files get new labels afterwards, and nothing changed in these.
        assert!(!mounted(&[Fix::Initramfs, Fix::Bootloader]));
    }

    #[test]
    fn a_compiled_kernel_is_replaced_with_the_one_next_to_it() {
        let config = |changes: &Value| {
            let kernel = json!({ "build": "source", "version": "7.3.11" });
            let mut all = json!({ "kernel": kernel });
            json_patch::merge(&mut all, changes);
            crate::exec::testing::config(&all)
        };
        for (distro, variant) in [("arch", "lts"), ("debian", "default"), ("alpine", "lts")] {
            let changed = with_fallback_kernel(&config(&json!({ "distro": { "name": distro } })));
            let kernel = serde_json::to_value(changed.unwrap().kernel).unwrap();
            let expected =
                json!({ "build": "precompiled", "source": "official", "variant": variant });
            assert_eq!(kernel, expected, "{distro}");
        }
        let alone = config(&json!({ "kernel": { "fallback_kernel": false } }));
        assert!(with_fallback_kernel(&alone).is_none());
        assert!(with_fallback_kernel(&crate::exec::testing::config(&json!({}))).is_none());
    }

    #[test]
    fn a_fix_keeps_what_the_one_before_it_changed() {
        /// A system whose config changes when its graphics driver does.
        struct Computer<'a>(Recorder, &'a Path);

        impl Runner for Computer<'_> {
            fn run(&self, command: &Cmd) -> Result<String, Failure> {
                if command.to_string().contains("graphics.policy=open-source") {
                    save(self.1, "open-source");
                }
                self.0.run(command)
            }

            fn wait(&self, delay: Duration) -> Result<(), Failure> {
                self.0.wait(delay)
            }

            fn files(&self) -> Files {
                self.0.files()
            }
        }

        fn save(root: &Path, policy: &str) {
            let changes = json!({
                "graphics": { "policy": policy },
                "kernel": { "build": "source", "version": "7.3.11" },
            });
            let applied = Applied::new(&plan_for(&changes), &resolved(&changes).config);
            State::from_asahi(applied).save(root).unwrap();
        }

        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("var/lib/tuxsculpt")).unwrap();
        save(root.path(), "proprietary");
        let runner = Computer(Recorder::default(), root.path());
        let fixes = [Fix::OpenSourceGraphics, Fix::FallbackKernel];
        do_fixes(
            &runner,
            &Cancel::default(),
            root.path(),
            &debian(),
            DistroName::Arch,
            &fixes,
            &Secrets::default(),
        )
        .unwrap();
        let commands = runner.0.commands.borrow();
        let is_config = |command: &&Cmd| command.has_input("\"build\":\"precompiled\"");
        let config = commands.iter().find(is_config).unwrap();
        assert!(config.has_input("\"policy\":\"open-source\""));
    }

    #[test]
    fn a_request_to_stop_skips_the_fixes_that_are_left() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-6.12\n");
        let cancel = Cancel::default();
        cancel.request();
        let fixes = [Fix::Initramfs];
        let result = repair(&runner, &cancel, &debian(), &fixes, &Secrets::default());
        assert!(matches!(result, Err(Failure::Cancelled)));
        assert!(!runner.lines().concat().contains("update-initramfs"));
    }

    #[test]
    fn the_file_that_shares_dns_never_stays() {
        for runner in [
            Recorder::default(),
            Recorder::default().fail("update-initramfs"),
        ] {
            let runner = runner.answer("find /boot", "vmlinuz-6.12\n");
            let cancel = Cancel::default();
            let _ = repair(
                &runner,
                &cancel,
                &debian(),
                &[Fix::Initramfs],
                &Secrets::default(),
            );
            runner.find("update-initramfs");
            let last = runner.lines().pop().unwrap();
            assert!(
                last.contains("resolv.conf") && last.ends_with("-delete"),
                "{last}"
            );
        }
    }

    #[test]
    fn windows_keeps_its_place_when_the_bootloader_is_installed_again() {
        let part = |number: u32, kind: &str, name: &str| {
            json!({ "node": format!("/dev/disk/by-id/x-part{number}"), "start": number * 2048,
                    "size": 2048, "type": kind, "uuid": format!("AAAA-{number}"), "name": name })
        };
        let table = json!({ "partitiontable": {
            "label": "gpt", "id": "1", "sectorsize": 512, "partitions": [
                part(1, "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "EFI"),
                part(2, "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", "Windows"),
                part(3, "0FC63DAF-8483-4772-8E79-3D69D8477DE4", "tuxsculpt-root"),
            ],
        } });
        let (resolved, plan) = dual_boot(&json!({}), &windows_computer(Firmware::Uefi));
        let secrets = Secrets::default();
        let root = tempfile::tempdir().unwrap();
        for fails in [false, true] {
            // The copy that was made before is there.
            let mut runner = Recorder::default()
                .answer("sfdisk --json", &table.to_string())
                .answer("blkid", "ABCD-1234\n");
            if fails {
                runner = runner.fail("grub-mkconfig");
            }
            let repair = Repair {
                runner: &runner,
                root: root.path(),
                distro: DistroName::Arch,
                disks: vec!["/dev/sda"],
                fstab: &[],
                has_t2: false,
            };
            let mut installer = Installer::new(&runner, &resolved, &plan, &secrets);
            let result =
                repair.known_bootloader(&mut installer, &crate::exec::journal::Layout::default());
            assert_eq!(result.is_err(), fails, "{result:?}");
            runner.find("mkinitcpio --allpresets");
            let last = runner.lines().pop().unwrap();
            assert!(
                last.starts_with("mv --force") && last.ends_with("BOOTX64.EFI"),
                "{last}"
            );
        }
    }

    #[test]
    fn the_copy_of_tuxsculpt_never_stays() {
        let root = tempfile::tempdir().unwrap();
        let runner = repairs(root.path(), DistroName::Arch, |repair| {
            repair.undo().unwrap();
        });
        let run = runner
            .find("/var/lib/tuxsculpt/rescue undo --yes")
            .to_string();
        let own_folder = "mount -t tmpfs tmpfs /run/tuxsculpt &&";
        assert!(
            run.contains("unshare -m") && run.contains(own_folder),
            "{run}"
        );
        let last = runner.lines().pop().unwrap();
        assert!(
            last.ends_with("rm --force -- /var/lib/tuxsculpt/rescue"),
            "{last}"
        );
    }
}
