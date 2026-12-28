//! Installs to another disk from a running Linux, inside the toolbox: a small system with every
//! program that an install needs. Nothing is installed on the computer it runs on.

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::Duration,
};

use rustix::process::{Pid, Signal, kill_process_group};

use super::{
    FOLDER, Failure, Format, INSTALL_NEEDS_ROOT, Job, Request, Stop,
    cancel::Cancel,
    command::{Cmd, Runner, System},
    job_to_recover,
    journal::Journal,
    needs_root, no_signals, preflight, prepare, private_file,
};
use crate::{
    config::Config,
    detect::linux,
    diagnostic::Diagnostic,
    plan::{Action, Plan},
    release::Release,
};

/// Mounts the toolbox and starts a program in it.
const ENTER: &str = include_str!("toolbox.sh");
/// Where the toolbox is mounted.
const MOUNT: &str = "/run/tuxsculpt/toolbox";
/// The config with its layers merged. The files it came from aren't in the toolbox.
const CONFIG: &str = "/run/tuxsculpt/config.json";
/// How the script ends when `tuxsculpt` didn't start: it failed, or there was nothing to run.
const NOT_STARTED: [u8; 3] = [1, 126, 127];
/// Where a downloaded toolbox is kept, for the next install and for "--resume".
const CACHE: &str = "/var/cache/tuxsculpt";
/// The toolbox's name in a release.
const NAME: &str = "toolbox.squashfs";
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Does what `request` asks for inside the toolbox at `toolbox`, or in the one of this version's
/// release when it's `None`. `options` are the options of "tuxsculpt apply" that don't depend on the
/// route, and `files` the paths in them. Returns its exit code. It prints the results itself.
pub(crate) fn apply(
    request: &Request,
    toolbox: Option<&Path>,
    options: Vec<OsString>,
    files: &[PathBuf],
) -> Result<u8, Stop> {
    let mut shared = if request.resume {
        // Reading the journal needs it. A new plan is checked first, as without the toolbox.
        if !preflight::is_root() {
            return Err(Stop::not_ready(needs_root(INSTALL_NEEDS_ROOT)));
        }
        // The toolbox explains what's wrong with a journal that can't be read.
        let journal = Journal::read(Path::new(FOLDER)).ok().flatten();
        files_to_continue(journal.as_ref(), request.config)
    } else {
        Vec::new()
    };
    let mut arguments: Vec<OsString> = ["tuxsculpt", "apply", "--mode", "install"]
        .map(OsString::from)
        .into();
    arguments.extend(options);
    if !request.resume {
        // The programs in the toolbox only see its own mounts, so this is where a disk that's in use
        // is noticed. The ID then makes sure that the toolbox installs exactly this.
        let config = request.config.cloned().unwrap_or_default();
        let job = Job::new(&config, linux::detect().ok(), jiff::Zoned::now().date())?;
        job.check(request)?;
        shared.extend(plan_files(&job.plan));
        arguments.extend(["--plan-id".into(), job.plan.plan_id.into()]);
    }
    if !preflight::is_root() {
        return Err(Stop::not_ready(needs_root(INSTALL_NEEDS_ROOT)));
    }
    // Before the download, which takes long.
    check_shared(&shared)?;
    let lock = prepare()?;
    let toolbox = match toolbox {
        Some(path) => std::path::absolute(path).unwrap_or_else(|_| path.to_owned()),
        None => download(request.format)?,
    };
    check_toolbox(&toolbox)?;
    // The install in the toolbox takes the lock again, because it uses the same folder.
    drop(lock);
    shared.push(FOLDER.into());
    shared.extend(files.iter().cloned());
    let input = request.config.map(save_config).transpose()?;
    if input.is_some() {
        // Not as a file, because its paths would then start in that file's folder.
        arguments.extend(["--config".into(), "-".into()]);
    }
    let result = enter(&toolbox, &shared, &arguments, input);
    // It can have password hashes.
    let removed = std::fs::remove_file(CONFIG);
    if let Err(error) = removed
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "Couldn't remove the merged config");
    }
    result
}

/// Returns where the toolbox of this version's release is, after downloading it if needed.
fn download(format: Format) -> Result<PathBuf, Stop> {
    let path = PathBuf::from(CACHE).join(NAME);
    if format == Format::Text {
        eprintln!(
            "Downloading the toolbox to {}, unless it's already there. It has about 700 MB.",
            path.display()
        );
    }
    Release::this_one("--toolbox")
        .save(NAME, &path)
        .map_err(Stop::not_ready)?;
    Ok(path)
}

