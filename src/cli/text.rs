//! Results as text for people.

use std::fmt::Write as _;

use super::{
    asahi::Prepared,
    host::{Restart, Stick},
};
use crate::{
    catalog::Explanation,
    config::text::Size,
    detect::{Disk, Hardware},
    diagnostic::{Diagnostic, Severity},
    host::Undone,
    plan::{Action, AffectedDisk, CodeKind, Need, PartitionFate, Plan, RunsCode},
    record::report::{ISSUE_FORM, Report},
    text::{count, size},
    update::Updated,
};

#[cfg(target_os = "linux")]
use crate::{
    exec::{
        Changed, Differences, GitSetup, Outcome, Status,
        rescue::{Repaired, Survey},
    },
    update::Newest,
};

// Writing to a string can't fail, so the results of `write!` are ignored below.

pub(super) fn problems(problems: &[Diagnostic]) -> String {
    problems.iter().fold(String::new(), |mut text, problem| {
        let kind = match problem.severity {
            Severity::Error => "Error",
            Severity::Warning => "Warning",
        };
        let place = [problem.file.as_deref(), problem.path.as_deref()];
        let place: Vec<_> = place.into_iter().flatten().collect();
        let place = if place.is_empty() {
            String::new()
        } else {
            format!(" in {}", place.join(", "))
        };
        let _ = writeln!(text, "{kind}{place}: {}", problem.message);
        if let Some(fix) = &problem.fix {
            let _ = writeln!(text, "  {fix}");
        }
        text
    })
}

/// Lists the installed systems, with what's wrong with each one.
#[cfg(target_os = "linux")]
pub(super) fn survey(survey: &Survey) -> String {
    let mut text = String::new();
    if survey.systems.is_empty() {
        text.push_str("No installed Linux was found.\n");
    }
    for system in &survey.systems {
        let _ = writeln!(text, "{} on {}", system.name, system.device);
        if system.problems.is_empty() {
            text.push_str("  Nothing was found that keeps it from starting.\n");
        }
        for line in problems(&system.problems).lines() {
            let _ = writeln!(text, "  {line}");
        }
        let names: Vec<_> = system.fixes.iter().map(|fix| fix.name()).collect();
        if !names.is_empty() {
            let _ = writeln!(text, "  Fixes you can use with --fix: {}", names.join(", "));
        }
    }
    if !survey.locked.is_empty() {
        let _ = writeln!(
            text,
            "These disks are encrypted, so they weren't checked: {}\n  \
             Set the environment variable {}, then try again.",
            survey.locked.join(", "),
            super::DISK_VARIABLE
        );
    }
    text
}

/// Says what was repaired, and what's still wrong.
#[cfg(target_os = "linux")]
pub(super) fn repaired(repaired: &Repaired) -> String {
    let names: Vec<_> = repaired.fixed.iter().map(|fix| fix.name()).collect();
    let mut text = format!("Done on {}: {}.\n", repaired.device, names.join(", "));
    if repaired.problems.is_empty() {
        text.push_str("Nothing else was found that keeps it from starting. Restart to try it.\n");
        return text;
    }
    text.push_str("These problems are left:\n");
    text.push_str(&problems(&repaired.problems));
    text
}

pub(super) const CRASHED: &str =
    "tuxsculpt crashed. This is a bug in tuxsculpt, not a mistake of yours.";

pub(super) fn crash(report_command: &str) -> String {
    format!(
        "{CRASHED}\n\n\
         Create a report, which leaves out secrets and personal details:\n  \
         {report_command}\n\
         Then send it to:\n  \
         {ISSUE_FORM}\n"
    )
}

pub(super) fn unsaved_crash(details: &str) -> String {
    format!(
        "{details}\n\
         {CRASHED}\n\
         The details above couldn't be saved. Remove anything personal, then send them to:\n  \
         {ISSUE_FORM}\n"
    )
}

pub(super) fn report(report: &Report) -> String {
    let mut text = format!("Saved the report to {}.\n\nIt holds:\n", report.path);
    for file in &report.files {
        let _ = writeln!(text, "  {:<15} {}", file.name, file.description);
    }
    if !report.missing.is_empty() {
        text.push_str("\nIt doesn't hold:\n");
        for missing in &report.missing {
            let _ = writeln!(text, "  {:<15} {}", missing.name, missing.reason);
        }
    }
    let _ = write!(
        text,
        "\nSecrets, names, serial numbers and addresses were replaced with labels. Some details \
         can't be recognized, so read the files before you share them.\n\
         Nothing was uploaded. To send the report, attach it at:\n  {}\n",
        report.send_to
    );
    text
}

