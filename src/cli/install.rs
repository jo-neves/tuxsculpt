//! The commands that install a system, or check whether this computer can.

use super::{
    args::{ApplyArgs, PreflightArgs},
    host, plan_config, planned,
    reply::Reply,
    with_note,
};
use crate::detect::Host;

pub(super) fn apply(args: ApplyArgs, json: bool, verbose: bool) -> Reply {
    if args.dry_run {
        let (result, note) = plan_config(&args.into_plan_args());
        return with_note(planned(result, json), &note);
    }
    if Host::current().is_some() {
        return host::apply(&args, json);
    }
    run(&args, json, verbose)
}

/// Checks that this computer can run an install.
pub(super) fn preflight(args: &PreflightArgs, json: bool) -> Reply {
    if Host::current().is_some() {
        return host::preflight(args, json);
    }
    check(args, json)
}

#[cfg(not(target_os = "linux"))]
fn run(_args: &ApplyArgs, json: bool, _verbose: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
fn check(_args: &PreflightArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(target_os = "linux")]
pub(super) use linux::{agree_and_apply, from_wizard};
#[cfg(target_os = "linux")]
use linux::{check, run};

#[cfg(target_os = "linux")]
mod linux {
    use std::{ffi::OsString, path::Path, thread, time::Duration};

    use serde_json::json;

    use super::{ApplyArgs, PreflightArgs, Reply};
    use crate::{
        cli::{
            boot_options, consent,
            inputs::SystemInputs,
            reply::{FAILED, INVALID, config_not_saved},
            text,
        },
        config::{Config, layers},
        diagnostic::Diagnostic,
        exec::{self, Format, Request},
        plan::{Mode, Plan},
        readiness::Secrets,
        wizard::Draft,
    };

    const MAX_ATTEMPTS: u32 = 6;
    const FIRST_DELAY: Duration = Duration::from_secs(2);

    /// Installs the config in `args`, or continues an install.
    pub(super) fn run(args: &ApplyArgs, json: bool, verbose: bool) -> Reply {
        if args.from_boot_options {
            return from_boot_options(args, json);
        }
        let uses_toolbox = match args.uses_toolbox() {
            Ok(uses_toolbox) => uses_toolbox,
            Err(refusal) => return Reply::refused(json, &refusal),
        };
        let config = match load(&args.config, &args.set) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let request = args.request(config.as_ref(), &secrets);
        if uses_toolbox {
            return in_toolbox(args, &request, json, verbose);
        }
        match exec::apply(&request) {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => Reply::stopped(json, &stop),
        }
    }

    /// Installs inside the toolbox, which prints the results itself.
    fn in_toolbox(args: &ApplyArgs, request: &Request, json: bool, verbose: bool) -> Reply {
        let mut options: Vec<OsString> = request.agreed.iter().map(OsString::from).collect();
        if request.resume {
            options.push("--resume".into());
            let id = request.plan_id.map(|id| ["--plan-id".into(), id.into()]);
            options.extend(id.into_iter().flatten());
        }
        if json {
            options.push("--json".into());
        }
        if verbose {
            options.push("--verbose".into());
        }
        if args.logs_json() {
            options.extend(["--log-format".into(), "json".into()]);
        }
        let mut files = Vec::new();
        if let Some(file) = &args.secrets_file {
            // It was read already, so it's there.
            let file = std::path::absolute(file).unwrap_or_else(|_| file.clone());
            options.extend(["--secrets-file".into(), file.clone().into()]);
            files.push(file);
        }
        match exec::toolbox::apply(request, args.toolbox.as_deref(), options, &files) {
            Ok(code) => Reply {
                stdout: String::new(),
                stderr: String::new(),
                code,
            },
            Err(stop) => Reply::stopped(json, &stop),
        }
    }

    /// Installs what the boot options ask for. They also say what's agreed to, because nobody is
    /// there to ask.
    fn from_boot_options(args: &ApplyArgs, json: bool) -> Reply {
        let options = match std::fs::read_to_string("/proc/cmdline") {
            Ok(line) => boot_options::parse(&line),
            Err(error) => {
                let message = format!("Couldn't read the boot options: {error}.");
                Err(Diagnostic::general("missing_boot_option", message))
            }
        };
        let options = match options {
            Ok(options) => options,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let config = match load_with_retries(&[options.config]) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        let agreed = [
            // Asking for an install in the boot options agrees to it.
            (true, "--yes"),
            (options.accepts_data_risk, "--i-understand-data-risk"),
            (options.allows_scripts, "--allow-scripts"),
        ];
        let result = exec::apply(&Request {
            mode: Some(Mode::Install),
            resume: false,
            agreed: agreed
                .into_iter()
                .filter_map(|(is_set, flag)| is_set.then_some(flag))
                .collect(),
            ..args.request(config.as_ref(), &secrets)
        });
        match result {
            Ok(outcome) => Reply::result(json, &outcome, text::outcome),
            Err(stop) => Reply::stopped(json, &stop),
        }
    }

    /// Installs what the wizard made. Asks for each consent and secret the plan needs, then
    /// does what "apply" does.
    pub(in crate::cli) fn from_wizard(mut draft: Draft, save_to: &Path, given: Secrets) -> Reply {
        let Some(plan) = draft.plan().cloned() else {
            return Reply::failure(false, draft.problems(), INVALID);
        };
        // Saved first, so a stopped install can be continued with it.
        let file = match draft.keep(save_to) {
            Ok(file) => file.display().to_string(),
            Err(error) => return Reply::failure(false, &[config_not_saved(&error)], FAILED),
        };
        let config = match load(std::slice::from_ref(&file), &[]) {
            Ok(config) => config,
            Err(problem) => return Reply::failure(false, &[problem], INVALID),
        };
        // Printed at once, because the questions below are about it.
        println!("The config is in {file}.");
        let other_way = format!("Install with \"tuxsculpt apply -c {file}\".");
        agree_and_apply(&plan, config.as_ref(), other_way, given, Vec::new())
            .unwrap_or_else(Reply::nothing_changed)
    }

    /// Asks for each consent and secret that the plan needs and that isn't in `agreed` or `secrets`,
    /// then does what "apply" does. `other_way` says how to do it when the questions can't be answered.
    /// Returns `None` when the user didn't agree, so that nobody takes that for a finished install.
    pub(in crate::cli) fn agree_and_apply(
        plan: &Plan,
        config: Option<&Config>,
        other_way: String,
        mut secrets: Secrets,
        agreed: Vec<&'static str>,
    ) -> Option<Reply> {
        let agreed = match consent::agree(plan, other_way, &mut secrets, agreed) {
            Ok(agreed) => agreed?,
            Err(reply) => return Some(reply),
        };
        let result = exec::apply(&Request {
            config,
            mode: Some(plan.mode),
            resume: false,
            plan_id: Some(&plan.plan_id),
            agreed,
            secrets: &secrets,
            install_tools: false,
            hardware: None,
            format: Format::Text,
        });
        Some(match result {
            Ok(outcome) => Reply::result(false, &outcome, text::outcome),
            Err(stop) => Reply::stopped(false, &stop),
        })
    }

    pub(super) fn check(args: &PreflightArgs, json: bool) -> Reply {
        let config = match load(&args.config, &args.set) {
            Ok(config) => config.unwrap_or_default(),
            Err(problem) => return Reply::failure(json, &[problem], INVALID),
        };
        match exec::check_computer(&config, args.auto_install_tools) {
            Ok(()) => Reply::result(json, &json!({ "problems": [] }), |_| {
                "This computer is ready for the install.\n".to_owned()
            }),
            Err(stop) => Reply::stopped(json, &stop),
        }
    }

    /// Loads the config. Returns `None` when there's none, which only continuing an install allows.
    fn load(config: &[String], set: &[String]) -> Result<Option<Config>, Diagnostic> {
        if config.is_empty() && set.is_empty() {
            return Ok(None);
        }
        layers::load(config, set, &SystemInputs).map(Some)
    }

    /// Loads a config from the web. The network may need a moment after this computer started, so it
    /// tries again, and waits twice as long each time.
    fn load_with_retries(config: &[String]) -> Result<Option<Config>, Diagnostic> {
        let mut delay = FIRST_DELAY;
        for _ in 1..MAX_ATTEMPTS {
            match load(config, &[]) {
                Err(problem) if problem.code == "download_failed" => {
                    eprintln!("{} Trying again…", problem.message);
                    thread::sleep(delay);
                    delay *= 2;
                }
                result => return result,
            }
        }
        load(config, &[])
    }
}
