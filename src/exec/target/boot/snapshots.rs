//! Snapshots of the system, with Snapper or Timeshift.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, SystemTime},
};

use rustix::fs::{
    AtFlags, CWD, Timespec, Timestamps, UTIME_OMIT, XattrFlags, lgetxattr, lgetxattr_query,
    llistxattr, llistxattr_query, lsetxattr, utimensat,
};
use serde_json::json;

use super::Startup;
use crate::exec::{Failure, succeeded, target::chroot::Chroot};

const TIMESHIFT: &str = "/etc/timeshift/timeshift.json";
/// The only name of the root subvolume that Timeshift knows.
const TIMESHIFT_ROOT: &str = "@";
/// Timeshift only adds this itself when someone opens it.
const TIMESHIFT_SCHEDULE: &str = "# Written by tuxsculpt. Takes the snapshots that are due.
SHELL=/bin/sh
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
MAILTO=\"\"

0 * * * * root timeshift --check --scripted
";
const CONFIG_FILE: &str = "/etc/snapper/configs/root";
/// What going back to a snapshot leaves alone: the users' own files, the records and logs of what
/// happened, and the accounts, whose passwords may be newer.
const KEPT: [&str; 13] = [
    "/home",
    "/root",
    "/boot",
    "/var/lib/tuxsculpt",
    "/var/log",
    "/.snapshots",
    "/etc/passwd",
    "/etc/shadow",
    "/etc/group",
    "/etc/gshadow",
    "/etc/subuid",
    "/etc/subgid",
    "/run",
];

/// Sets up snapshots of the root subvolume.
pub(in crate::exec::target) fn configure(chroot: Chroot) -> Result<(), Failure> {
    // Snapper refuses to set it up twice.
    if succeeded(chroot.run("test", ["-e", CONFIG_FILE]))? {
        return Ok(());
    }
    snapper(chroot, &["create-config", "/"]).map(|_| ())
}

/// Makes Timeshift take a snapshot every week and keep 3, on the system's own disk. It leaves out
/// home folders. On btrfs it uses btrfs' snapshots, and otherwise it copies the files.
pub(in crate::exec::target) fn configure_timeshift(
    chroot: Chroot,
    startup: &Startup,
) -> Result<(), Failure> {
    let text = |is_on: bool| if is_on { "true" } else { "false" };
    let settings = json!({
        "backup_device_uuid": startup.root_id,
        "parent_device_uuid": startup.luks_id.unwrap_or_default(),
        "do_first_run": "false",
        "btrfs_mode": text(startup.subvolume == Some(TIMESHIFT_ROOT)),
        "stop_cron_emails": "true",
        "schedule_monthly": "false",
        "schedule_weekly": "true",
        "schedule_daily": "false",
        "schedule_hourly": "false",
        "schedule_boot": "false",
        "count_monthly": "2",
        "count_weekly": "3",
        "count_daily": "5",
        "count_hourly": "6",
        "count_boot": "5",
        "exclude": [],
        "exclude-apps": [],
    });
    chroot.write(TIMESHIFT, "0644", format!("{settings:#}\n"))?;
    chroot.write("/etc/cron.d/timeshift-hourly", "0644", TIMESHIFT_SCHEDULE)
}

/// Takes a snapshot, and returns its number. `before` is the one it makes a pair with.
pub(in crate::exec) fn take(
    chroot: Chroot,
    description: &str,
    before: Option<u32>,
) -> Result<u32, Failure> {
    let pair = before.map(|number| number.to_string());
    let kind: &[&str] = match &pair {
        None => &["--type", "pre"],
        Some(number) => &["--type", "post", "--pre-number", number],
    };
    let options = [
        "--cleanup-algorithm",
        "number",
        "--print-number",
        "--description",
        description,
    ];
    let output = snapper(chroot, &[&["create"], kind, &options].concat())?;
    output.trim().parse().map_err(|_| {
        Failure::problem(
            "no_snapshot",
            format!("Snapper didn't say which snapshot it took: {output:?}."),
        )
    })
}

