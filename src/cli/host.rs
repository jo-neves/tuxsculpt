//! The commands that start an install from Windows or macOS, and the one that makes a USB stick.

use std::{
    collections::BTreeMap,
    io::{self, IsTerminal as _},
    path::{Path, PathBuf},
};

use clap::Args;
use jiff::Zoned;
use serde::Serialize;
use serde_json::json;

use super::{
    SystemInputs,
    args::{ApplyArgs, PreflightArgs},
    consent::{DATA_RISK, ask, ask_secret, consent},
    reply::{FAILED, INVALID, NEEDS_CONFIRMATION, NOT_READY, Refusal, Reply, UNSUPPORTED_HOST},
    text,
};
use crate::{
    config::{
        Config, layers,
        text::{SecretRef, Size},
    },
    detect::{self, Disk, Hardware, Host},
    diagnostic::Diagnostic,
    host::{
        self, Route, Undone,
        handover::{Handover, Way},
        wsl,
    },
    plan::{NeedKind, Plan, plan},
    readiness::{CONFIRM, MISSING_SECRET, Secrets, missing},
    resolve::{Resolved, resolve},
};

/// The option of "apply" that takes a file instead of a download.
const TOOLBOX: &str = "--toolbox";

#[derive(Debug, Args)]
#[expect(clippy::struct_excessive_bools, reason = "each one is a flag")]
pub(super) struct MakeUsbArgs {
    /// Put a config on the USB stick, as in "tuxsculpt plan". The wizard then starts with its answers.
    #[arg(short, long = "config", value_name = "CONFIG")]
    config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    set: Vec<String>,
    /// The USB stick, by a name from "tuxsculpt detect". Lists them when left out.
    #[arg(long, value_name = "DISK")]
    device: Option<String>,
    /// The live ISO to use, "tuxsculpt.iso" of the same tuxsculpt version. Downloaded when left out.
    #[arg(long, value_name = "FILE")]
    iso: Option<PathBuf>,
    /// Make it for a Mac with a T2 chip. Not needed with a config that has its kernel. Secure Boot has to
    /// be off to start it.
    #[arg(long, conflicts_with = "iso")]
    t2: bool,
    /// Put the secrets on the USB stick too, where anyone who has it can read them.
    #[arg(long, requires = "config")]
    include_secrets: bool,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE", requires = "include_secrets")]
    secrets_file: Option<PathBuf>,
    /// Agree to write to the USB stick.
    #[arg(long)]
    yes: bool,
    /// Agree to lose everything on the USB stick.
    #[arg(long)]
    i_understand_data_risk: bool,
}

#[derive(Debug, Args)]
pub(super) struct DualBootArgs {
    /// How much room to make for Linux, like "100G".
    #[arg(long, value_name = "SIZE", value_parser = parse_size, required_unless_present = "undo")]
    linux_size: Option<Size>,
    /// Give the room back, and remove what an install by restarting left behind.
    #[arg(long, conflicts_with = "linux_size")]
    undo: bool,
    /// Agree to change the disk.
    #[arg(long)]
    yes: bool,
    /// Agree to make the partition of this system smaller, which can lose data if it fails.
    #[arg(long)]
    i_understand_data_risk: bool,
}

fn parse_size(text: &str) -> Result<Size, String> {
    serde_json::from_value(json!(text)).map_err(|error| error.to_string())
}

/// What's left to do before Linux is installed.
#[derive(Debug, Serialize)]
struct Restart {
    plan_id: String,
    /// The install continues after a restart.
    reboot_required: bool,
    /// Whether someone has to choose the toolbox while the computer starts, as on a Mac.
    choose_at_start: bool,
    /// Whether it has a T2 chip, which has to allow other systems first.
    #[serde(skip)]
    is_t2: bool,
}