/// How to continue an install that stopped.
#[cfg(target_os = "linux")]
pub(super) const RESUME: &str = "Run the same command again with \"--resume\" to continue.";

/// Says what to do after an install stopped before it finished.
#[cfg(target_os = "linux")]
pub(super) fn interrupted(has_failed: bool, can_resume: bool, log: &str) -> String {
    let resume = if can_resume {
        format!("\n{RESUME}\n")
    } else {
        String::new()
    };
    if !has_failed {
        return resume;
    }
    // The log of an install is in memory, and the one of a change is on the disk.
    let is_lost = if log.starts_with("/run/") {
        " It's lost when this computer restarts."
    } else {
        ""
    };
    format!(
        "{resume}\n\
         The log is {log}.{is_lost}\n\
         If this looks like a bug, create a report, which leaves out secrets and personal details. \
         Use \"--output\" to save it on another disk, such as a USB stick:\n  \
         tuxsculpt report --output <file>\n\
         Then send it to:\n  \
         {ISSUE_FORM}\n"
    )
}

#[cfg(target_os = "linux")]
pub(super) fn outcome(outcome: &Outcome) -> String {
    let installed = match outcome {
        Outcome::Installed(installed) => installed,
        Outcome::Changed(done) => return changed(done),
    };
    let done = match &installed.image {
        Some(path) => format!("Built the disk image {path}.\n"),
        None => {
            "Installed the system. Restart this computer to use it, and remove the installation \
                 medium.\n"
                .to_owned()
        }
    };
    done + &installed.git.as_ref().map_or_default(git)
}

/// Says what's left to do for Git: only the user can add their key to their account.
#[cfg(target_os = "linux")]
fn git(git: &GitSetup) -> String {
    let GitSetup {
        user, public_key, ..
    } = git;
    let mut text = String::new();
    if git.has_own_settings {
        text = format!(
            "{user} has their own Git settings, so the ones in \"apps.git\" weren't used.\n"
        );
    }
    if git.ssh_key_missing {
        return text
            + &format!(
                "The SSH key of {user} is missing, and this change didn't make a new one.\nTo make one, sign in to the system as {user} and run:\n  ssh-keygen -t ed25519 -f ~/.ssh/id_ed25519\nThen add ~/.ssh/id_ed25519.pub to your account on GitHub, GitLab or another host.\n"
            );
    }
    let Some(key) = public_key else {
        return text;
    };
    let how = if git.add_key_with.is_empty() {
        "Add it to your account on GitHub, GitLab or another host.".to_owned()
    } else {
        let commands = git.add_key_with.join("\n  ");
        format!("To add it to your account, sign in to the system as {user} and run:\n  {commands}")
    };
    text + &format!("The new SSH key of {user}:\n  {key}\n{how}\n")
}

#[cfg(target_os = "linux")]
const RESTART: &str = "Restart this computer to use everything that's new.";

#[cfg(target_os = "linux")]
pub(super) fn changed(changed: &Changed) -> String {
    if !changed.did_change {
        return "The system already is what the config asks for. Nothing was changed.\n".to_owned();
    }
    if changed.reboot_required {
        let repos = turned_off_repos(changed);
        return format!(
            "The upgrade is ready. Restart this computer to install it, which can take an hour. Then run \"sudo tuxsculpt apply --resume\" to finish.\nTo cancel it, run \"sudo tuxsculpt undo\" before you restart.\n{repos}"
        );
    }
    format!("Changed the system. {RESTART}\n{}", after(changed))
}

#[cfg(target_os = "linux")]
pub(super) fn upgraded(changed: &Changed) -> String {
    if !changed.did_change {
        return "This system already has the release to upgrade to. Nothing was changed.\n"
            .to_owned();
    }
    self::changed(changed)
}

/// Says whether there's a newer `tuxsculpt`.
#[cfg(target_os = "linux")]
pub(super) fn newest(newest: &Newest) -> String {
    if !newest.is_newer {
        return "\nThis is the newest tuxsculpt.\n".to_owned();
    }
    let version = &newest.version;
    format!("\ntuxsculpt {version} is available. Run \"tuxsculpt self-update\" to get it.\n")
}