/// Returns whether a snapshot is still there. Snapper removes old ones.
pub(in crate::exec) fn is_there(chroot: Chroot, number: u32) -> Result<bool, Failure> {
    let folder = format!("/.snapshots/{number}/snapshot");
    succeeded(chroot.run("test", ["-d", &folder]))
}

/// Puts back what changed between the snapshot `before` and the snapshot `after`, or until now.
pub(in crate::exec) fn go_back(
    chroot: Chroot,
    root: &Path,
    before: u32,
    after: Option<u32>,
) -> Result<(), Failure> {
    show_overlooked(chroot, root, before, after)?;
    // Snapper calls the running system 0.
    let range = format!("{before}..{}", after.unwrap_or_default());
    let status = snapper(chroot, &["status", &range])?;
    let files = changed_files(&status);
    if files.is_empty() {
        return Ok(());
    }
    // In a file, because there can be more than fit in a command.
    let args = [
        "--no-dbus",
        "--config",
        "root",
        "undochange",
        "--input",
        "/dev/stdin",
        &range,
    ];
    let undo = Chroot::command("snapper", args).input(files.clone());
    chroot.runner.run(&undo.must_finish())?;
    let snapshot = root.join(format!(".snapshots/{before}/snapshot"));
    for path in files.lines().filter_map(path_in) {
        let inside = path.trim_start_matches('/');
        restore_attributes(&snapshot.join(inside), &root.join(inside)).map_err(|error| {
            let message = format!("Couldn't put back {path}: {error}.");
            Failure::problem("snapshot_not_restored", message)
        })?;
    }
    Ok(())
}

/// Gives a file that Snapper put back the attributes it had. Snapper creates changed files again, and
/// leaves out the labels of `SELinux` and the capabilities of programs.
fn restore_attributes(old: &Path, new: &Path) -> io::Result<()> {
    let kind = match old.symlink_metadata() {
        Ok(old) => old.file_type(),
        // The change created it, so it's gone.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // Snapper leaves out sockets and pipes, which programs create again when they start.
    if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
        return Ok(());
    }
    new.symlink_metadata()?;
    let mut names = vec![0; llistxattr_query(old)?];
    let length = llistxattr(old, &mut names)?;
    for name in names[..length].split(|byte| *byte == 0) {
        if name.is_empty() {
            continue;
        }
        let value = attribute(old, name)?;
        if attribute(new, name).ok().as_ref() != Some(&value) {
            lsetxattr(new, name, &value, XattrFlags::empty())?;
        }
    }
    Ok(())
}

fn attribute(path: &Path, name: &[u8]) -> io::Result<Vec<u8>> {
    let mut value = vec![0; lgetxattr_query(path, name)?];
    let length = lgetxattr(path, name, &mut value)?;
    value.truncate(length);
    Ok(value)
}

/// Changes when a file or link was modified, without following links.
fn set_time(path: &Path, time: SystemTime) -> io::Result<()> {
    let since = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        last_modification: Timespec::try_from(since).map_err(io::Error::other)?,
    };
    utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)
}

/// Makes Snapper see every file that changed. It takes files with the same time for equal, but distros
/// give the files of a package the same time when they build it again. What it overlooks would stay
/// behind, without the libraries it needs.
fn show_overlooked(
    chroot: Chroot,
    root: &Path,
    before: u32,
    after: Option<u32>,
) -> Result<(), Failure> {
    let folder = |number: u32| root.join(format!(".snapshots/{number}"));
    let failure = |error: io::Error| {
        let message = format!("Couldn't compare this system with snapshot {before}: {error}.");
        Failure::problem("snapshot_not_compared", message)
    };
    let old = folder(before).join("snapshot");
    let Some(after) = after else {
        return touch_overlooked(&old, root, Path::new("/")).map_err(failure);
    };
    let set_read_only = |value| {
        let snapshot = format!("/.snapshots/{after}/snapshot");
        let args = ["property", "set", "-t", "subvol", &snapshot, "ro", value];
        chroot.run("btrfs", args).map(|_| ())
    };
    set_read_only("false")?;
    let new = folder(after);
    let touched = touch_overlooked(&old, &new.join("snapshot"), Path::new("/"))
        .and_then(|()| forget_comparison(&new, before));
    set_read_only("true")?;
    touched.map_err(failure)
}