impl Restart {
    /// Says how the install continues after a restart.
    fn text(&self) -> String {
        let mut text = "Everything is ready. Restart this computer to install Linux.\n".to_owned();
        if self.choose_at_start {
            text.push_str("Hold Option (⌥) while the Mac starts, then choose \"EFI Boot\".\n");
        }
        if self.is_t2 {
            text.push_str("Before that, allow it once: hold Command (⌘) and R while the Mac starts, open Startup Security Utility, and choose \"No Security\".\n");
        }
        text.push_str("The installer asks for your passwords, unless you included them.\n");
        text.push_str(
            "Changed your mind? Run \"tuxsculpt prepare-dualboot --undo --yes\" before you restart.\n",
        );
        text
    }
}

/// A finished USB stick.
#[derive(Debug, Serialize)]
struct Stick {
    device: String,
    has_config: bool,
}

impl Stick {
    /// Says how to use a finished USB stick.
    fn text(&self) -> String {
        let next = if self.has_config {
            "The wizard then opens with your answers."
        } else {
            "The wizard then opens."
        };
        format!(
            "{} is ready. Restart the computer you want to install, and choose the USB stick in its boot menu. {next}\n",
            self.device
        )
    }
}

/// A config that was checked for this computer.
struct Job {
    config: Config,
    plan: Plan,
    resolved: Resolved,
    hardware: Hardware,
}

impl Job {
    fn new(config: &Config, hardware: Hardware) -> Result<Self, Refusal> {
        let invalid = |problems| (problems, INVALID);
        let config = host::with_portable_names(config, &hardware).map_err(invalid)?;
        let plan = plan(&config, Some(&hardware), Zoned::now().date()).map_err(invalid)?;
        let resolved = resolve(&config, Some(&hardware)).ok_or_else(|| {
            let message = "The config can't be installed.".to_owned();
            invalid(vec![Diagnostic::general("invalid_config", message)])
        })?;
        if hardware.is_apple_silicon() {
            let message =
                "On Macs with Apple's own processor, only Asahi's installer can install Linux.";
            let problem = Diagnostic::general("needs_asahi", message.to_owned())
                .fix("Run \"tuxsculpt apple-silicon-prepare\" with this config.");
            return Err((vec![problem], NOT_READY));
        }
        let local = local_files(&config);
        if !local.is_empty() {
            return Err(invalid(local));
        }
        Ok(Self {
            config,
            plan,
            resolved,
            hardware,
        })
    }

    /// Finds what keeps it from being installed this way.
    fn problems(&self, route: Route) -> Result<Vec<Diagnostic>, Diagnostic> {
        let today = Zoned::now().date();
        host::problems(route, &self.plan, &self.resolved, &self.hardware, today)
    }

    /// Checks that this computer is ready for it.
    fn check(&self, route: Route) -> Result<(), Refusal> {
        match self.problems(route) {
            Ok(problems) if problems.is_empty() => Ok(()),
            Ok(problems) => Err((problems, NOT_READY)),
            Err(problem) => Err((vec![problem], NOT_READY)),
        }
    }

    /// Refuses when `id` is the one of another plan.
    fn check_plan(&self, id: Option<&str>) -> Result<(), Refusal> {
        if id.is_none_or(|id| id == self.plan.plan_id) {
            return Ok(());
        }
        let message = "The plan isn't the one you agreed to. The config, the computer or tuxsculpt changed since.";
        let problem = Diagnostic::general("plan_changed", message.to_owned())
            .fix("Run \"tuxsculpt plan\" again, check it, and use its new ID.");
        Err((vec![problem], NOT_READY))
    }

    /// Returns what the user still has to agree to or provide. Without `secrets`, those are asked for
    /// later.
    fn missing(&self, agreed: &[&'static str], secrets: Option<&Secrets>) -> Vec<Diagnostic> {
        missing(&self.plan, agreed, secrets)
    }

    /// Returns whether the plan itself asks to agree to losing data.
    fn asks_about_data(&self) -> bool {
        let mut needs = self.plan.needs.iter();
        needs.any(|need| need.provide_with.as_deref() == Some(DATA_RISK))
    }

    /// Asks for what the plan needs. Without `secrets`, those are asked for later.
    fn consent(&self, secrets: Option<&mut Secrets>) -> io::Result<Option<Vec<&'static str>>> {
        consent(&self.plan, Vec::new(), secrets, ask, ask_secret)
    }