#[cfg(target_os = "linux")]
pub(super) fn migrated(changed: &Changed) -> String {
    if !changed.did_change {
        let version = env!("CARGO_PKG_VERSION");
        return format!("This system is ready for tuxsculpt {version}. Nothing had to change.\n");
    }
    self::changed(changed)
}

#[cfg(target_os = "linux")]
pub(super) fn undone(changed: &Changed) -> String {
    if !changed.did_change {
        return "There was nothing to change back.\n".to_owned();
    }
    let (kept, limits) = (kept_files(changed), problems(&changed.warnings));
    format!("Went back to how the system was before. {RESTART}\n{kept}{limits}")
}

/// Says what to know after a change.
#[cfg(target_os = "linux")]
fn after(changed: &Changed) -> String {
    let undo = changed
        .change
        .map_or_default(|number| format!("To go back, run \"sudo tuxsculpt undo {number}\".\n"));
    undo + &kept_files(changed)
        + &turned_off_repos(changed)
        + &changed.git.as_ref().map_or_default(git)
}

#[cfg(target_os = "linux")]
fn turned_off_repos(changed: &Changed) -> String {
    if changed.turned_off_repos.is_empty() {
        return String::new();
    }
    let repos = changed.turned_off_repos.join(", ");
    format!(
        "These package repos are off now, because they have nothing for the new release: {repos}. Packages from them stay, but don't get updates.\n"
    )
}

#[cfg(target_os = "linux")]
fn kept_files(changed: &Changed) -> String {
    if changed.kept.is_empty() {
        return String::new();
    }
    let files = changed.kept.join("\n  ");
    format!(
        "These files aren't used anymore. They're still there because someone edited them:\n  {files}\n"
    )
}

/// Writes a time the way this computer's clock shows it.
#[cfg(target_os = "linux")]
pub(super) fn time(time: jiff::Timestamp) -> String {
    let time = time.to_zoned(jiff::tz::TimeZone::system());
    time.strftime("%Y-%m-%d %H:%M").to_string()
}

#[cfg(target_os = "linux")]
pub(super) fn status(status: &Status) -> String {
    let mut text = format!("Installed: {}\n", time(status.installed));
    if let Some(changed) = status.changed {
        let _ = writeln!(text, "Last change: {}", time(changed));
    }
    let numbers: Vec<_> = status.changes.iter().map(u32::to_string).collect();
    let numbers = if numbers.is_empty() {
        "none".to_owned()
    } else {
        numbers.join(", ")
    };
    let _ = writeln!(text, "Changes you can undo: {numbers}");
    if let Some(number) = status.unfinished {
        let _ = writeln!(
            text,
            "\nChange {number} didn't finish. Run \"tuxsculpt apply --resume\" to continue, or \"tuxsculpt undo\" to go back."
        );
    }
    if status.needs_migration {
        text.push_str(
            "\ntuxsculpt was updated, and this system has to follow before it can change. Run \"tuxsculpt migrate --dry-run\" to check the steps.\n",
        );
    }
    if status.drift.is_empty() {
        text.push_str("\nNothing changed outside tuxsculpt.\n");
        return text;
    }
    text.push_str("\nChanged outside tuxsculpt:\n");
    differences(
        &mut text,
        "Packages",
        &status.drift.packages,
        ["installed", "removed"],
    );
    differences(
        &mut text,
        "Services",
        &status.drift.services,
        ["turned on", "turned off"],
    );
    if !status.drift.files.is_empty() {
        let files = status.drift.files.join("\n    ");
        let _ = writeln!(text, "  Files edited or removed:\n    {files}");
    }
    text
}

#[cfg(target_os = "linux")]
fn differences(text: &mut String, kind: &str, found: &Differences, verbs: [&str; 2]) {
    for (names, verb) in [&found.added, &found.removed].into_iter().zip(verbs) {
        if !names.is_empty() {
            let _ = writeln!(text, "  {kind} {verb}: {}", names.join(" "));
        }
    }
}

pub(super) fn validation(is_valid: bool, found: &[Diagnostic], code: &[RunsCode]) -> String {
    let mut text = problems(found);
    if !found.is_empty() {
        text.push('\n');
    }
    if !code.is_empty() {
        text.push_str(&runs_code(code));
        text.push('\n');
    }
    let errors = found.iter().filter(|problem| problem.is_error()).count();
    let warnings = found.len() - errors;
    let _ = match (is_valid, warnings) {
        (true, 0) => writeln!(text, "The config is valid."),
        (true, _) => writeln!(
            text,
            "The config is valid, with {}.",
            count(warnings, "warning")
        ),
        (false, _) => writeln!(text, "The config has {}.", count(errors, "error")),
    };
    text
}

