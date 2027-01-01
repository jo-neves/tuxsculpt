//! The command that repairs an installed system.

use clap::{Args, ValueEnum};

use super::reply::Reply;

#[derive(Debug, Args)]
pub(super) struct RescueArgs {
    /// The partition with the system, like "/dev/sda2". Needed when there's more than 1 system.
    #[arg(long, value_name = "PARTITION")]
    system: Option<String>,
    /// Repair something. Repeat it for more than 1 thing.
    #[arg(long, value_enum, value_name = "FIX")]
    fix: Vec<FixArg>,
    /// Agree to the repairs.
    #[arg(long, requires = "fix")]
    yes: bool,
    /// Open a shell inside the system instead.
    #[arg(long, conflicts_with = "fix")]
    shell: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FixArg {
    /// Install the bootloader again.
    Bootloader,
    /// Build the initramfs of every kernel again.
    Initramfs,
    /// Replace the kernel that was compiled from source with the distro's own.
    FallbackKernel,
    /// Replace NVIDIA's driver with an open-source one.
    OpenSourceGraphics,
    /// Go back to before the last change that tuxsculpt made.
    Undo,
}

#[cfg(not(target_os = "linux"))]
pub(super) fn run(_args: &RescueArgs, json: bool) -> Reply {
    Reply::unsupported_host(json)
}

#[cfg(target_os = "linux")]
pub(super) use linux::run;

#[cfg(target_os = "linux")]
mod linux {
    use super::{FixArg, Reply, RescueArgs};
    use crate::{
        cli::{
            DISK_SECRET, DISK_VARIABLE,
            reply::{FAILED, INVALID},
            text,
        },
        exec::{
            Stop,
            rescue::{self, Fix},
        },
        readiness::Secrets,
    };

    impl From<FixArg> for Fix {
        fn from(fix: FixArg) -> Self {
            match fix {
                FixArg::Bootloader => Self::Bootloader,
                FixArg::FallbackKernel => Self::FallbackKernel,
                FixArg::Initramfs => Self::Initramfs,
                FixArg::OpenSourceGraphics => Self::OpenSourceGraphics,
                FixArg::Undo => Self::Undo,
            }
        }
    }

    /// Lists the installed systems and their problems, repairs one, or opens a shell in it.
    pub(in crate::cli) fn run(args: &RescueArgs, json: bool) -> Reply {
        let secrets = match Secrets::load(None) {
            Ok(secrets) => secrets,
            Err(problem) => return Reply::failure(json, &[*problem], INVALID),
        };
        let system = args.system.as_deref();
        if args.shell {
            return match rescue::shell(system, &secrets, DISK_SECRET) {
                Ok(status) => Reply {
                    code: status
                        .code()
                        .and_then(|code| u8::try_from(code).ok())
                        .unwrap_or(FAILED),
                    ..Reply::success(String::new())
                },
                Err(stop) => explained(stop, json),
            };
        }
        if args.fix.is_empty() {
            return match rescue::look(&secrets, DISK_SECRET) {
                Ok(survey) => Reply::result(json, &survey, text::survey),
                Err(stop) => explained(stop, json),
            };
        }
        let fixes: Vec<_> = args.fix.iter().copied().map(Fix::from).collect();
        match rescue::fix(system, &fixes, args.yes, &secrets, DISK_SECRET) {
            Ok(repaired) => Reply::result(json, &repaired, text::repaired),
            Err(stop) => explained(stop, json),
        }
    }

    /// Says how to provide the passphrase, which only the command line knows.
    fn explained(mut stop: Stop, json: bool) -> Reply {
        for problem in &mut stop.problems {
            if problem.code == "missing_secret" {
                problem.fix = Some(format!(
                    "Set the environment variable {DISK_VARIABLE}, then try again."
                ));
            }
        }
        Reply::stopped(json, &stop)
    }
}