    /// Returns whether it's for a Mac with a T2 chip.
    fn is_t2(&self) -> bool {
        self.resolved.is_t2()
    }

    /// Returns the names and values of the secrets that the plan needs.
    fn needed_secrets(&self, secrets: &Secrets) -> BTreeMap<String, String> {
        let needs = self.plan.needs.iter();
        let names = needs
            .filter(|need| need.kind == NeedKind::Secret)
            .filter_map(|need| {
                let variable = need.provide_with.as_deref()?;
                variable.strip_prefix(SecretRef::VARIABLE_PREFIX)
            });
        names
            .filter_map(|name| Some((name.to_owned(), secrets.by_name(name)?.to_owned())))
            .collect()
    }

    /// Returns what the installer needs to know. With `secrets`, it has the ones that the plan needs.
    fn handover(&self, way: Way, agreed: &[&str], secrets: Option<&Secrets>) -> Handover {
        Handover {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            way,
            config: self.config.clone(),
            secrets: secrets.map_or_default(|secrets| self.needed_secrets(secrets)),
            agreed: agreed.iter().map(ToString::to_string).collect(),
            changes: host::changes(&self.plan, &self.hardware),
            hardware: (way == Way::Wsl).then(|| self.hardware.clone()),
        }
    }

    /// Prepares the restart. The toolbox is `file`, or downloaded when it's `None`.
    fn prepare_restart(
        &self,
        file: Option<&Path>,
        agreed: &[&str],
        secrets: Option<&Secrets>,
    ) -> Result<Restart, Diagnostic> {
        let name = host::iso_name(self.resolved.is_t2());
        let iso = toolbox(file, name, TOOLBOX)?;
        let (_, _, place) = host::open_iso(&iso)?;
        if place.is_none() {
            return Err(another_iso(&iso));
        }
        let mut handover = self.handover(Way::Restart, agreed, secrets);
        eprintln!("Preparing the restart. This takes a few minutes…");
        host::prepare_restart(&self.hardware, &iso, &mut handover)?;
        Ok(Restart {
            plan_id: self.plan.plan_id.clone(),
            reboot_required: true,
            choose_at_start: self.hardware.host == Some(Host::Macos),
            is_t2: self.resolved.is_t2(),
        })
    }

    /// Installs in WSL, which prints the results itself.
    fn install_in_wsl(
        &self,
        file: Option<&Path>,
        agreed: &[&str],
        secrets: &Secrets,
        options: &[&str],
    ) -> Result<Reply, Diagnostic> {
        let archive = toolbox(file, wsl::ARCHIVE, TOOLBOX)?;
        let target = self.config.disk.as_ref();
        let target = target.and_then(|disk| disk.target.as_ref());
        let disk = target.and_then(|target| self.hardware.disk(target.as_str()));
        let disk = disk.ok_or_else(|| {
            let message = "The disk to install to isn't in this computer.".to_owned();
            Diagnostic::general("disk_not_found", message)
        })?;
        let handover = self.handover(Way::Wsl, agreed, Some(secrets));
        let code = wsl::install(&archive, disk, &handover, options)?;
        let mut reply = Reply {
            code,
            ..Reply::success(String::new())
        };
        if code == 0 {
            let name = self.resolved.target.distro.to_string();
            // It's installed, so this isn't a failure.
            if let Err(problem) = wsl::add_to_boot_menu(&disk.path, &name) {
                let problem = Diagnostic::warning("no_boot_entry", "disk.target", problem.message)
                    .fix("To start Linux, choose its disk in this computer's boot menu.");
                reply.stderr = text::problems(&[problem]);
            }
        }
        Ok(reply)
    }
}

/// Returns the problems with files that only this computer has.
fn local_files(config: &Config) -> Vec<Diagnostic> {
    let fields = layers::local_files(config).into_iter();
    fields
        .map(|field| {
            let message = "This file is only on this computer, and the installer can't read it.";
            Diagnostic::error("local_file", &field, message.to_owned())
                .fix("Remove it. After the first start, add it to the config on the new system.")
        })
        .collect()
}

