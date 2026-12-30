//! The commands for a system that `tuxsculpt` installed.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use super::{Reply, install::LogFormat};

#[derive(Debug, Args)]
pub(super) struct UndoArgs {
    /// The number of the change to undo, with every later one. The last one when left out.
    pub(super) change: Option<u32>,
    /// Only show the plan. Changes nothing.
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Agree to change the system.
    #[arg(long)]
    pub(super) yes: bool,
    /// Agree to replace files that were edited since.
    #[arg(long)]
    pub(super) overwrite_edited_files: bool,
    /// Stop if the plan isn't this one anymore.
    #[arg(long, value_name = "ID")]
    pub(super) plan_id: Option<String>,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    pub(super) secrets_file: Option<PathBuf>,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    pub(super) log_format: LogFormat,
}

#[derive(Debug, Subcommand)]
pub(super) enum KernelCommand {
    /// Compile the kernel again with the same options and patches, for a new version or after
    /// changing them.
    Rebuild(RebuildArgs),
}

#[derive(Debug, Args)]
pub(super) struct RebuildArgs {
    /// The version to compile. The one from the config when left out.
    #[arg(long)]
    pub(super) version: Option<String>,
    /// Only show the plan. Changes nothing.
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Agree to change the system.
    #[arg(long)]
    pub(super) yes: bool,
    /// Agree to replace files that were edited since.
    #[arg(long)]
    pub(super) overwrite_edited_files: bool,
    /// Stop if the plan isn't this one anymore.
    #[arg(long, value_name = "ID")]
    pub(super) plan_id: Option<String>,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    pub(super) log_format: LogFormat,
}

#[derive(Debug, Args)]
pub(super) struct ForgetArgs {
    /// Agree to delete the records.
    #[arg(long)]
    pub(super) yes: bool,
}

#[derive(Debug, Args)]
pub(super) struct ManageArgs {
    /// Ask one line at a time, without drawing. Works with screen readers.
    #[arg(long)]
    pub(super) plain: bool,
    /// Keep help open, and list recommended choices first.
    #[arg(long)]
    pub(super) beginner: bool,
}

#[cfg(target_os = "linux")]
pub(super) use linux::{forget, manage, rebuild_kernel, status, undo};