/// Returns the paths that the steps of an interrupted install need. None when its plan can't be made
/// again, which the toolbox then explains.
fn files_to_continue(journal: Option<&Journal>, config: Option<&Config>) -> Vec<PathBuf> {
    let job = match (journal, config) {
        (Some(journal), config) => Job::new(
            config.unwrap_or(&journal.config),
            journal.hardware.clone(),
            journal.date,
        ),
        // This computer restarted since.
        (None, Some(config)) => {
            job_to_recover(config, linux::detect().ok(), jiff::Zoned::now().date())
        }
        (None, None) => return Vec::new(),
    };
    job.map_or_else(|_| Vec::new(), |job| plan_files(&job.plan))
}

/// Returns the paths of this computer that a plan reads or writes. A config can have relative ones.
fn plan_files(plan: &Plan) -> Vec<PathBuf> {
    let absolute = |path: &str| std::path::absolute(path).unwrap_or_else(|_| path.into());
    let paths = plan.steps.iter().filter_map(|step| match &step.action {
        Action::CopyFile { source, .. } => Some(absolute(source)),
        Action::RunScript { path } => Some(absolute(path)),
        // The image is new, so its folder is what can be shared.
        Action::CreateImage { path, .. } => absolute(path).parent().map(Path::to_owned),
        _ => None,
    });
    paths.collect()
}

/// Refuses to share the root folder, which would cover the toolbox.
fn check_shared(shared: &[PathBuf]) -> Result<(), Stop> {
    if !shared.iter().any(|path| path == Path::new("/")) {
        return Ok(());
    }
    let message = "The toolbox can't write a disk image to the root folder.".to_owned();
    let problem = Diagnostic::error("image_in_root_folder", "disk.image.path", message);
    Err(Stop::not_ready(problem.fix(
        "Use a file in another folder, like \"/var/tmp/system.qcow2\".",
    )))
}

fn check_toolbox(toolbox: &Path) -> Result<(), Stop> {
    let args = ["--match-tag", "TYPE", "--output", "value", "--"];
    let args = args.map(str::to_owned).into_iter();
    let command = Cmd::new("blkid", args.chain([toolbox.display().to_string()]));
    let system = System {
        cancel: Cancel::default(),
    };
    // It prints nothing and fails for a file without a filesystem.
    if toolbox.is_file()
        && system
            .run(&command)
            .is_ok_and(|kind| kind.trim() == "squashfs")
    {
        return Ok(());
    }
    let message = format!("{} isn't a tuxsculpt toolbox.", toolbox.display());
    let problem = Diagnostic::general("invalid_toolbox", message);
    Err(Stop::not_ready(problem.fix(
        "Use the file \"toolbox.squashfs\" of the same tuxsculpt version.",
    )))
}

/// Saves the config, and opens it for the program in the toolbox.
fn save_config(config: &Config) -> Result<File, Stop> {
    let saved = serde_json::to_string(config)
        .map_err(io::Error::other)
        .and_then(|text| private_file::write(Path::new(CONFIG), &text))
        .and_then(|()| File::open(CONFIG));
    saved.map_err(|error| {
        let message = format!("Couldn't pass the config to the toolbox: {error}.");
        Stop::not_ready(Diagnostic::general("folder_not_usable", message))
    })
}

/// Runs a program in the toolbox, with the paths in `shared` at the same place as here. It starts in
/// the same folder and reads `input`.
fn enter(
    toolbox: &Path,
    shared: &[PathBuf],
    arguments: &[OsString],
    input: Option<File>,
) -> Result<u8, Stop> {
    let failed = |error: io::Error| {
        let message = format!("Couldn't start the toolbox: {error}.");
        Stop::not_ready(Diagnostic::general("toolbox_failed", message))
    };
    let cancel = Cancel::default();
    cancel.listen().map_err(|error| no_signals(&error))?;
    std::fs::create_dir_all(MOUNT).map_err(failed)?;
    let folder = std::env::current_dir().map_err(failed)?;
    let mut command = command(toolbox, &folder, shared, arguments);
    command.stdin(input.map_or_else(Stdio::null, Stdio::from));
    let status = run(&mut command, &cancel).map_err(failed)?;
    // Without a code, something else stopped it.
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    if code.is_some_and(|code| NOT_STARTED.contains(&code)) {
        let message = "Couldn't open the toolbox. The reason is above.".to_owned();
        let fix = "This Linux needs support for squashfs and overlay filesystems. You can also start from the ISO instead.";
        return Err(Stop::not_ready(
            Diagnostic::general("toolbox_failed", message).fix(fix),
        ));
    }
    code.ok_or_else(|| {
        let problem = Failure::problem("toolbox_failed", format!("The toolbox stopped: {status}."));
        Stop::new(super::Reason::Failed, vec![problem.into_diagnostic()])
    })
}