/// Returns the file with the toolbox: `file`, or one from this version's release.
fn toolbox(file: Option<&Path>, name: &str, instead: &'static str) -> Result<PathBuf, Diagnostic> {
    if let Some(file) = file {
        if file.is_file() {
            // The programs that read it may run in another folder.
            return Ok(std::path::absolute(file).unwrap_or_else(|_| file.to_owned()));
        }
        let message = format!("There's no file at {}.", file.display());
        return Err(Diagnostic::general("file_not_found", message));
    }
    host::download(name, instead, |path| {
        eprintln!(
            "Downloading the toolbox to {}, unless it's already there. It has about 800 MB.",
            path.display()
        );
    })
}

fn another_iso(iso: &Path) -> Diagnostic {
    let message = format!(
        "{} isn't an unchanged live ISO of tuxsculpt.",
        iso.display()
    );
    Diagnostic::general("invalid_iso", message)
        .fix("Use \"tuxsculpt.iso\" from the same release as this tuxsculpt.")
}

fn this_computer() -> Result<Hardware, Refusal> {
    detect::detect().map_err(|reason| {
        let problem = Diagnostic::general("detection_failed", reason);
        (vec![problem], NOT_READY)
    })
}

/// Prepares a restart that installs, or installs in WSL.
pub(super) fn apply(args: &ApplyArgs, json: bool) -> Reply {
    try_apply(args, json).unwrap_or_else(|refusal| Reply::refused(json, &refusal))
}

fn try_apply(args: &ApplyArgs, json: bool) -> Result<Reply, Refusal> {
    let route = args.route(Host::current())?;
    let config = layers::load(&args.config, &args.set, &SystemInputs)
        .map_err(|problem| (vec![problem], INVALID))?;
    let secrets =
        Secrets::load(args.secrets_file.as_deref()).map_err(|problem| (vec![*problem], INVALID))?;
    let job = Job::new(&config, this_computer()?)?;
    job.check_plan(args.plan_id.as_deref())?;
    job.check(route)?;

    let agreed = args.agreed();
    let asks_later = route == Route::Restart && !args.include_secrets;
    let mut left = job.missing(&agreed, (!asks_later).then_some(&secrets));
    if route == Route::Restart && !agreed.contains(&DATA_RISK) && !job.asks_about_data() {
        left.push(resizing_is_risky());
    }
    if !left.is_empty() {
        return Err((left, NEEDS_CONFIRMATION));
    }
    let failed = |problem| (vec![problem], FAILED);
    let file = args.toolbox.as_deref();
    if route == Route::Wsl {
        let options: Vec<_> = [
            (json, &["--json"][..]),
            (args.logs_json(), &["--log-format", "json"]),
        ]
        .into_iter()
        .filter(|(is_set, _)| *is_set)
        .flat_map(|(_, options)| options.iter().copied())
        .collect();
        return job
            .install_in_wsl(file, &agreed, &secrets, &options)
            .map_err(failed);
    }
    let restart = job
        .prepare_restart(file, &agreed, (!asks_later).then_some(&secrets))
        .map_err(failed)?;
    if args.logs_json() {
        let event =
            json!({ "event": "reboot_required", "choose_at_start": restart.choose_at_start });
        eprintln!("{event}");
    }
    Ok(Reply::result(json, &restart, Restart::text))
}

fn resizing_is_risky() -> Diagnostic {
    let message = "This makes the partition of the running system smaller. If it's interrupted, data on it can be lost.";
    Diagnostic::general("needs_confirmation", message.to_owned()).fix(format!(
        "Back up your files. If that's OK, add {DATA_RISK}."
    ))
}