#[cfg(not(target_os = "linux"))]
pub(super) fn manage(_args: &ManageArgs, json: bool) -> Reply {
    status(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) use super::install::unsupported_host as status;

#[cfg(not(target_os = "linux"))]
pub(super) fn rebuild_kernel(_args: &RebuildArgs, json: bool) -> Reply {
    status(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn undo(_args: &UndoArgs, json: bool) -> Reply {
    status(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn forget(_args: &ForgetArgs, json: bool) -> Reply {
    status(json)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;

    use jiff::Zoned;
    use serde_json::json;

    use super::{ForgetArgs, LogFormat, ManageArgs, RebuildArgs, Reply, UndoArgs};
    use crate::{
        cli::{
            INVALID,
            install::{agree_and_apply, nothing_changed, stopped},
            text, wizard,
        },
        detect::linux,
        exec::{self, Request, Status, Stop},
        readiness::Secrets,
        wizard::{DEFAULT_FILE, Draft, Outside, System},
    };

    /// Opens the wizard with the settings of this system, and applies what was changed.
    pub(in crate::cli) fn manage(args: &ManageArgs, json: bool) -> Reply {
        if let Some(refusal) = wizard::refusal(args.plain, json) {
            return refusal;
        }
        let system = match system() {
            Ok(system) => system,
            Err(stop) => return stopped(&stop, json),
        };
        let draft = Draft::of_system(system, linux::detect().ok(), Zoned::now().date());
        let draft = match wizard::open(draft, Path::new(DEFAULT_FILE), args.plain, args.beginner) {
            Ok(Some(draft)) => draft,
            Ok(None) => return Reply::success(String::new()),
            Err(reply) => return reply,
        };
        let Some(plan) = draft.plan() else {
            return Reply::failure(false, draft.problems(), INVALID);
        };
        match draft.config() {
            Ok(config) => {
                let other_way = "Save the config, then use \"tuxsculpt apply\".".to_owned();
                agree_and_apply(
                    plan,
                    Some(&config),
                    other_way,
                    Secrets::from_environment(),
                    Vec::new(),
                )
                .unwrap_or_else(nothing_changed)
            }
            Err(problem) => Reply::failure(false, &[problem], INVALID),
        }
    }

    fn system() -> Result<System, Stop> {
        let status = exec::status()?;
        let planner = Box::new(exec::planner()?);
        Ok(System {
            planner,
            installed: text::time(status.installed),
            changed: status.changed.map(text::time),
            drift: drift(&status),
            config: status.config,
        })
    }

    fn drift(status: &Status) -> Vec<(Outside, Vec<String>)> {
        let found = &status.drift;
        let all = [
            (Outside::PackagesAdded, &found.packages.added),
            (Outside::PackagesRemoved, &found.packages.removed),
            (Outside::ServicesOn, &found.services.added),
            (Outside::ServicesOff, &found.services.removed),
            (Outside::Files, &found.files),
        ];
        let changed = all.into_iter().filter(|(_, names)| !names.is_empty());
        changed.map(|(kind, names)| (kind, names.clone())).collect()
    }

    pub(in crate::cli) fn status(json: bool) -> Reply {
        match exec::status() {
            Ok(status) => Reply::result(json, &status, text::status),
            Err(stop) => stopped(&stop, json),
        }
    }

    pub(in crate::cli) fn undo(args: &UndoArgs, json: bool) -> Reply {
        if args.dry_run {
            return match exec::plan_undo(args.change) {
                Ok(plan) => Reply::result(json, &plan, text::plan),
                Err(stop) => stopped(&stop, json),
            };
        }
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let request = request(
            agreed(args.yes, args.overwrite_edited_files),
            args.plan_id.as_deref(),
            &secrets,
            args.log_format,
        );
        match exec::undo(args.change, &request) {
            Ok(changed) => Reply::result(json, &changed, text::undone),
            Err(stop) => stopped(&stop, json),
        }
    }

    pub(in crate::cli) fn rebuild_kernel(args: &RebuildArgs, json: bool) -> Reply {
        let version = args.version.as_deref();
        if args.dry_run {
            return match exec::plan_kernel_rebuild(version) {
                Ok(plan) => Reply::result(json, &plan, text::plan),
                Err(stop) => stopped(&stop, json),
            };
        }
        let secrets = Secrets::from_environment();
        let request = request(
            agreed(args.yes, args.overwrite_edited_files),
            args.plan_id.as_deref(),
            &secrets,
            args.log_format,
        );
        match exec::rebuild_kernel(version, &request) {
            Ok(changed) => Reply::result(json, &changed, text::changed),
            Err(stop) => stopped(&stop, json),
        }
    }

    /// Returns the flags that the user agreed with.
    fn agreed(yes: bool, overwrite_edited_files: bool) -> Vec<&'static str> {
        let flags = [
            (yes, "--yes"),
            (overwrite_edited_files, "--overwrite-edited-files"),
        ];
        let flags = flags.into_iter().filter(|(is_set, _)| *is_set);
        flags.map(|(_, flag)| flag).collect()
    }

    /// Returns a request to change this system without another config.
    fn request<'a>(
        agreed: Vec<&'static str>,
        plan_id: Option<&'a str>,
        secrets: &'a Secrets,
        format: LogFormat,
    ) -> Request<'a> {
        Request {
            config: None,
            mode: None,
            resume: false,
            plan_id,
            agreed,
            secrets,
            install_tools: false,
            hardware: None,
            format: format.into(),
        }
    }

    pub(in crate::cli) fn forget(args: &ForgetArgs, json: bool) -> Reply {
        let agreed: &[_] = if args.yes { &["--yes"] } else { &[] };
        match exec::forget(agreed) {
            Ok(()) => Reply::result(json, &json!({ "forgotten": true }), |_| {
                "Deleted what tuxsculpt remembered. The system itself didn't change.\n".to_owned()
            }),
            Err(stop) => stopped(&stop, json),
        }
    }
}