pub(super) fn plan(plan: &Plan) -> String {
    let mut text = String::new();
    if !plan.warnings.is_empty() {
        let _ = writeln!(text, "{}", problems(&plan.warnings));
    }
    if !plan.disks.is_empty() {
        text.push_str("Disks it changes:\n");
        for disk in &plan.disks {
            affected_disk(&mut text, disk);
        }
        text.push('\n');
    }
    if plan.steps.is_empty() {
        text.push_str("The system already is what the config asks for.\n\n");
    } else {
        text.push_str("Steps:\n");
    }
    for (index, step) in plan.steps.iter().enumerate() {
        let mark = if step.destroys_data {
            " (changes existing data)"
        } else {
            ""
        };
        let _ = writeln!(text, "{:>4}. {}{mark}", index + 1, step.description);
        if let Action::InstallPackages { packages, .. } | Action::RemovePackages { packages, .. } =
            &step.action
        {
            let _ = writeln!(text, "      {}", packages.join(" "));
        }
    }
    text.push('\n');
    if !plan.runs_code.is_empty() {
        let _ = writeln!(text, "{}", runs_code(&plan.runs_code));
    }
    if !plan.needs.is_empty() {
        text.push_str("What it needs from you:\n");
        for need in &plan.needs {
            let _ = writeln!(text, "  {}", need_line(need));
        }
        text.push('\n');
    }
    let _ = writeln!(text, "Plan ID: {}", plan.plan_id);
    text.push_str("Nothing has been changed.\n");
    text
}

/// Asks whether a disk may lose its data. `None` when it doesn't.
pub(super) fn erase_question(disk: &AffectedDisk) -> Option<String> {
    let erased = disk.partitions.iter();
    let erased: Vec<_> = erased
        .filter(|partition| partition.fate == PartitionFate::Erase)
        .collect();
    let name = disk.model.as_ref().unwrap_or(&disk.path);
    let title = format!("Erase {name}, {}?", size(disk.size_bytes));
    if erased.is_empty() {
        let filesystem = disk.filesystem.as_ref()?;
        return Some(format!(
            "{title} This deletes the {filesystem} filesystem on it. This can't be undone."
        ));
    }
    let labels = erased
        .iter()
        .filter_map(|partition| partition.label.as_ref());
    let labels: Vec<_> = labels.map(|label| format!("\"{label}\"")).collect();
    let including = if labels.is_empty() {
        String::new()
    } else {
        format!(", including {}", labels.join(" and "))
    };
    let keeps: Vec<_> = erased
        .iter()
        .flat_map(|partition| &partition.keeps)
        .cloned()
        .collect();
    let except = if keeps.is_empty() {
        String::new()
    } else {
        let verb = if keeps.len() == 1 { "stays" } else { "stay" };
        format!(" {} {verb}.", keeps.join(" and "))
    };
    Some(format!(
        "{title} This deletes {}{including}.{except} This can't be undone.",
        count(erased.len(), "partition")
    ))
}

/// Writes a disk the plan changes, and what happens to each partition.
pub(super) fn affected_disk(text: &mut String, disk: &AffectedDisk) {
    let details = [
        disk.model.clone(),
        Some(size(disk.size_bytes)),
        disk.serial
            .as_ref()
            .map(|serial| format!("serial {serial}")),
    ];
    let details: Vec<_> = details.into_iter().flatten().collect();
    let _ = writeln!(text, "  {} ({})", disk.path, details.join(", "));
    let _ = match &disk.filesystem {
        Some(filesystem) => writeln!(text, "    Erase  the {filesystem} filesystem on it"),
        None if disk.partitions.is_empty() => writeln!(text, "    No partitions."),
        None => Ok(()),
    };
    for partition in &disk.partitions {
        let fate = match partition.fate {
            PartitionFate::Erase => "Erase ",
            PartitionFate::Keep => "Keep  ",
            PartitionFate::Shrink => "Shrink",
        };
        let label = partition.label.as_ref().map(|label| format!("\"{label}\""));
        let used = partition
            .used_bytes
            .map(|bytes| format!("{} used", size(bytes)));
        let details = [
            Some(size(partition.size_bytes)),
            partition.filesystem.clone(),
            label,
            used,
        ];
        let details: Vec<_> = details.into_iter().flatten().collect();
        let folders = partition.keeps.join(" and ");
        let except = match partition.fate {
            _ if folders.is_empty() => String::new(),
            PartitionFate::Erase => format!(", except {folders}"),
            PartitionFate::Keep | PartitionFate::Shrink => format!(", with {folders}"),
        };
        let _ = writeln!(
            text,
            "    {fate} {} ({}){except}",
            partition.path,
            details.join(", ")
        );
    }
}

