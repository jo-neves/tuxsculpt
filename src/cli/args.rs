//! The arguments that several commands share, and what they mean together.

use std::path::PathBuf;

use clap::{Args, ValueEnum};

#[cfg(target_os = "linux")]
use super::reply::INVALID;
use super::reply::{Refusal, UNSUPPORTED_HOST};
#[cfg(target_os = "linux")]
use crate::{
    config::Config,
    exec::{Format, Request},
    readiness::Secrets,
};
use crate::{detect::Host, diagnostic::Diagnostic, host::Route, plan::Mode};

#[derive(Debug, Args)]
pub(super) struct ConfigArgs {
    /// A config: a file, a preset, an HTTPS address with its hash, or "-" for standard input.
    /// Repeat it to change earlier configs with later ones.
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    pub(super) config: Vec<String>,
    /// Change 1 value, like "kernel.variant=lts".
    #[arg(long, value_name = "FIELD=VALUE")]
    pub(super) set: Vec<String>,
    /// Check against another computer, using the output of "tuxsculpt detect --json" from it.
    #[arg(long, value_name = "FILE")]
    pub(super) hardware: Option<PathBuf>,
    /// Install a system, or change this one. Decided by the config when left out.
    #[arg(long, value_enum, conflicts_with = "hardware")]
    pub(super) mode: Option<ModeArg>,
}

#[derive(Debug, Args)]
#[expect(clippy::struct_excessive_bools, reason = "each one is a flag")]
pub(super) struct ApplyArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(
        short,
        long = "config",
        value_name = "CONFIG",
        required_unless_present_any = ["resume", "from_boot_options"]
    )]
    pub(super) config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE", requires = "config")]
    pub(super) set: Vec<String>,
    /// Install a system, or change this one. Decided by the config when left out.
    #[arg(long, value_enum)]
    mode: Option<ModeArg>,
    /// Only show the plan. Changes nothing.
    #[arg(long, conflicts_with = "resume")]
    pub(super) dry_run: bool,
    /// Agree to install, or to change the system.
    #[arg(long)]
    yes: bool,
    /// Agree to lose the data that the plan erases.
    #[arg(long)]
    i_understand_data_risk: bool,
    /// Agree to run the scripts in the config.
    #[arg(long)]
    allow_scripts: bool,
    /// Agree to change how the system starts, or something else that can break it.
    #[arg(long)]
    allow_risky_changes: bool,
    /// Agree to replace files that were edited since tuxsculpt wrote them.
    #[arg(long)]
    overwrite_edited_files: bool,
    /// Stop if the plan isn't this one anymore.
    #[arg(long, value_name = "ID")]
    pub(super) plan_id: Option<String>,
    /// Continue an interrupted install or change.
    #[arg(long)]
    pub(super) resume: bool,
    /// A JSON file with the value of each secret, by name.
    #[arg(long, value_name = "FILE")]
    pub(super) secrets_file: Option<PathBuf>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    auto_install_tools: bool,
    /// Choose where the install runs. From Windows and macOS, it's "reboot" when left out.
    #[arg(long, value_enum, conflicts_with_all = ["dry_run", "auto_install_tools"])]
    via: Option<Via>,
    /// The toolbox to use, from the same tuxsculpt version: "toolbox.squashfs" for "direct",
    /// "tuxsculpt.iso" for "reboot" and "toolbox-wsl.tar.gz" for "wsl". Downloaded when left out.
    #[arg(long, value_name = "FILE", requires = "via")]
    pub(super) toolbox: Option<PathBuf>,
    /// Keep the secrets in the toolbox until it installs, so that it doesn't ask for them. Only for
    /// "reboot".
    #[arg(long)]
    pub(super) include_secrets: bool,
    /// Read the config's address, and what you agree to, from the boot options. For installs that
    /// start over the network.
    #[arg(long, conflicts_with_all = [
        "config", "set", "mode", "dry_run", "yes", "i_understand_data_risk", "allow_scripts",
        "allow_risky_changes", "overwrite_edited_files", "resume", "via",
    ])]
    pub(super) from_boot_options: bool,
    /// How to show progress.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
}

#[derive(Debug, Args)]
pub(super) struct PreflightArgs {
    /// A config, as in "tuxsculpt plan".
    #[arg(short, long = "config", value_name = "CONFIG", required = true)]
    pub(super) config: Vec<String>,
    /// Change 1 value, as in "tuxsculpt plan".
    #[arg(long, value_name = "FIELD=VALUE")]
    pub(super) set: Vec<String>,
    /// Install missing programs. Only works on a live system.
    #[arg(long)]
    pub(super) auto_install_tools: bool,
}

impl ApplyArgs {
    /// Returns what "plan" would be asked, for only showing the plan.
    pub(super) fn into_plan_args(self) -> ConfigArgs {
        ConfigArgs {
            config: self.config,
            set: self.set,
            hardware: None,
            mode: self.mode,
        }
    }

    /// Returns how to install from Windows or macOS. Fails for what only works on Linux.
    pub(super) fn route(&self, host: Option<Host>) -> Result<Route, Refusal> {
        let refuse = |message: &str, fix: &str| {
            let problem = Diagnostic::general("unsupported_host", message.to_owned()).fix(fix);
            Err((vec![problem], UNSUPPORTED_HOST))
        };
        let manages = matches!(self.mode, Some(ModeArg::Manage));
        if self.resume || self.from_boot_options || manages || self.via == Some(Via::Direct) {
            return refuse(
                "This only works on Linux.",
                "To install from here, use \"--via reboot\".",
            );
        }
        if self.via != Some(Via::Wsl) {
            return Ok(Route::Restart);
        }
        if host != Some(Host::Windows) {
            return refuse("Only Windows has WSL.", "Use \"--via reboot\".");
        }
        Ok(Route::Wsl)
    }

