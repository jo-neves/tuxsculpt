//! Snapshots of the system, with Snapper or Timeshift.

use serde_json::json;

use super::{boot::Startup, chroot::Chroot};
use crate::exec::{Failure, succeeded};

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
pub(super) fn configure(chroot: Chroot) -> Result<(), Failure> {
    // Snapper refuses to set it up twice.
    if succeeded(chroot.run("test", ["-e", CONFIG_FILE]))? {
        return Ok(());
    }
    snapper(chroot, &["create-config", "/"]).map(|_| ())
}

/// Makes Timeshift take a snapshot every week and keep 3, on the system's own disk. It leaves out
/// home folders. On btrfs it uses btrfs' snapshots, and otherwise it copies the files.
pub(super) fn configure_timeshift(chroot: Chroot, startup: &Startup) -> Result<(), Failure> {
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
    before: u32,
    after: Option<u32>,
) -> Result<(), Failure> {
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
    let undo = Chroot::command("snapper", args).input(files);
    chroot.runner.run(&undo.must_finish()).map(|_| ())
}

/// Returns the lines of `snapper status` for the files to put back.
fn changed_files(status: &str) -> String {
    let is_kept = |path: &str| {
        KEPT.iter().any(|folder| {
            let rest = path.strip_prefix(folder);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };
    let lines = status.lines().filter(|line| {
        let path = line.find('/').map(|start| &line[start..]);
        path.is_some_and(|path| !is_kept(path))
    });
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
    use super::*;
    use crate::exec::testing::Recorder;

    #[test]
    fn timeshift_uses_btrfs_only_with_the_subvolume_it_knows() {
        for (subvolume, mode) in [
            (Some("@"), "true"),
            (Some("root"), "false"),
            (None, "false"),
        ] {
            let runner = Recorder::default();
            let startup = Startup {
                disk: "/dev/sda",
                root_id: "root-id",
                luks_id: Some("luks-id"),
                subvolume,
                has_firmware_access: false,
                esp: "",
                esp_number: None,
                esp_id: None,
                kernels: "",
                kernels_id: None,
                bios_partition: None,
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

    #[test]
    fn going_back_keeps_users_and_records() {
        let status = "+..... /usr/bin/vlc\nc..... /etc/shadow\n-..... /home/me/a\nc..... /etc/passwd-\n+..... /var/lib/tuxsculpt/state.json\nc..... /etc/homes\n";
        let runner = Recorder::default().answer("status", status);
        go_back(Chroot { runner: &runner }, 3, None).unwrap();
        let undo = runner.find("undochange --input /dev/stdin 3..0");
        assert!(undo.has_input("+..... /usr/bin/vlc\nc..... /etc/passwd-\nc..... /etc/homes\n"));
        assert!(!undo.has_input("/etc/shadow") && !undo.can_be_stopped());
    }

    #[test]
    fn nothing_to_put_back_is_fine() {
        let runner = Recorder::default().answer("status", "c..... /var/log/a\n");
        go_back(Chroot { runner: &runner }, 3, Some(4)).unwrap();
        assert!(!runner.lines().concat().contains("undochange"));
    }
}