fn runs_code(code: &[RunsCode]) -> String {
    let mut text = "This config runs code from outside the distro:\n".to_owned();
    for code in code {
        let kind = match code.kind {
            CodeKind::Script => "Script",
            CodeKind::DotfilesScript => "Dotfiles",
            CodeKind::KernelSource => "Kernel source",
            CodeKind::KernelPatch => "Kernel patch",
            CodeKind::ThirdPartyRepo => "Package repo",
            CodeKind::AurPackage => "AUR package",
            CodeKind::InstallScript => "Install script",
            CodeKind::NpmPackage => "npm package",
            CodeKind::Tool => "Programming tool",
            CodeKind::Download => "Download",
            CodeKind::Repository => "Git repository",
            CodeKind::CustomPackage => "Package not in the catalog",
        };
        let _ = writeln!(text, "  {kind}: {} (as {})", code.source, code.user);
    }
    text
}

fn need_line(need: &Need) -> String {
    match (&need.provide_with, &need.path) {
        (Some(with), _) => format!("{with}: {}", need.reason),
        (None, Some(path)) => format!(
            "{path}: {} Name a secret for it in the config.",
            need.reason
        ),
        (None, None) => need.reason.clone(),
    }
}

/// Writes a disk so that people recognize it.
pub(super) fn disk_name(disk: &Disk) -> String {
    let model = disk.model.as_deref().unwrap_or("no name");
    format!("{} ({model}, {})", disk.path, size(disk.size_bytes))
}

/// Says how the install continues after a restart.
pub(super) fn restart(restart: &Restart) -> String {
    let mut text = "Everything is ready. Restart this computer to install Linux.\n".to_owned();
    if restart.choose_at_start {
        text.push_str("Hold Option (⌥) while the Mac starts, then choose \"EFI Boot\".\n");
    }
    if restart.is_t2 {
        text.push_str("Before that, allow it once: hold Command (⌘) and R while the Mac starts, open Startup Security Utility, and choose \"No Security\".\n");
    }
    text.push_str("The installer asks for your passwords, unless you included them.\n");
    text.push_str(
        "Changed your mind? Run \"tuxsculpt prepare-dualboot --undo --yes\" before you restart.\n",
    );
    text
}

/// Says how to use a finished USB stick.
pub(super) fn stick(stick: &Stick) -> String {
    let next = if stick.has_config {
        "The wizard then opens with your answers."
    } else {
        "The wizard then opens."
    };
    format!(
        "{} is ready. Restart the computer you want to install, and choose the USB stick in its boot menu. {next}\n",
        stick.device
    )
}

/// Says how to use the room that was made.
pub(super) fn room(room: &Size) -> String {
    format!(
        "There's room for Linux now ({}). In the config, set \"disk.scheme\" to \"dual-boot\" and leave out \"dual_boot.linux_size\".\n",
        size(room.bytes())
    )
}

/// Says what undoing did.
pub(super) const fn room_undone(undone: Undone) -> &'static str {
    match undone {
        Undone::Nothing => "There was nothing to undo.\n",
        Undone::Everything => "The disk is as it was.\n",
        Undone::KeptRoom => {
            "The temporary partition is gone. The room for Linux stays, because it's in use or the system can't grow into it.\n"
        }
    }
}

/// Says what to do after Asahi's installer, which turns the Mac off when it's done.
pub(super) fn prepared(prepared: &Prepared) -> String {
    let mut text = format!(
        "Asahi's installer starts now, and asks its own questions. Choose to make macOS smaller, then to install Fedora.\n\n\
         Write this down, because the Mac turns off at the end:\n\
         1. Do what the installer says about holding the power button. Linux doesn't start without it.\n\
         2. On the first start, Fedora asks a few questions. Only set a root password.\n\
         3. Sign in as root, connect to the internet with \"nmtui\", and run:\n     {}\n",
        prepared.then_run
    );
    if !prepared.needs.is_empty() {
        text.push_str("\nWhat that command needs:\n");
        for need in &prepared.needs {
            let _ = writeln!(text, "  {}", need_line(need));
        }
    }
    text.push('\n');
    text
}