/// Returns the command that enters the toolbox, in new mount and process namespaces.
fn command(toolbox: &Path, folder: &Path, shared: &[PathBuf], arguments: &[OsString]) -> Command {
    let mut command = Command::new("unshare");
    command
        .args(["--mount", "--propagation", "private", "--pid", "--fork"])
        .args(["--kill-child", "--", "sh", "-c", ENTER, "sh"])
        .arg(toolbox)
        .arg(MOUNT)
        .arg(folder)
        .arg(shared.len().to_string())
        .args(shared)
        .args(arguments)
        // The toolbox has its programs in these folders, whatever this computer uses.
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .process_group(0);
    command
}

/// Waits for a program. Passes on each request to stop, so that it can finish its step.
fn run(command: &mut Command, cancel: &Cancel) -> io::Result<ExitStatus> {
    let mut child = command.spawn()?;
    let group = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    let mut passed_on = 0;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        while passed_on < cancel.requests() {
            passed_on += 1;
            if let Some(group) = group {
                // Fails when it just ended, which the next check notices.
                let _ = kill_process_group(group, Signal::TERM);
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::exec::testing::{TODAY, config, plan_for};

    #[test]
    fn the_files_of_a_plan_are_shared() {
        let plan = plan_for(&json!({ "post_install": {
            "scripts": ["/srv/setup.sh"],
            "files": [{ "source": "/srv/motd", "destination": "/etc/motd" }],
        } }));
        assert_eq!(
            plan_files(&plan),
            [PathBuf::from("/srv/motd"), "/srv/setup.sh".into()]
        );
        let image = plan_for(&json!({ "disk": {
            "target": "image",
            "image": { "path": "/srv/images/a.raw", "format": "raw", "size": "20G" },
        } }));
        assert_eq!(plan_files(&image), [PathBuf::from("/srv/images")]);
    }

    #[test]
    fn relative_paths_are_shared_from_the_current_folder() {
        let here = std::env::current_dir().unwrap();
        let script = plan_for(&json!({ "post_install": { "scripts": ["setup.sh"] } }));
        assert_eq!(plan_files(&script), [here.join("setup.sh")]);
        let image = plan_for(&json!({ "disk": {
            "target": "image",
            "image": { "path": "a.raw", "format": "raw", "size": "20G" },
        } }));
        assert_eq!(plan_files(&image), [here]);
    }

    #[test]
    fn the_root_folder_never_covers_the_toolbox() {
        assert!(check_shared(&["/srv".into()]).is_ok());
        let stop = check_shared(&["/srv".into(), "/".into()]).unwrap_err();
        assert_eq!(stop.problems[0].code, "image_in_root_folder");
    }

    #[test]
    fn an_install_that_continues_has_its_files_too() {
        let config = config(&json!({ "post_install": { "scripts": ["/srv/setup.sh"] } }));
        let journal = Journal::new("id", TODAY, &config, None);
        let script = [PathBuf::from("/srv/setup.sh")];
        assert_eq!(files_to_continue(Some(&journal), None), script);
        assert_eq!(files_to_continue(Some(&journal), Some(&config)), script);
        assert_eq!(files_to_continue(None, None), [] as [PathBuf; 0]);
    }

    #[test]
    fn paths_reach_the_script_as_they_are() {
        let shared = [PathBuf::from("/srv/my files")];
        let command = command(
            Path::new("/a b"),
            Path::new("/my folder"),
            &shared,
            &["tuxsculpt".into(), "$HOME".into()],
        );
        let args: Vec<_> = command.get_args().collect();
        let after = args.iter().position(|arg| *arg == "/a b").unwrap();
        assert_eq!(
            args[after..],
            [
                "/a b",
                MOUNT,
                "/my folder",
                "1",
                "/srv/my files",
                "tuxsculpt",
                "$HOME"
            ]
        );
    }

    #[test]
    fn a_request_to_stop_is_passed_on() {
        let cancel = Cancel::default();
        cancel.request();
        let mut command = Command::new("sleep");
        command.arg("30").process_group(0);
        let start = Instant::now();
        let status = run(&mut command, &cancel).unwrap();
        assert!(!status.success());
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_program_that_ends_gives_its_exit_code() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 5"]).process_group(0);
        let status = run(&mut command, &Cancel::default()).unwrap();
        assert_eq!(status.code(), Some(5));
    }

    #[test]
    fn a_toolbox_that_does_not_open_is_not_an_exit_code_of_tuxsculpt() {
        let mut command = Command::new("sh");
        // The folder doesn't exist, so nothing is mounted, even as root.
        command.args([
            "-c",
            ENTER,
            "sh",
            "/missing",
            "/missing/folder",
            "/",
            "0",
            "true",
        ]);
        let output = command.output().unwrap();
        assert_ne!(String::from_utf8_lossy(&output.stderr), "");
        let code = output.status.code().unwrap();
        assert!(NOT_STARTED.map(i32::from).contains(&code), "{code}");
    }
}