/// Gives the files in `folder` of `new` another time when they differ from `old` and have the same one.
fn touch_overlooked(old: &Path, new: &Path, folder: &Path) -> io::Result<()> {
    let inside = |root: &Path, path: &Path| root.join(path.strip_prefix("/").unwrap_or(path));
    for entry in fs::read_dir(inside(old, folder))? {
        let entry = entry?;
        let path = folder.join(entry.file_name());
        if is_kept(&path.to_string_lossy()) {
            continue;
        }
        let (old_path, new_path) = (entry.path(), inside(new, &path));
        let was = entry.metadata()?;
        let is = match new_path.symlink_metadata() {
            Ok(is) => is,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        // Snapper sees a file of another type by itself.
        if was.file_type() != is.file_type() {
            continue;
        }
        if was.is_dir() {
            touch_overlooked(old, new, &path)?;
            continue;
        }
        let time = is.modified()?;
        // A file that nothing replaced is the same one in the snapshot.
        let is_same_file = was.ino() == is.ino() && was.ctime() == is.ctime();
        if was.modified()? != time || is_same_file {
            continue;
        }
        let is_equal = if was.is_symlink() {
            fs::read_link(&old_path)? == fs::read_link(&new_path)?
        } else if was.is_file() {
            was.len() == is.len() && has_same_content(&old_path, &new_path)?
        } else {
            true
        };
        if !is_equal {
            set_time(&new_path, time + Duration::from_secs(1))?;
        }
    }
    Ok(())
}

fn has_same_content(one: &Path, other: &Path) -> io::Result<bool> {
    let (mut one, mut other) = (
        BufReader::new(File::open(one)?),
        BufReader::new(File::open(other)?),
    );
    loop {
        let (left, right) = (one.fill_buf()?, other.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..length] != right[..length] {
            return Ok(false);
        }
        one.consume(length);
        other.consume(length);
    }
}

/// Removes what Snapper saved when it compared the snapshot in `folder` with snapshot `before`.
fn forget_comparison(folder: &Path, before: u32) -> io::Result<()> {
    let saved = format!("filelist-{before}.txt");
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&saved) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Returns whether going back leaves `path` alone.
fn is_kept(path: &str) -> bool {
    KEPT.iter().any(|folder| {
        let rest = path.strip_prefix(folder);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Returns the path in a line of `snapper status`.
fn path_in(line: &str) -> Option<&str> {
    line.find('/').map(|start| &line[start..])
}

/// Returns the lines of `snapper status` for the files to put back.
fn changed_files(status: &str) -> String {
    let lines = status
        .lines()
        .filter(|line| path_in(line).is_some_and(|path| !is_kept(path)));
    lines.fold(String::new(), |mut text, line| {
        text.push_str(line);
        text.push('\n');
        text
    })
}

/// Runs Snapper without its service, which isn't there while installing.
fn snapper(chroot: Chroot, args: &[&str]) -> Result<String, Failure> {
    let options = ["--no-dbus", "--config", "root"];
    let command = Chroot::command("snapper", options.into_iter().chain(args.iter().copied()));
    chroot.runner.run(&command)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::exec::{target::storage::StartDisk, testing::Recorder};

    #[test]
    fn timeshift_uses_btrfs_only_with_the_subvolume_it_knows() {
        for (subvolume, mode) in [
            (Some("@"), "true"),
            (Some("root"), "false"),
            (None, "false"),
        ] {
            let runner = Recorder::default();
            let startup = Startup {
                disk: StartDisk {
                    path: "/dev/sda",
                    esp_number: None,
                    esp_id: None,
                    bios_partition: None,
                },
                copies: &[],
                all_esp_ids: &[],
                arrays: &[],
                root_id: "root-id",
                luks_id: Some("luks-id"),
                root_volume: None,
                resume: None,
                subvolume,
                has_firmware_access: false,
                esp: "",
                kernels: "",
                kernels_id: None,
                windows: None,
            };
            configure_timeshift(Chroot { runner: &runner }, &startup).unwrap();
            let settings = runner.find(TIMESHIFT);
            for part in [
                "\"backup_device_uuid\": \"root-id\"",
                "\"parent_device_uuid\": \"luks-id\"",
                &format!("\"btrfs_mode\": \"{mode}\""),
            ] {
                assert!(settings.has_input(part), "{subvolume:?}: {part}");
            }
            assert!(
                runner
                    .find("/etc/cron.d/timeshift-hourly")
                    .has_input("timeshift --check --scripted\n")
            );
        }
    }

    #[test]
    fn snapshots_are_only_set_up_once() {
        let runner = Recorder::default().fail("test -e");
        configure(Chroot { runner: &runner }).unwrap();
        runner.find("snapper --no-dbus --config root create-config /");
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }).unwrap();
        assert!(!runner.lines().concat().contains("create-config"));
    }

    #[test]
    fn snapshots_of_a_change_are_a_pair() {
        let runner = Recorder::default().answer("snapper", "7\n");
        let chroot = Chroot { runner: &runner };
        assert_eq!(take(chroot, "Before", None).unwrap(), 7);
        assert_eq!(take(chroot, "After", Some(7)).unwrap(), 7);
        runner.find("--type pre ");
        runner.find("--type post --pre-number 7 ");
    }

    /// Creates a system with snapshot 3 from before a change, and snapshot 4 from after it.
    fn system() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for folder in [
            "usr",
            ".snapshots/3/snapshot/usr",
            ".snapshots/4/snapshot/usr",
        ] {
            fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        root
    }

    /// The time that a distro gives every file of a package, also when it builds it again.
    fn package_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        set_time(path, package_time()).unwrap();
    }

    fn link(path: &Path, target: &str) {
        symlink(target, path).unwrap();
        set_time(path, package_time()).unwrap();
    }

    fn time(path: &Path) -> SystemTime {
        path.symlink_metadata().unwrap().modified().unwrap()
    }

    /// Otherwise they stay as they are, and programs miss the libraries they need.
    #[test]
    fn going_back_sees_files_that_changed_without_a_new_time() {
        for (after, changed) in [(Some(4), ".snapshots/4/snapshot/usr"), (None, "usr")] {
            let root = system();
            let old = root.path().join(".snapshots/3/snapshot/usr");
            let new = root.path().join(changed);
            write(&old.join("sudo"), "old");
            write(&new.join("sudo"), "new");
            link(&old.join("lib.so"), "lib.so.1");
            link(&new.join("lib.so"), "lib.so.2");
            write(&old.join("same"), "same");
            write(&new.join("same"), "same");

            let runner = Recorder::default().answer("status", "");
            go_back(Chroot { runner: &runner }, root.path(), 3, after).unwrap();
            let is_seen = |name: &str| time(&new.join(name)) != time(&old.join(name));
            assert!(is_seen("sudo") && is_seen("lib.so"), "{after:?}");
            assert!(!is_seen("same"), "{after:?}");
            assert_eq!(time(&old.join("sudo")), package_time());
        }
    }

    #[test]
    fn going_back_leaves_the_time_of_kept_files_alone() {
        let root = system();
        for (folder, text) in [("", "new"), (".snapshots/3/snapshot", "old")] {
            fs::create_dir_all(root.path().join(folder).join("home")).unwrap();
            write(&root.path().join(folder).join("home/notes"), text);
        }
        let runner = Recorder::default().answer("status", "");
        go_back(Chroot { runner: &runner }, root.path(), 3, None).unwrap();
        assert_eq!(time(&root.path().join("home/notes")), package_time());
    }

    /// `SELinux` doesn't let the system start without its labels, and some programs need capabilities.
    #[test]
    fn going_back_puts_back_attributes() {
        let root = system();
        let old = root.path().join(".snapshots/3/snapshot/usr/ping");
        write(&old, "old");
        let name = "user.capability";
        lsetxattr(&old, name, b"raw", XattrFlags::empty()).unwrap();
        write(&root.path().join("usr/ping"), "old");
        let status = "c..... /usr/ping\n+..... /usr/new\n";
        let runner = Recorder::default().answer("status", status);
        go_back(Chroot { runner: &runner }, root.path(), 3, None).unwrap();
        let mut value = [0; 8];
        let length = lgetxattr(root.path().join("usr/ping"), name, &mut value).unwrap();
        assert_eq!(&value[..length], b"raw");
    }

    #[test]
    fn a_file_that_is_not_put_back_is_a_problem() {
        let root = system();
        write(&root.path().join(".snapshots/3/snapshot/usr/ping"), "old");
        let runner = Recorder::default().answer("status", "-..... /usr/ping\n");
        let result = go_back(Chroot { runner: &runner }, root.path(), 3, None);
        let problem = result.unwrap_err().into_diagnostic();
        assert_eq!(problem.code, "snapshot_not_restored");
        assert!(problem.message.contains("/usr/ping"), "{problem:?}");
    }

    #[test]
    fn a_socket_that_snapper_leaves_out_is_no_problem() {
        let root = system();
        let socket = root.path().join(".snapshots/3/snapshot/usr/agent");
        let _listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let runner = Recorder::default().answer("status", "-..... /usr/agent\n");
        go_back(Chroot { runner: &runner }, root.path(), 3, None).unwrap();
    }

    /// Snapper doesn't let anything change a snapshot, and remembers what it compared.
    #[test]
    fn a_snapshot_is_compared_again() {
        let root = system();
        let folder = root.path().join(".snapshots/4");
        for name in ["filelist-3.txt.gz", "filelist-2.txt.gz", "info.xml"] {
            fs::write(folder.join(name), "").unwrap();
        }
        let runner = Recorder::default().answer("status", "");
        go_back(Chroot { runner: &runner }, root.path(), 3, Some(4)).unwrap();
        assert!(!folder.join("filelist-3.txt.gz").exists());
        assert!(folder.join("filelist-2.txt.gz").exists() && folder.join("info.xml").exists());
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        let property = "btrfs property set -t subvol /.snapshots/4/snapshot ro";
        assert!(position(&format!("{property} false")) < position(&format!("{property} true")));
        assert!(position(&format!("{property} true")) < position("status 3..4"));
    }

    #[test]
    fn going_back_keeps_users_and_records() {
        let status = "+..... /usr/bin/vlc\nc..... /etc/shadow\n-..... /home/me/a\nc..... /etc/passwd-\n+..... /var/lib/tuxsculpt/state.json\nc..... /etc/homes\n";
        let runner = Recorder::default().answer("status", status);
        go_back(Chroot { runner: &runner }, system().path(), 3, None).unwrap();
        let undo = runner.find("undochange --input /dev/stdin 3..0");
        assert!(undo.has_input("+..... /usr/bin/vlc\nc..... /etc/passwd-\nc..... /etc/homes\n"));
        assert!(!undo.has_input("/etc/shadow") && !undo.can_be_stopped());
    }

    #[test]
    fn nothing_to_put_back_is_fine() {
        let runner = Recorder::default().answer("status", "c..... /var/log/a\n");
        go_back(Chroot { runner: &runner }, system().path(), 3, Some(4)).unwrap();
        assert!(!runner.lines().concat().contains("undochange"));
    }
}