pub(super) fn updated(updated: &Updated, is_managed: bool) -> String {
    let version = &updated.version;
    if !updated.did_update {
        return format!("tuxsculpt {version} is the newest version. Nothing was changed.\n");
    }
    let mut text = format!("Updated tuxsculpt from {} to {version}.\n", updated.from);
    if is_managed {
        text.push_str(
            "Run \"sudo tuxsculpt migrate --dry-run\" to check whether this system has to change too.\n",
        );
    }
    text
}

pub(super) fn explanation(help: &Explanation) -> String {
    let mut text = format!("{}\n{}\n", help.path, help.summary);
    if let Some(details) = &help.details {
        let _ = writeln!(text, "{details}");
    }
    if help.recommended {
        text.push_str("\nRecommended if you're not sure.\n");
    }
    if let Some(pick_if) = &help.pick_if {
        let _ = writeln!(text, "\nWhen to pick it: {pick_if}");
    }
    if let Some(warning) = &help.warning {
        let _ = writeln!(text, "\nWarning: {warning}");
    }
    if help.fixed_after_install {
        text.push_str("\nWarning: This can't be changed after install.\n");
    }
    if help.risky_to_change {
        text.push_str("\nWarning: Changing this later is risky. The system may not start.\n");
    }
    if let Some(distros) = &help.distros {
        let names: Vec<_> = distros.iter().map(ToString::to_string).collect();
        let _ = writeln!(text, "\nAvailable on: {}", names.join(", "));
    }
    if !help.values.is_empty() {
        text.push_str("\nValues:\n");
        let rows = help
            .values
            .iter()
            .map(|value| {
                let mark = if value.recommended {
                    " (recommended)"
                } else {
                    ""
                };
                (format!("{}{mark}", value.value), value.summary.as_str())
            })
            .collect::<Vec<_>>();
        let rows = rows.iter().map(|(name, summary)| (name.as_str(), *summary));
        text.push_str(&table(&rows.collect::<Vec<_>>()));
    }
    text
}

pub(super) fn catalog(entries: &[Explanation]) -> String {
    let rows = entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.summary.as_str()));
    table(&rows.collect::<Vec<_>>())
}

/// Writes names and descriptions in 2 columns.
fn table(rows: &[(&str, &str)]) -> String {
    let width = rows
        .iter()
        .map(|(name, _)| name.chars().count())
        .max()
        .unwrap_or_default();
    rows.iter()
        .fold(String::new(), |mut text, (name, summary)| {
            let line = format!("  {name:width$}  {summary}");
            let _ = writeln!(text, "{}", line.trim_end());
            text
        })
}

pub(super) fn hardware(hardware: &Hardware) -> String {
    let mut text = String::new();
    let mut line = |name: &str, value: &str| {
        let _ = writeln!(text, "{name}: {value}");
    };
    let yes_or_no = |value| if value { "yes" } else { "no" };
    if let Some(product) = &hardware.product {
        line("Computer", product);
    }
    if let Some(virtual_machine) = &hardware.virtual_machine {
        line("Virtual machine", virtual_machine);
    }
    let cpu = &hardware.cpu;
    let level = cpu
        .x86_level
        .map_or_else(String::new, |level| format!(", x86-64-v{level}"));
    line(
        "Processor",
        &format!(
            "{}{level}, {}",
            cpu.architecture,
            count(cpu.threads, "thread")
        ),
    );
    if let Some(memory) = hardware.memory_bytes {
        line("Memory", &size(memory));
    }
    line(
        "Firmware",
        &format!("{:?}", hardware.firmware).to_uppercase(),
    );
    if let Some(secure_boot) = hardware.secure_boot {
        line("Secure Boot", yes_or_no(secure_boot));
    }
    line("TPM2 chip", yes_or_no(hardware.tpm2));
    for gpu in &hardware.gpus {
        line("Graphics card", &format!("{:?} {}", gpu.vendor, gpu.pci_id));
    }
    for disk in &hardware.disks {
        line("Disk", &disk_line(disk));
    }
    text
}