/// Checks that a config can be installed from here by restarting.
pub(super) fn preflight(args: &PreflightArgs, json: bool) -> Reply {
    let check = || {
        let config = layers::load(&args.config, &args.set, &SystemInputs)
            .map_err(|problem| (vec![problem], INVALID))?;
        Job::new(&config, this_computer()?)?.check(Route::Restart)
    };
    match check() {
        Ok(()) => Reply::result(json, &json!({ "problems": [] }), |_| {
            "This computer is ready for the install.\n".to_owned()
        }),
        Err(refusal) => Reply::refused(json, &refusal),
    }
}

/// Makes room for Linux next to Windows or macOS, or gives it back.
pub(super) fn prepare_dual_boot(args: &DualBootArgs, json: bool) -> Reply {
    try_dual_boot(args, json).unwrap_or_else(|refusal| Reply::refused(json, &refusal))
}

fn try_dual_boot(args: &DualBootArgs, json: bool) -> Result<Reply, Refusal> {
    if Host::current().is_none() {
        let message = "This only works in Windows and macOS, on their own partitions.".to_owned();
        let problem = Diagnostic::general("unsupported_host", message)
            .fix("In Linux, set \"dual_boot.linux_size\" in the config.");
        return Err((vec![problem], UNSUPPORTED_HOST));
    }
    let not_ready = |problem| (vec![problem], NOT_READY);
    let hardware = this_computer()?;
    if hardware.is_apple_silicon() {
        let message = "On Macs with Apple's own processor, Asahi's installer makes room by itself.";
        let problem = Diagnostic::general("needs_asahi", message.to_owned())
            .fix("Run \"tuxsculpt apple-silicon-prepare\" with your config.");
        return Err(not_ready(problem));
    }
    let mut left = Vec::new();
    if !args.yes {
        let message = "This changes the partitions of this computer.".to_owned();
        let problem = Diagnostic::general("needs_confirmation", message);
        left.push(problem.fix(format!("If that's OK, add {CONFIRM}.")));
    }
    if !args.undo && !args.i_understand_data_risk {
        left.push(resizing_is_risky());
    }
    if !left.is_empty() {
        return Err((left, NEEDS_CONFIRMATION));
    }
    if !host::is_administrator(&hardware).map_err(not_ready)? {
        return Err(not_ready(host::needs_administrator()));
    }
    let failed = |problem| (vec![problem], FAILED);
    let Some(size) = &args.linux_size else {
        let undone = host::undo(&hardware).map_err(failed)?;
        let result = json!({
            "changed": undone != Undone::Nothing,
            "kept_room": undone == Undone::KeptRoom,
        });
        return Ok(Reply::result(json, &result, |_| {
            text::room_undone(undone).to_owned()
        }));
    };
    host::prepare_dual_boot(&hardware, size).map_err(failed)?;
    let result = json!({ "changed": true });
    Ok(Reply::result(json, &result, |_| text::room(size)))
}

/// Writes the live ISO to a USB stick, with a config if there's one.
pub(super) fn make_usb(args: &MakeUsbArgs, json: bool) -> Reply {
    try_make_usb(args, json).unwrap_or_else(|refusal| Reply::refused(json, &refusal))
}

fn try_make_usb(args: &MakeUsbArgs, json: bool) -> Result<Reply, Refusal> {
    let hardware = this_computer()?;
    let (handover, is_t2) = if args.config.is_empty() {
        (None, args.t2)
    } else {
        let (handover, is_t2) = handover_for_stick(args, &hardware)?;
        (Some(handover), args.t2 || is_t2)
    };
    let stick = chosen_stick(&hardware, args.device.as_deref())
        .map_err(|problem| (vec![problem], INVALID))?;
    let agreements = [
        (args.yes, CONFIRM, "This writes to the USB stick."),
        (
            args.i_understand_data_risk,
            DATA_RISK,
            "This erases everything on the USB stick.",
        ),
    ];
    let left: Vec<_> = agreements
        .into_iter()
        .filter(|(is_given, ..)| !is_given)
        .map(|(_, flag, message)| {
            let message = format!("{message} It's {}.", text::disk_name(stick));
            Diagnostic::general("needs_confirmation", message)
                .fix(format!("If that's OK, add {flag}."))
        })
        .collect();
    if !left.is_empty() {
        return Err((left, NEEDS_CONFIRMATION));
    }
    ready_to_write(&hardware, stick).map_err(|problem| (vec![problem], NOT_READY))?;
    let written = write_stick(
        stick,
        args.iso.as_deref(),
        host::iso_name(is_t2),
        handover.as_ref(),
    )
    .map_err(|problem| (vec![problem], FAILED))?;
    Ok(Reply::result(json, &written, Stick::text))
}

