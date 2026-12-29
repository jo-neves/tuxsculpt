//! The `continue` command, which the toolbox runs when it starts: it continues what was prepared in
//! Windows or macOS, and otherwise opens the wizard.

use std::{io::Read as _, path::Path};

use clap::Args;
use jiff::Zoned;

use super::{
    FAILED, INVALID, NOT_READY, Reply,
    consent::{DATA_RISK, ask, known},
    install::{CANCELLED, LogFormat, agree_and_apply, not_saved, stopped},
    text, to_json,
    wizard::{self, WizardArgs},
};
use crate::{
    config::Config,
    detect::{Hardware, linux},
    diagnostic::Diagnostic,
    exec::{self, Request, arrival},
    host::{
        changes,
        handover::{self, Handover, Way},
    },
    plan::{Mode, Plan, plan},
    readiness::{CONFIRM, Secrets},
};

/// Where the config is saved, so that the user can change it and an install can be continued.
const CONFIG: &str = "/root/tuxsculpt.json";
/// How often the user can choose another network.
const MAX_NETWORK_ATTEMPTS: usize = 5;

#[derive(Debug, Args)]
pub(super) struct ContinueArgs {
    /// Read what was prepared from standard input.
    #[arg(long, value_name = "FILE", value_parser = ["-"])]
    from: Option<String>,
    /// Ask one line at a time, without drawing. Works with screen readers.
    #[arg(long)]
    plain: bool,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
}

pub(super) fn run(args: &ContinueArgs, json: bool) -> Reply {
    let found = if args.from.is_some() {
        let mut bytes = Vec::new();
        let read = std::io::stdin().read_to_end(&mut bytes);
        read.map_err(|error| {
            let message = format!("Couldn't read what was prepared: {error}.");
            Diagnostic::general("invalid_handover", message)
        })
        .and_then(|_| handover::from_json(&bytes))
        .map(Some)
    } else {
        arrival::find()
    };
    match found {
        Ok(Some(handover)) => match handover.way {
            Way::Usb => in_wizard(handover, args.plain),
            Way::Restart => after_restart(handover),
            Way::Wsl => in_wsl(handover, args.log_format, json),
        },
        Ok(None) => wizard::run(WizardArgs::on_live_system(None, args.plain), json),
        Err(problem) => Reply::failure(json, &[problem], INVALID),
    }
}

/// Opens the wizard with the answers on the USB stick.
fn in_wizard(handover: Handover, plain: bool) -> Reply {
    let hardware = linux::detect().ok();
    let config = match arrival::with_names_from_here(&handover.config, hardware.as_ref()) {
        Ok(config) => config,
        Err(problem) => return Reply::failure(false, &[problem], NOT_READY),
    };
    if let Err(error) = save(&config) {
        return Reply::failure(false, &[not_saved(&error)], FAILED);
    }
    let args = WizardArgs::on_live_system(Some(CONFIG.to_owned()), plain);
    let given = Secrets::from_environment().with(handover.secrets);
    wizard::run_with(args, false, given)
}

fn save(config: &Config) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    // It can have password hashes.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(CONFIG)?;
    std::io::Write::write_all(&mut file, to_json(config).as_bytes())
}

/// Returns whether the plan only changes partitions that the user agreed to.
fn is_as_agreed(plan: &Plan, hardware: &Hardware, agreed: &[String]) -> bool {
    changes(plan, hardware)
        .iter()
        .all(|partition| agreed.contains(partition))
}

type Refusal = (Vec<Diagnostic>, u8);

fn detected() -> Result<Hardware, Refusal> {
    linux::detect().map_err(|reason| {
        let problem = Diagnostic::general("detection_failed", reason);
        (vec![problem], NOT_READY)
    })
}

/// Installs what the user agreed to before the restart. Only asks for what's missing.
fn after_restart(handover: Handover) -> Reply {
    match try_after_restart(handover) {
        Ok(reply) if reply.code == 0 => {
            print!("{}", reply.stdout);
            println!("Restarting…");
            match arrival::restart() {
                Ok(()) => Reply::success(String::new()),
                Err(problem) => Reply::failure(false, &[problem], FAILED),
            }
        }
        Ok(reply) => reply,
        Err((problems, code)) => Reply::failure(false, &problems, code),
    }
}

