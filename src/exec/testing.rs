//! A computer that only writes down the commands it's given.

use std::{cell::RefCell, time::Duration};

use serde_json::{Value, json};

use super::{
    Failure,
    command::{Cmd, Runner},
};

use crate::{
    config::Config,
    plan::{Plan, plan},
    resolve::{Resolved, resolve},
};

/// Records commands, and answers those that contain a known text.
#[derive(Default)]
pub(super) struct Recorder {
    answers: Vec<(&'static str, String)>,
    failures: Vec<&'static str>,
    pub(super) commands: RefCell<Vec<Cmd>>,
}

impl Recorder {
    /// Returns `output` for every command that contains `text`.
    pub(super) fn answer(mut self, text: &'static str, output: &str) -> Self {
        self.answers.push((text, output.to_owned()));
        self
    }

    /// Fails every command that contains `text`.
    pub(super) fn fail(mut self, text: &'static str) -> Self {
        self.failures.push(text);
        self
    }

    /// Returns every command so far as text.
    pub(super) fn lines(&self) -> Vec<String> {
        self.commands
            .borrow()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Returns the first command that contains `text`.
    #[track_caller]
    pub(super) fn find(&self, text: &str) -> Cmd {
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
}

fn config(changes: &Value) -> Config {
    let mut config = json!({
        "distro": { "name": "arch" },
        "disk": { "target": "/dev/disk/by-id/x" },
        "users": { "accounts": [{ "name": "ana", "admin": true, "password": { "secret": "ana" } }] },
    });
    json_patch::merge(&mut config, changes);
    serde_json::from_value(config).unwrap()
}

/// Returns a complete Arch config with `changes` merged in, and its defaults filled in.
pub(super) fn resolved(changes: &Value) -> Resolved {
    resolve(&config(changes), None).unwrap()
}

/// The day that tests plan on.
pub(super) const TODAY: jiff::civil::Date = jiff::civil::date(2026, 12, 18);

/// Returns the plan for the same config.
#[track_caller]
pub(super) fn plan_for(changes: &Value) -> Plan {
    plan(&config(changes), None, TODAY).unwrap_or_else(|problems| panic!("{problems:#?}"))
}