/// Checks the config for a USB stick. Also returns whether it's for a Mac with a T2 chip.
fn handover_for_stick(
    args: &MakeUsbArgs,
    hardware: &Hardware,
) -> Result<(Handover, bool), Refusal> {
    let invalid = |problem| (vec![problem], INVALID);
    let config = layers::load(&args.config, &args.set, &SystemInputs).map_err(invalid)?;
    let secrets =
        Secrets::load(args.secrets_file.as_deref()).map_err(|problem| invalid(*problem))?;
    let job = Job::new(&config, in_linux(hardware))?;
    let is_t2 = job.is_t2();
    if !args.include_secrets {
        return Ok((job.handover(Way::Usb, &[], None), is_t2));
    }
    // It isn't about agreeing yet.
    let mut left = job.missing(&[], Some(&secrets));
    left.retain(|problem| problem.code == MISSING_SECRET);
    if !left.is_empty() {
        return Err((left, NEEDS_CONFIRMATION));
    }
    eprintln!("The secrets are on the USB stick too. Erase it after the install.");
    Ok((job.handover(Way::Usb, &[], Some(&secrets)), is_t2))
}

/// Returns this computer as Linux sees it, which can't do what Windows and macOS can to their disks.
fn in_linux(hardware: &Hardware) -> Hardware {
    Hardware {
        host: None,
        ..hardware.clone()
    }
}

/// Returns the USB sticks and SD cards in this computer.
fn sticks(hardware: &Hardware) -> impl Iterator<Item = &Disk> {
    let disks = hardware.disks.iter();
    // Card readers without a card are there too.
    disks.filter(|disk| disk.removable && disk.size_bytes > 0)
}

fn chosen_stick<'a>(hardware: &'a Hardware, device: Option<&str>) -> Result<&'a Disk, Diagnostic> {
    let names: Vec<_> = sticks(hardware).map(text::disk_name).collect();
    let fix = if names.is_empty() {
        "Plug in a USB stick, then try again.".to_owned()
    } else {
        format!("Choose one with \"--device\": {}.", names.join(", "))
    };
    let Some(device) = device else {
        let message = "You haven't chosen a USB stick.".to_owned();
        return Err(Diagnostic::general("choose_usb_stick", message).fix(fix));
    };
    let Some(disk) = hardware.disk(device) else {
        let message = format!("{device} isn't in this computer.");
        return Err(Diagnostic::general("disk_not_found", message).fix(fix));
    };
    // Never a disk that someone may have their system on.
    sticks(hardware)
        .find(|stick| *stick == disk)
        .ok_or_else(|| {
            let message = format!("{device} isn't a USB stick.");
            Diagnostic::general("not_a_usb_stick", message).fix(fix)
        })
}

fn ready_to_write(hardware: &Hardware, stick: &Disk) -> Result<(), Diagnostic> {
    if stick.is_in_use() {
        let message = format!("{} is in use.", stick.path);
        return Err(Diagnostic::general("disk_in_use", message)
            .fix("Unmount everything on it, then try again."));
    }
    if !host::is_administrator(hardware)? {
        return Err(host::needs_administrator());
    }
    Ok(())
}