fn try_after_restart(handover: Handover) -> Result<Reply, Refusal> {
    let not_ready = |problem| (vec![problem], NOT_READY);
    let config =
        arrival::with_names_from_here(&handover.config, Some(&detected()?)).map_err(not_ready)?;
    save(&config).map_err(|error| (vec![not_saved(&error)], FAILED))?;
    println!("Installing what you prepared. The config is in {CONFIG}.");
    check_computer(&config)?;
    // Only now, so that everything that can go wrong before leaves it there.
    arrival::remove_temporary_partition().map_err(|stop| (stop.problems, FAILED))?;

    let hardware = detected()?;
    let plan = plan(&config, Some(&hardware), Zoned::now().date())
        .map_err(|problems| (problems, INVALID))?;
    let mut agreed = known(&handover.agreed);
    if !is_as_agreed(&plan, &hardware, &handover.changes) {
        println!("The disks changed since you agreed to this, so check them again.");
        agreed.retain(|flag| ![CONFIRM, DATA_RISK].contains(flag));
    }
    let other_way = format!("Install with \"tuxsculpt apply -c {CONFIG}\".");
    let secrets = Secrets::from_environment().with(handover.secrets);
    agree_and_apply(&plan, Some(&config), other_way.clone(), secrets, agreed)
        .ok_or_else(|| not_agreed(other_way))
}

/// Says how to install after all. The temporary partition is gone by now, so a restart would lose what
/// was prepared.
fn not_agreed(other_way: String) -> Refusal {
    let message = "Nothing was installed, because you didn't agree to it.".to_owned();
    let problem = Diagnostic::general("cancelled", message).fix(other_way);
    (vec![problem], CANCELLED)
}

/// Checks this computer. Without a network, it lets the user choose one, because Wi-Fi passwords stay in
/// the other system.
fn check_computer(config: &Config) -> Result<(), Refusal> {
    let mut attempts = 0;
    loop {
        let Err(stop) = exec::check_computer(config, false) else {
            return Ok(());
        };
        let needs_network = stop.problems.iter().all(|found| found.code == "no_network");
        attempts += 1;
        let refusal = (stop.problems, super::install::exit_code(stop.reason));
        if !needs_network || attempts > MAX_NETWORK_ATTEMPTS {
            return Err(refusal);
        }
        eprint!("{}", text::problems(&refusal.0));
        let answer = ask("Press Enter to choose a Wi-Fi network, or type stop: ");
        if !answer.is_ok_and(|answer| answer.is_empty()) {
            return Err(refusal);
        }
        let status = std::process::Command::new("nmtui").arg("connect").status();
        if let Err(error) = status {
            tracing::warn!(%error, "Couldn't open the network settings");
        }
    }
}

/// Installs in WSL. Nobody can answer questions there.
fn in_wsl(handover: Handover, log_format: LogFormat, json: bool) -> Reply {
    let result = prepare_in_wsl(&handover);
    let (config, hardware) = match result {
        Ok(found) => found,
        Err((problems, code)) => return Reply::failure(json, &problems, code),
    };
    let secrets = Secrets::from_environment().with(handover.secrets);
    let result = exec::apply(&Request {
        config: Some(&config),
        mode: Some(Mode::Install),
        resume: false,
        plan_id: None,
        agreed: known(&handover.agreed),
        secrets: &secrets,
        install_tools: false,
        hardware: Some(&hardware),
        format: log_format.into(),
    });
    match result {
        Ok(outcome) => Reply::result(json, &outcome, text::outcome),
        Err(stop) => stopped(&stop, json),
    }
}

fn prepare_in_wsl(handover: &Handover) -> Result<(Config, Hardware), Refusal> {
    let not_ready = |problem| (vec![problem], NOT_READY);
    let Some(from_windows) = handover.hardware.clone() else {
        let message = "Couldn't read the config that was prepared.".to_owned();
        return Err(not_ready(Diagnostic::general("invalid_handover", message)));
    };
    let hardware = arrival::hardware_in_wsl(from_windows).map_err(not_ready)?;
    let config =
        arrival::with_names_from_here(&handover.config, Some(&hardware)).map_err(not_ready)?;
    let target = config.disk.as_ref().and_then(|disk| disk.target.as_ref());
    let is_here = target.is_some_and(|target| Path::new(target.as_str()).exists());
    if !is_here {
        let message = "The disk to install to isn't in WSL.".to_owned();
        return Err(not_ready(Diagnostic::general("disk_not_found", message)));
    }
    let plan = plan(&config, Some(&hardware), Zoned::now().date())
        .map_err(|problems| (problems, INVALID))?;
    if !is_as_agreed(&plan, &hardware, &handover.changes) {
        let message = "The plan isn't the one you agreed to. The disk changed since.".to_owned();
        return Err(not_ready(Diagnostic::general("plan_changed", message)));
    }
    Ok((config, hardware))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_without_consent_is_not_finished() {
        let (problems, code) = not_agreed("Install with it.".to_owned());
        // 0 would restart the computer.
        assert_eq!((problems[0].code, code), ("cancelled", CANCELLED));
        assert_eq!(problems[0].fix.as_deref(), Some("Install with it."));
    }
}