    /// Returns whether to install in the toolbox. Fails for what only works from Windows and macOS.
    #[cfg(target_os = "linux")]
    pub(super) fn uses_toolbox(&self) -> Result<bool, Refusal> {
        if matches!(self.via, Some(Via::Reboot | Via::Wsl)) || self.include_secrets {
            let message = "This only works from Windows and macOS.".to_owned();
            let problem = Diagnostic::general("unsupported_host", message)
                .fix("On Linux, use \"--via direct\", or no \"--via\" at all.");
            return Err((vec![problem], UNSUPPORTED_HOST));
        }
        if self.via.is_some() && matches!(self.mode, Some(ModeArg::Manage)) {
            let message = "The toolbox can only install a system, not change this one.".to_owned();
            let problem = Diagnostic::general("usage", message)
                .fix("Remove \"--via\" and \"--toolbox\", or use \"--mode install\".");
            return Err((vec![problem], INVALID));
        }
        Ok(self.via.is_some())
    }

    /// Returns what to ask of the installer, with a config that was loaded already.
    #[cfg(target_os = "linux")]
    pub(super) fn request<'a>(
        &'a self,
        config: Option<&'a Config>,
        secrets: &'a Secrets,
    ) -> Request<'a> {
        Request {
            config,
            mode: self.mode.map(Mode::from),
            resume: self.resume,
            plan_id: self.plan_id.as_deref(),
            agreed: self.agreed(),
            secrets,
            install_tools: self.auto_install_tools,
            hardware: None,
            format: self.log_format.into(),
        }
    }

    /// Returns whether progress is for programs, instead of for people.
    pub(super) const fn logs_json(&self) -> bool {
        matches!(self.log_format, LogFormat::Json)
    }

    /// Returns the flags that were given to agree to something.
    pub(super) fn agreed(&self) -> Vec<&'static str> {
        let flags = [
            (self.yes, "--yes"),
            (self.i_understand_data_risk, "--i-understand-data-risk"),
            (self.allow_scripts, "--allow-scripts"),
            (self.allow_risky_changes, "--allow-risky-changes"),
            (self.overwrite_edited_files, "--overwrite-edited-files"),
        ];
        let given = flags.into_iter().filter(|(is_given, _)| *is_given);
        given.map(|(_, flag)| flag).collect()
    }
}

/// Where an install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum Via {
    /// In the toolbox, on a running Linux. Installs to another disk.
    Direct,
    /// In the toolbox, after a restart. From Windows, or macOS on an Intel Mac.
    Reboot,
    /// In the toolbox, in WSL while Windows runs. Installs to a second disk inside the computer.
    Wsl,
}

/// Whether a config is for a new system or for this one.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum ModeArg {
    /// Install a system.
    Install,
    /// Change the system you're using.
    Manage,
}

impl From<ModeArg> for Mode {
    fn from(mode: ModeArg) -> Self {
        match mode {
            ModeArg::Install => Self::Install,
            ModeArg::Manage => Self::Manage,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(super) enum LogFormat {
    /// For people.
    Text,
    /// One JSON object on each line.
    Json,
}

#[cfg(target_os = "linux")]
impl From<LogFormat> for Format {
    fn from(format: LogFormat) -> Self {
        match format {
            LogFormat::Text => Self::Text,
            LogFormat::Json => Self::Json,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        args: ApplyArgs,
    }

    fn apply(flags: &str) -> ApplyArgs {
        let words = format!("tuxsculpt -c my.json {flags}");
        Line::parse_from(words.split_whitespace()).args
    }

    fn code(refused: &Refusal) -> (&'static str, u8) {
        (refused.0[0].code, refused.1)
    }

    #[test]
    fn windows_and_macos_install_after_a_restart_unless_wsl_is_chosen() {
        let route = |flags, host| apply(flags).route(Some(host));
        assert!(matches!(route("", Host::Macos), Ok(Route::Restart)));
        assert!(matches!(
            route("--via reboot", Host::Windows),
            Ok(Route::Restart)
        ));
        assert!(matches!(route("--via wsl", Host::Windows), Ok(Route::Wsl)));
        for flags in ["--via wsl", "--via direct", "--resume", "--mode manage"] {
            let refused = route(flags, Host::Macos).err().unwrap();
            assert_eq!(code(&refused), ("unsupported_host", UNSUPPORTED_HOST));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_toolbox_only_installs_and_only_when_asked() {
        assert!(!apply("").uses_toolbox().unwrap());
        assert!(!apply("--mode manage").uses_toolbox().unwrap());
        assert!(apply("--via direct").uses_toolbox().unwrap());
        for (flags, expected) in [
            ("--via reboot", ("unsupported_host", UNSUPPORTED_HOST)),
            ("--include-secrets", ("unsupported_host", UNSUPPORTED_HOST)),
            ("--via direct --mode manage", ("usage", INVALID)),
        ] {
            let refused = apply(flags).uses_toolbox().err().unwrap();
            assert_eq!(code(&refused), expected, "{flags}");
        }
    }

    #[test]
    fn only_the_flags_that_were_given_count_as_agreed() {
        assert_eq!(apply("").agreed(), [] as [&str; 0]);
        assert_eq!(
            apply("--allow-scripts --yes").agreed(),
            ["--yes", "--allow-scripts"]
        );
    }
}