fn write_stick(
    stick: &Disk,
    iso: Option<&Path>,
    name: &str,
    handover: Option<&Handover>,
) -> Result<Stick, Diagnostic> {
    let reserved = handover.map(Handover::to_reserved).transpose()?;
    let path = toolbox(iso, name, "--iso")?;
    let (mut iso, bytes, place) = host::open_iso(&path)?;
    let place = place.ok_or_else(|| another_iso(&path))?;
    if stick.size_bytes < bytes {
        let message = format!(
            "The USB stick is too small. It needs at least {}.",
            crate::text::size(bytes)
        );
        return Err(Diagnostic::general("disk_too_small", message).fix("Use a larger one."));
    }
    let mut image = host::stick::Image {
        iso: &mut iso,
        bytes,
        handover: reserved.as_deref().map(|reserved| (place, reserved)),
    };
    let failed = |error: io::Error| {
        let message = format!("Couldn't write to the USB stick: {error}.");
        Diagnostic::general("usb_stick_failed", message)
            .fix("Plug it in again, then try again. If it keeps failing, use another one.")
    };
    let is_watched = io::stderr().is_terminal();
    eprintln!("Writing to the USB stick…");
    let mut device = host::open_stick(stick).map_err(failed)?;
    image
        .write(&mut device, |share| {
            if is_watched {
                eprint!("\r{share}%");
            }
        })
        .and_then(|()| device.sync_all().or_else(ignore_unsupported))
        .and_then(|()| host::forget_written(&device))
        .map_err(failed)?;
    eprintln!("{}Checking it…", if is_watched { "\r" } else { "" });
    if !image.is_on(&mut device).map_err(failed)? {
        let message = "The USB stick doesn't have what was written to it.".to_owned();
        return Err(Diagnostic::general("usb_stick_failed", message)
            .fix("It may be broken. Use another one."));
    }
    Ok(Stick {
        device: stick.path.clone(),
        has_config: handover.is_some(),
    })
}

/// macOS has no such request for a disk without a cache.
fn ignore_unsupported(error: io::Error) -> io::Result<()> {
    if Host::current() == Some(Host::Macos) {
        return Ok(());
    }
    Err(error)
}

/// A way to install that the wizard offers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Restart,
    Usb,
    Wsl,
}

impl Choice {
    const fn description(self) -> &'static str {
        match self {
            Self::Restart => "Restart into the installer",
            Self::Usb => "Make a USB stick that installs it",
            Self::Wsl => "Install to another disk while Windows runs",
        }
    }
}

/// Offers the ways to install a config from here, and does the chosen one. `file` is where the config
/// was saved.
pub(super) fn from_wizard(config: &Config, file: &str) -> Reply {
    println!("The config is in {file}.");
    match choose_and_install(config) {
        Ok(Some(reply)) => reply,
        Ok(None) => Reply::nothing_changed(),
        Err(refusal) => Reply::refused(false, &refusal),
    }
}

/// Returns why each way doesn't work here, or `None` for the ones that do.
fn choices(
    config: &Config,
    job: &Result<Job, Refusal>,
    hardware: &Hardware,
) -> Vec<(Choice, Option<String>)> {
    let first = |problems: &[Diagnostic]| {
        let problem = problems.first()?;
        let fix = problem.fix.as_deref().unwrap_or_default();
        Some(format!("{} {fix}", problem.message).trim_end().to_owned())
    };
    let why_not = |route| match job {
        Ok(job) => match job.problems(route) {
            Ok(problems) => first(&problems),
            Err(problem) => first(&[problem]),
        },
        Err((problems, _)) => first(problems),
    };
    let usb = match Job::new(config, in_linux(hardware)) {
        Err((problems, _)) => first(&problems),
        Ok(_) if sticks(hardware).next().is_none() => {
            Some("Plug in a USB stick, then open the wizard again.".to_owned())
        }
        Ok(_) => None,
    };
    let mut found = vec![
        (Choice::Restart, why_not(Route::Restart)),
        (Choice::Usb, usb),
    ];
    if hardware.host == Some(Host::Windows) {
        found.push((Choice::Wsl, why_not(Route::Wsl)));
    }
    found
}