/// Describes a disk, with the name to use in a config first.
fn disk_line(disk: &Disk) -> String {
    let name = disk.ids.first().unwrap_or(&disk.path);
    let details = [
        (name != &disk.path).then(|| disk.path.clone()),
        disk.model.clone(),
        Some(size(disk.size_bytes)),
        disk.removable.then(|| "removable".to_owned()),
    ];
    let details: Vec<_> = details.into_iter().flatten().collect();
    format!("{name} ({})", details.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::system::Firmware,
        detect::{Cpu, Gpu, GpuVendor},
        plan::{AffectedPartition, NeedKind},
    };

    #[test]
    fn the_question_before_erasing_names_what_is_lost() {
        let disk = |partitions: &[(PartitionFate, Option<&str>, &[&str])]| AffectedDisk {
            path: "/dev/sda".to_owned(),
            model: Some("Samsung 990 Pro".to_owned()),
            serial: None,
            size_bytes: 1_000_000_000_000,
            filesystem: None,
            partitions: partitions
                .iter()
                .map(|(fate, label, keeps)| AffectedPartition {
                    path: "/dev/sda1".to_owned(),
                    size_bytes: 1,
                    used_bytes: None,
                    filesystem: None,
                    label: label.map(str::to_owned),
                    fate: *fate,
                    keeps: keeps.iter().map(|folder| (*folder).to_owned()).collect(),
                })
                .collect(),
        };
        let (erase, keep) = (PartitionFate::Erase, PartitionFate::Keep);
        assert_eq!(
            erase_question(&disk(&[(erase, None, &[]), (erase, Some("Windows"), &[]), (keep, None, &[])])),
            Some("Erase Samsung 990 Pro, 1 TB? This deletes 2 partitions, including \"Windows\". This can't be undone.".to_owned())
        );
        assert_eq!(
            erase_question(&disk(&[(erase, None, &["/home"])])),
            Some("Erase Samsung 990 Pro, 1 TB? This deletes 1 partition. /home stays. This can't be undone.".to_owned())
        );
        let several = erase_question(&disk(&[(erase, None, &["/home", "/srv"])])).unwrap();
        assert!(several.contains(" /home and /srv stay."), "{several}");
        assert_eq!(erase_question(&disk(&[(keep, None, &[])])), None);
    }

    #[test]
    fn problems_name_the_file_and_the_field() {
        let problem = Diagnostic::error("x", "disk.target", "It's wrong.".to_owned())
            .in_file("a.json")
            .fix("Change it.");
        assert_eq!(
            problems(&[problem]),
            "Error in a.json, disk.target: It's wrong.\n  Change it.\n"
        );
        let general = Diagnostic::general("x", "It's wrong.".to_owned());
        assert_eq!(problems(&[general]), "Error: It's wrong.\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_key_comes_with_how_to_add_it() {
        let mut setup = GitSetup {
            user: "me".to_owned(),
            has_own_settings: false,
            ssh_key_missing: false,
            public_key: Some("ssh-ed25519 AAAA me@pc".to_owned()),
            add_key_with: vec!["gh auth login".to_owned()],
        };
        assert_eq!(
            git(&setup),
            "The new SSH key of me:\n  ssh-ed25519 AAAA me@pc\nTo add it to your account, sign in to the system as me and run:\n  gh auth login\n"
        );
        setup.public_key = None;
        assert_eq!(git(&setup), "");
        setup.has_own_settings = true;
        assert!(git(&setup).contains("weren't used"));
        setup.ssh_key_missing = true;
        let text = git(&setup);
        assert!(
            text.contains("weren't used") && text.contains("run:\n  ssh-keygen"),
            "{text}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_says_what_stays() {
        let message = "Packages stay new.".to_owned();
        let found = Changed {
            did_change: true,
            plan_id: "a".to_owned(),
            change: Some(4),
            kept: Vec::new(),
            turned_off_repos: Vec::new(),
            warnings: vec![Diagnostic {
                severity: Severity::Warning,
                ..Diagnostic::general("packages_stay_new", message)
            }],
            git: None,
            reboot_required: false,
            log: None,
        };
        let text = undone(&found);
        assert!(text.contains("Warning: Packages stay new."), "{text}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_upgrade_that_needs_a_restart_says_how_to_finish() {
        let mut found = Changed {
            did_change: true,
            plan_id: "a".to_owned(),
            change: Some(3),
            kept: Vec::new(),
            turned_off_repos: vec!["docker".to_owned()],
            warnings: Vec::new(),
            git: None,
            reboot_required: true,
            log: None,
        };
        let text = upgraded(&found);
        assert!(text.contains("sudo tuxsculpt apply --resume"), "{text}");
        assert!(!text.contains("Changed the system"), "{text}");
        assert!(
            text.contains("nothing for the new release: docker."),
            "{text}"
        );
        found.reboot_required = false;
        let text = upgraded(&found);
        assert!(text.contains("sudo tuxsculpt undo 3"), "{text}");
        found.did_change = false;
        assert!(upgraded(&found).contains("already has the release"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_newer_version_comes_with_how_to_get_it() {
        let mut found = Newest {
            version: "1.1.0".to_owned(),
            is_newer: true,
        };
        let text = newest(&found);
        assert!(
            text.contains("1.1.0") && text.contains("self-update"),
            "{text}"
        );
        found.is_newer = false;
        assert!(!newest(&found).contains("self-update"));
    }

    #[test]
    fn an_update_only_asks_to_migrate_an_installed_system() {
        let mut found = Updated {
            did_update: true,
            from: "1.0.0",
            version: "1.1.0".to_owned(),
        };
        assert_eq!(
            updated(&found, false),
            "Updated tuxsculpt from 1.0.0 to 1.1.0.\n"
        );
        assert!(updated(&found, true).contains("migrate --dry-run"));
        found.did_update = false;
        assert!(!updated(&found, true).contains("migrate"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_status_only_lists_what_differs() {
        use crate::exec::Drift;

        let mut found = Status {
            version: "1.0.0".to_owned(),
            installed: jiff::Timestamp::UNIX_EPOCH,
            changed: None,
            config: serde_json::from_str("{}").unwrap(),
            changes: vec![1, 3],
            needs_migration: false,
            unfinished: None,
            drift: Drift::default(),
        };
        let text = status(&found);
        assert!(text.contains("Changes you can undo: 1, 3\n"), "{text}");
        assert!(
            text.ends_with("Nothing changed outside tuxsculpt.\n"),
            "{text}"
        );
        assert!(!text.contains("tuxsculpt migrate"), "{text}");
        found.drift.packages.added.push("htop".to_owned());
        found.drift.files.push("/etc/hostname".to_owned());
        found.needs_migration = true;
        found.unfinished = Some(4);
        let text = status(&found);
        assert!(text.contains("Change 4 didn't finish."), "{text}");
        assert!(text.contains("tuxsculpt migrate --dry-run"), "{text}");
        assert!(text.contains("  Packages installed: htop\n"), "{text}");
        assert!(text.contains("    /etc/hostname\n"), "{text}");
        assert!(
            !text.contains("Packages removed") && !text.contains("Services"),
            "{text}"
        );
    }

    #[test]
    fn a_secret_without_a_name_says_what_to_do() {
        let need = Need {
            kind: NeedKind::Secret,
            path: Some("encryption.passphrase".to_owned()),
            reason: "The disk needs a passphrase.".to_owned(),
            provide_with: None,
        };
        assert_eq!(
            need_line(&need),
            "encryption.passphrase: The disk needs a passphrase. Name a secret for it in the config."
        );
    }

    #[test]
    fn hardware_shows_the_disk_name_to_use_in_a_config() {
        let report = hardware(&Hardware {
            product: None,
            virtual_machine: None,
            cpu: Cpu {
                vendor: None,
                architecture: "x86_64".to_owned(),
                threads: 1,
                x86_level: Some(3),
            },
            memory_bytes: None,
            firmware: Firmware::Uefi,
            secure_boot: Some(true),
            tpm2: false,
            apple_t2: false,
            broadcom_wifi: false,
            facetime_camera: false,
            folders: None,
            host: None,
            gpus: vec![Gpu {
                vendor: GpuVendor::Amd,
                pci_id: "1002:744c".to_owned(),
            }],
            disks: vec![Disk {
                path: "/dev/sda".to_owned(),
                ids: vec!["/dev/disk/by-id/usb-x".to_owned()],
                model: None,
                serial: None,
                size_bytes: 32_000_000_000,
                removable: true,
                filesystem: None,
                mounted: false,
                partitions: Vec::new(),
                volumes: Vec::new(),
            }],
        });
        assert_eq!(
            report,
            "Processor: x86_64, x86-64-v3, 1 thread\n\
             Firmware: UEFI\n\
             Secure Boot: yes\n\
             TPM2 chip: no\n\
             Graphics card: Amd 1002:744c\n\
             Disk: /dev/disk/by-id/usb-x (/dev/sda, 32 GB, removable)\n"
        );
    }
}
