//! The commands for a system that `tuxsculpt` installed.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use super::{args::LogFormat, reply::Reply};

/// What every command that changes this system can do.
#[derive(Debug, Args)]
pub(super) struct ChangeOptions {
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
pub(super) struct StatusArgs {
    /// Also check whether there's a newer tuxsculpt. Needs the internet.
    #[arg(long)]
    pub(super) check_updates: bool,
}

/// What a migration may need the user to agree to. An upgrade includes one.
#[derive(Debug, Args)]
pub(super) struct RiskOptions {
    /// Agree to run the scripts in the config.
    #[arg(long)]
    pub(super) allow_scripts: bool,
    /// Agree to changes that could keep the system from starting.
    #[arg(long)]
    pub(super) allow_risky_changes: bool,
}

impl RiskOptions {
    /// Returns each flag with whether the user agreed to it.
    #[cfg(target_os = "linux")]
    fn flags(&self) -> [(bool, &'static str); 2] {
        [
            (self.allow_scripts, "--allow-scripts"),
            (self.allow_risky_changes, "--allow-risky-changes"),
        ]
    }
}

#[derive(Debug, Args)]
pub(super) struct UpgradeArgs {
    /// The release to upgrade to, like "26.04". The newest one when left out.
    #[arg(long, value_name = "RELEASE")]
    pub(super) to: Option<String>,
    #[command(flatten)]
    pub(super) risks: RiskOptions,
    #[command(flatten)]
    pub(super) options: ChangeOptions,
}

#[derive(Debug, Args)]
pub(super) struct MigrateArgs {
    /// Use this config instead of the saved one, as in "tuxsculpt plan". Only for when the saved one
    /// isn't valid anymore.
    #[arg(short, long = "config", value_name = "CONFIG")]
    pub(super) config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    pub(super) set: Vec<String>,
    #[command(flatten)]
    pub(super) risks: RiskOptions,
    #[command(flatten)]
    pub(super) options: ChangeOptions,
}

#[derive(Debug, Args)]
pub(super) struct UndoArgs {
    /// The number of the change to undo, with every later one. The last one when left out.
    pub(super) change: Option<u32>,
    #[command(flatten)]
    pub(super) options: ChangeOptions,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    pub(super) secrets_file: Option<PathBuf>,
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
    #[command(flatten)]
    pub(super) options: ChangeOptions,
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
pub(super) use linux::{forget, manage, migrate, rebuild_kernel, status, undo, upgrade};

#[cfg(not(target_os = "linux"))]
pub(super) fn manage(_args: &ManageArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn status(_args: &StatusArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn upgrade(_args: &UpgradeArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn rebuild_kernel(_args: &RebuildArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn migrate(_args: &MigrateArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn undo(_args: &UndoArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn forget(_args: &ForgetArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;

    use jiff::Zoned;
    use serde::Serialize;
    use serde_json::json;

    use super::{
        ChangeOptions, ForgetArgs, ManageArgs, MigrateArgs, RebuildArgs, Reply, StatusArgs,
        UndoArgs, UpgradeArgs,
    };
    use crate::{
        cli::{
            args::LogFormat,
            consent::agree,
            inputs::SystemInputs,
            install::agree_and_apply,
            reply::{INVALID, NOT_READY},
            text, wizard,
        },
        config::{Config, layers},
        detect::linux,
        exec::{self, Changed, Request, Status, Stop},
        plan::Plan,
        readiness::Secrets,
        release::update::{self, Newest},
        wizard::{DEFAULT_FILE, Draft, Outside, System},
    };

    /// Opens the wizard with the settings of this system, and applies what was changed.
    pub(in crate::cli) fn manage(args: &ManageArgs, json: bool) -> Reply {
        if let Some(refusal) = wizard::refusal(args.plain, json) {
            return refusal;
        }
        if let Some(reply) = follow_update() {
            return reply;
        }
        let system = match system() {
            Ok(system) => system,
            Err(stop) => return Reply::stopped(json, &stop),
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
                .unwrap_or_else(Reply::nothing_changed)
            }
            Err(problem) => Reply::failure(false, &[problem], INVALID),
        }
    }

    /// Shows what an update of `tuxsculpt` changes in this system, and does it when the user agrees.
    /// Returns what to print when the wizard can't open after it.
    fn follow_update() -> Option<Reply> {
        let status = exec::status().ok()?;
        // The wizard says what to do about a change that didn't finish.
        if !status.needs_migration || status.unfinished.is_some() {
            return None;
        }
        let plan = match exec::plan_migration(None) {
            Ok(plan) => plan,
            Err(stop) => return Some(Reply::stopped(false, &stop)),
        };
        let mut secrets = Secrets::from_environment();
        let mut agreed = Vec::new();
        if !plan.steps.is_empty() {
            println!(
                "tuxsculpt was updated since version {}. This system has to follow first:\n\n{}",
                status.version,
                text::plan(&plan)
            );
            let other_way = "Use \"tuxsculpt migrate\".".to_owned();
            agreed = match agree(&plan, other_way, &mut secrets, agreed) {
                Ok(Some(agreed)) => agreed,
                Ok(None) => return Some(Reply::nothing_changed()),
                Err(reply) => return Some(reply),
            };
        }
        let request = request(None, agreed, Some(&plan.plan_id), &secrets, LogFormat::Text);
        match exec::migrate(&request) {
            Ok(changed) => {
                println!("{}", text::migrated(&changed));
                None
            }
            Err(stop) => Some(Reply::stopped(false, &stop)),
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

    /// The status, with what's new when the user asked for it.
    #[derive(Serialize)]
    struct Checked {
        #[serde(flatten)]
        status: Status,
        /// The newest `tuxsculpt`.
        #[serde(skip_serializing_if = "Option::is_none")]
        newest: Option<Newest>,
    }

    pub(in crate::cli) fn status(args: &StatusArgs, json: bool) -> Reply {
        let status = match exec::status() {
            Ok(status) => status,
            Err(stop) => return Reply::stopped(json, &stop),
        };
        match args.check_updates.then(update::newest).transpose() {
            Ok(newest) => Reply::result(json, &Checked { status, newest }, |checked| {
                text::status(&checked.status)
                    + &checked.newest.as_ref().map_or_default(text::newest)
            }),
            Err(problem) => Reply::failure(json, &[problem], NOT_READY),
        }
    }

    pub(in crate::cli) fn upgrade(args: &UpgradeArgs, json: bool) -> Reply {
        let release = args.to.as_deref();
        let change = Change {
            options: &args.options,
            config: None,
            agreed: agreed(&args.options, &args.risks.flags()),
            secrets: Secrets::from_environment(),
            text: text::upgraded,
        };
        let plan = || exec::plan_upgrade(release);
        change.run(json, plan, |request| exec::upgrade(release, request))
    }

    pub(in crate::cli) fn migrate(args: &MigrateArgs, json: bool) -> Reply {
        let config = if args.config.is_empty() {
            None
        } else {
            match layers::load(&args.config, &args.set, &SystemInputs) {
                Ok(config) => Some(config),
                Err(problem) => return Reply::failure(json, &[problem], INVALID),
            }
        };
        let config = config.as_ref();
        Change {
            options: &args.options,
            config,
            agreed: agreed(&args.options, &args.risks.flags()),
            secrets: Secrets::from_environment(),
            text: text::migrated,
        }
        .run(json, || exec::plan_migration(config), exec::migrate)
    }

    pub(in crate::cli) fn undo(args: &UndoArgs, json: bool) -> Reply {
        let secrets = match Secrets::load(args.secrets_file.as_deref()) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let change = Change {
            options: &args.options,
            config: None,
            agreed: agreed(&args.options, &[]),
            secrets,
            text: text::undone,
        };
        let plan = || exec::plan_undo(args.change);
        change.run(json, plan, |request| exec::undo(args.change, request))
    }

    pub(in crate::cli) fn rebuild_kernel(args: &RebuildArgs, json: bool) -> Reply {
        let version = args.version.as_deref();
        let change = Change {
            options: &args.options,
            config: None,
            agreed: agreed(&args.options, &[]),
            secrets: Secrets::from_environment(),
            text: text::changed,
        };
        let plan = || exec::plan_kernel_rebuild(version);
        change.run(json, plan, |request| exec::rebuild_kernel(version, request))
    }

    /// Returns the flags that the user agreed with. `more` has those of only 1 command.
    fn agreed(options: &ChangeOptions, more: &[(bool, &'static str)]) -> Vec<&'static str> {
        let flags = [
            (options.yes, "--yes"),
            (options.overwrite_edited_files, "--overwrite-edited-files"),
        ];
        let flags = flags.iter().chain(more).filter(|(is_set, _)| *is_set);
        flags.map(|(_, flag)| *flag).collect()
    }

    /// A command that changes this system.
    struct Change<'a> {
        options: &'a ChangeOptions,
        config: Option<&'a Config>,
        agreed: Vec<&'static str>,
        secrets: Secrets,
        /// Says what was changed.
        text: fn(&Changed) -> String,
    }

    impl Change<'_> {
        /// Shows the plan or changes the system, as the options ask.
        fn run(
            self,
            json: bool,
            plan: impl FnOnce() -> Result<Plan, Stop>,
            change: impl FnOnce(&Request) -> Result<Changed, Stop>,
        ) -> Reply {
            let options = self.options;
            if options.dry_run {
                return match plan() {
                    Ok(plan) => Reply::result(json, &plan, text::plan),
                    Err(stop) => Reply::stopped(json, &stop),
                };
            }
            let id = options.plan_id.as_deref();
            let request = request(
                self.config,
                self.agreed,
                id,
                &self.secrets,
                options.log_format,
            );
            match change(&request) {
                Ok(changed) => Reply::result(json, &changed, self.text),
                Err(stop) => Reply::stopped(json, &stop),
            }
        }
    }

    /// Returns a request to change this system.
    fn request<'a>(
        config: Option<&'a Config>,
        agreed: Vec<&'static str>,
        plan_id: Option<&'a str>,
        secrets: &'a Secrets,
        format: LogFormat,
    ) -> Request<'a> {
        Request {
            config,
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
            Err(stop) => Reply::stopped(json, &stop),
        }
    }
}