fn choose_and_install(config: &Config) -> Result<Option<Reply>, Refusal> {
    let terminal = |error: io::Error| {
        let message = format!("Couldn't read your answer: {error}.");
        (vec![Diagnostic::general("terminal", message)], FAILED)
    };
    let failed = |problem| (vec![problem], FAILED);
    let hardware = this_computer()?;
    let job = Job::new(config, hardware.clone());
    let offered = choices(config, &job, &hardware);
    println!("\nWays to install it:");
    for (number, (choice, why_not)) in (1..).zip(&offered) {
        match why_not {
            None => println!("  {number}. {}", choice.description()),
            Some(reason) => println!("  –  {}: not possible. {reason}", choice.description()),
        }
    }
    let works = |answer: &str| {
        let number: usize = answer.parse().ok()?;
        let (choice, why_not) = offered.get(number.checked_sub(1)?)?;
        why_not.is_none().then_some(*choice)
    };
    let choice = loop {
        if offered.iter().all(|(_, why_not)| why_not.is_some()) {
            return Ok(None);
        }
        let answer = ask("\nType a number (leave empty to stop): ").map_err(terminal)?;
        if answer.is_empty() {
            return Ok(None);
        }
        match works(&answer) {
            Some(choice) => break choice,
            None => println!("That isn't one of the numbers."),
        }
    };
    if choice == Choice::Usb {
        return usb_from_wizard(config, &hardware, terminal);
    }
    let job = job?;
    let mut secrets = Secrets::from_environment();
    let asked = (choice == Choice::Wsl).then_some(&mut secrets);
    let Some(mut agreed) = job.consent(asked).map_err(terminal)? else {
        return Ok(None);
    };
    if choice == Choice::Wsl {
        let reply = job.install_in_wsl(None, &agreed, &secrets, &[]);
        return reply.map(Some).map_err(failed);
    }
    if !agreed.contains(&DATA_RISK) {
        println!(
            "\n{} Back up your files first.",
            resizing_is_risky().message
        );
        if ask("Type yes to agree: ").map_err(terminal)? != "yes" {
            return Ok(None);
        }
        agreed.push(DATA_RISK);
    }
    let restart = job.prepare_restart(None, &agreed, None).map_err(failed)?;
    println!("{}", restart.text());
    if ask("Type yes to restart now: ").map_err(terminal)? == "yes" {
        host::restart().map_err(failed)?;
    }
    Ok(Some(Reply::success(String::new())))
}

fn usb_from_wizard(
    config: &Config,
    hardware: &Hardware,
    terminal: impl Fn(io::Error) -> Refusal,
) -> Result<Option<Reply>, Refusal> {
    let job = Job::new(config, in_linux(hardware))?;
    let sticks: Vec<_> = sticks(hardware).collect();
    println!("\nUSB sticks:");
    for (number, stick) in (1..).zip(&sticks) {
        println!("  {number}. {}", text::disk_name(stick));
    }
    let answer = ask("\nType the number of the one to erase (leave empty to stop): ");
    let answer = answer.map_err(&terminal)?;
    let number: Option<usize> = answer.parse().ok();
    let stick = number.and_then(|number| sticks.get(number.checked_sub(1)?));
    let Some(stick) = stick else {
        return Ok(None);
    };
    println!("\nThis erases everything on {}.", text::disk_name(stick));
    if ask("Type erase to agree: ").map_err(&terminal)? != "erase" {
        return Ok(None);
    }
    ready_to_write(hardware, stick).map_err(|problem| (vec![problem], NOT_READY))?;
    let name = host::iso_name(job.is_t2());
    let handover = job.handover(Way::Usb, &[], None);
    let written = write_stick(stick, None, name, Some(&handover));
    let written = written.map_err(|problem| (vec![problem], FAILED))?;
    Ok(Some(Reply::success(written.text())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prepared_restart_says_how_to_go_back() {
        let restart = Restart {
            plan_id: String::new(),
            reboot_required: true,
            choose_at_start: false,
            is_t2: false,
        };
        let text = restart.text();
        assert!(
            text.ends_with("\"tuxsculpt prepare-dualboot --undo --yes\" before you restart.\n"),
            "{text}"
        );
    }
}
