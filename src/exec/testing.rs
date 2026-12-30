//! A computer that only writes down the commands it's given.

use std::{cell::RefCell, time::Duration};

use serde_json::{Value, json};

use super::{
    Failure,
    command::Files,
    command::{Cmd, Runner},
};

use crate::{
    config::{Config, system::Firmware},
    detect::Hardware,
    plan::{Plan, plan},
    resolve::{Resolved, resolve},
};

/// Records commands, and answers those that contain a known text.
#[derive(Default)]
pub(in crate::exec) struct Recorder {
    answers: Vec<(&'static str, String)>,
    failures: Vec<&'static str>,
    kept: Vec<&'static str>,
    pub(in crate::exec) commands: RefCell<Vec<Cmd>>,
}

impl Recorder {
    /// Returns `output` for every command that contains `text`.
    pub(in crate::exec) fn answer(mut self, text: &'static str, output: &str) -> Self {
        self.answers.push((text, output.to_owned()));
        self
    }

    /// Fails every command that contains `text`.
    pub(in crate::exec) fn fail(mut self, text: &'static str) -> Self {
        self.failures.push(text);
        self
    }

    /// Treats the file at `path` as one from the system before.
    pub(in crate::exec) fn keep(mut self, path: &'static str) -> Self {
        self.kept.push(path);
        self
    }

    /// Returns every command so far as text.
    pub(in crate::exec) fn lines(&self) -> Vec<String> {
        self.commands
            .borrow()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Returns the first command that contains `text`.
    #[track_caller]
    pub(in crate::exec) fn find(&self, text: &str) -> Cmd {
        let commands = self.commands.borrow();
        let found = commands
            .iter()
            .find(|command| command.to_string().contains(text));
        found
            .unwrap_or_else(|| panic!("no {text} in {commands:#?}"))
            .clone()
    }
}

impl Runner for Recorder {
    fn run(&self, command: &Cmd) -> Result<String, Failure> {
        self.commands.borrow_mut().push(command.clone());
        let text = command.to_string();
        if self.failures.iter().any(|failure| text.contains(failure)) {
            return Err(Failure::problem(
                "command_failed",
                format!("{text} failed."),
            ));
        }
        let answer = self.answers.iter().find(|(part, _)| text.contains(part));
        Ok(answer.map_or_default(|(_, output)| output.clone()))
    }

    fn wait(&self, _delay: Duration) -> Result<(), Failure> {
        Ok(())
    }

    fn files(&self) -> Files {
        Files::new()
    }

    fn is_kept(&self, path: &str) -> bool {
        self.kept.contains(&path)
    }
}

pub(crate) fn config(changes: &Value) -> Config {
    let mut config = json!({
        "distro": { "name": "arch" },
        "disk": { "target": "/dev/disk/by-id/x" },
        "users": { "accounts": [{ "name": "ana", "admin": true, "password": { "secret": "ana" } }] },
    });
    json_patch::merge(&mut config, changes);
    serde_json::from_value(config).unwrap()
}

/// Returns a complete Arch config with `changes` merged in, and its defaults filled in.
pub(crate) fn resolved(changes: &Value) -> Resolved {
    resolve(&config(changes), None).unwrap()
}

/// The day that tests plan on.
pub(crate) const TODAY: jiff::civil::Date = jiff::civil::date(2026, 12, 18);

/// Returns the plan for the same config.
#[track_caller]
pub(crate) fn plan_for(changes: &Value) -> Plan {
    plan(&config(changes), None, TODAY).unwrap_or_else(|problems| panic!("{problems:#?}"))
}

/// Returns a computer with Windows on the disk that the configs of these tests use.
pub(crate) fn windows_computer(firmware: Firmware) -> Hardware {
    let partition = |number: u32, bytes: u64, filesystem: &str| {
        json!({
            "path": format!("/dev/sda{number}"),
            "ids": [format!("/dev/disk/by-id/x-part{number}")],
            "size_bytes": bytes,
            "filesystem": filesystem,
            "mounted": false,
        })
    };
    let first = match firmware {
        Firmware::Uefi => partition(1, 100 << 20, "vfat"),
        Firmware::Bios => partition(1, 100 << 20, "ntfs"),
    };
    let windows = partition(2, WINDOWS_BYTES, "ntfs");
    serde_json::from_value(json!({
        "cpu": { "architecture": "x86_64", "threads": 4 },
        "firmware": firmware,
        "tpm2": false,
        "apple_t2": false,
        "gpus": [],
        "disks": [{
            "path": "/dev/sda",
            "ids": ["/dev/disk/by-id/x"],
            "size_bytes": 200_u64 << 30,
            "removable": false,
            "partitions": [first, windows],
        }],
    }))
    .unwrap()
}

/// Returns a Mac with Apple's own processor, on the disk that the configs of these tests use.
pub(crate) fn apple_silicon() -> Hardware {
    let mut hardware = windows_computer(Firmware::Uefi);
    hardware.product = Some("Apple MacBook Air (13-inch, M2, 2022)".to_owned());
    hardware.cpu.architecture = "aarch64".to_owned();
    hardware.disks[0].partitions[1].filesystem = Some("apfs".to_owned());
    hardware
}

/// The size of the partition with Windows on [`windows_computer`].
pub(crate) const WINDOWS_BYTES: u64 = 190 << 30;

/// Returns a config that installs next to Windows on `hardware`, with `changes` merged in.
pub(crate) fn dual_boot_config(changes: &Value) -> Config {
    let mut dual_boot = json!({
        "disk": { "scheme": "dual-boot" },
        "dual_boot": { "system": "windows", "linux_size": "100G" },
    });
    json_patch::merge(&mut dual_boot, changes);
    config(&dual_boot)
}

/// Returns a complete Arch config for `hardware` with `changes` merged in and its defaults filled in,
/// and its plan.
#[track_caller]
pub(crate) fn planned(changes: &Value, hardware: &Hardware) -> (Resolved, Plan) {
    let config = config(changes);
    let plan = plan(&config, Some(hardware), TODAY);
    let plan = plan.unwrap_or_else(|problems| panic!("{problems:#?}"));
    (resolve(&config, Some(hardware)).unwrap(), plan)
}

/// Returns a complete Arch config that installs next to Windows, with its defaults filled in, and
/// its plan.
#[track_caller]
pub(crate) fn dual_boot(changes: &Value, hardware: &Hardware) -> (Resolved, Plan) {
    let config = serde_json::to_value(dual_boot_config(changes)).unwrap();
    planned(&config, hardware)
}
