//! Asks for what a plan needs, in a terminal.

use std::io::{self, Write as _};

#[cfg(target_os = "linux")]
use super::reply::{FAILED, Reply};
use super::text;
#[cfg(target_os = "linux")]
use crate::diagnostic::Diagnostic;
use crate::{
    config::text::SecretRef,
    plan::{CodeKind, Mode, NeedKind, Plan},
    readiness::{CONFIRM, Secrets},
};

pub(super) const DATA_RISK: &str = "--i-understand-data-risk";
/// The flags that can be asked for.
const FLAGS: [&str; 5] = [
    CONFIRM,
    DATA_RISK,
    "--allow-scripts",
    "--allow-risky-changes",
    "--overwrite-edited-files",
];

/// Returns the flags in `names` that can be asked for.
#[cfg(any(target_os = "linux", test))]
pub(super) fn known(names: &[String]) -> Vec<&'static str> {
    let is_named = |flag: &&str| names.iter().any(|name| name == flag);
    FLAGS.into_iter().filter(is_named).collect()
}

/// Asks for what the plan needs besides what's in `agreed`. Returns all the flags agreed to, or `None`
/// to stop. Without `secrets`, those are asked for later.
pub(super) fn consent(
    plan: &Plan,
    mut agreed: Vec<&'static str>,
    mut secrets: Option<&mut Secrets>,
    mut ask: impl FnMut(&str) -> io::Result<String>,
    mut ask_secret: impl FnMut(&str) -> io::Result<Option<String>>,
) -> io::Result<Option<Vec<&'static str>>> {
    for need in &plan.needs {
        // Without it, the config has to change, and "apply" says how.
        let Some(provide_with) = need.provide_with.as_deref() else {
            continue;
        };
        match need.kind {
            NeedKind::Secret => {
                let name = provide_with.strip_prefix(SecretRef::VARIABLE_PREFIX);
                let (Some(name), Some(secrets)) = (name, secrets.as_deref_mut()) else {
                    continue;
                };
                if secrets.has(name) {
                    continue;
                }
                let Some(value) = ask_secret(&need.reason)? else {
                    return Ok(None);
                };
                secrets.add(name, value);
            }
            NeedKind::Confirmation => {
                let Some(flag) = FLAGS.into_iter().find(|flag| *flag == provide_with) else {
                    continue;
                };
                if agreed.contains(&flag) {
                    continue;
                }
                if flag == "--allow-scripts" {
                    show_scripts(plan);
                }
                let word = if flag == DATA_RISK {
                    show_disks(plan);
                    for question in plan.disks.iter().filter_map(text::erase_question) {
                        println!("\n{question}");
                    }
                    "erase"
                } else {
                    "yes"
                };
                println!("\n{}", need.reason);
                if ask(&format!("Type {word} to agree: "))? != word {
                    return Ok(None);
                }
                agreed.push(flag);
            }
        }
    }
    if agreed.contains(&CONFIRM) {
        return Ok(Some(agreed));
    }
    // "apply" requires it besides what the plan needs.
    let question = match plan.mode {
        Mode::Install => "\nType yes to install: ",
        Mode::Manage => "\nType yes to change the system: ",
    };
    if ask(question)? != "yes" {
        return Ok(None);
    }
    agreed.push(CONFIRM);
    Ok(Some(agreed))
}

#[cfg(target_os = "linux")]
/// Asks for what the plan needs, as [`consent`] does. Fails with what to print when the questions
/// can't be answered.
pub(super) fn agree(
    plan: &Plan,
    other_way: String,
    secrets: &mut Secrets,
    agreed: Vec<&'static str>,
) -> Result<Option<Vec<&'static str>>, Reply> {
    consent(plan, agreed, Some(secrets), ask, ask_secret).map_err(|error| {
        let message = format!("Couldn't read your answer: {error}.");
        let problem = Diagnostic::general("terminal", message).fix(other_way);
        Reply::failure(false, &[problem], FAILED)
    })
}

/// Asks a question and returns the answer, trimmed. An empty one when there's no more input.
pub(super) fn ask(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Asks for a secret twice without showing it. An empty answer stops.
pub(super) fn ask_secret(reason: &str) -> io::Result<Option<String>> {
    println!("\n{reason}");
    loop {
        let value = rpassword::prompt_password("Type it (leave empty to stop): ")?;
        if value.is_empty() {
            return Ok(None);
        }
        if rpassword::prompt_password("Type it again: ")? == value {
            return Ok(Some(value));
        }
        println!("They don't match. Try again.");
    }
}

/// Shows the code the config runs, so it can be read before agreeing.
fn show_scripts(plan: &Plan) {
    for code in &plan.runs_code {
        println!("\n{} (runs as {})", code.source, code.user);
        if code.kind == CodeKind::Script {
            match std::fs::read_to_string(&code.source) {
                Ok(script) => println!("{script}"),
                Err(error) => println!("Couldn't read it: {error}."),
            }
        }
    }
}

/// Shows what happens to each disk, as "plan" does, so it can be read before agreeing.
fn show_disks(plan: &Plan) {
    let mut shown = String::new();
    for disk in &plan.disks {
        text::affected_disk(&mut shown, disk);
    }
    print!("\n{shown}");
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;
    use serde_json::{Value, json};

    use super::*;
    use crate::wizard::Draft;

    fn plan(disk: &Value) -> Plan {
        let document = json!({
            "extends": "omarchy-like",
            "disk": disk,
            "users": {"accounts": [
                {"name": "me", "admin": true, "password": {"secret": "password"}},
            ]},
        });
        let draft = Draft::new(document, None, Date::constant(2026, 12, 21));
        draft.plan().unwrap().clone()
    }

    fn image() -> Plan {
        plan(
            &json!({ "target": "image", "image": {"path": "a.raw", "format": "raw", "size": "30G"} }),
        )
    }

    #[expect(clippy::unnecessary_wraps, reason = "the real one can fail")]
    fn typed(_: &str) -> io::Result<Option<String>> {
        Ok(Some("value-typed".to_owned()))
    }

    fn agree(answer: &'static str) -> Option<Vec<&'static str>> {
        let mut secrets = Secrets::default();
        let ask = |_: &str| Ok(answer.to_owned());
        consent(&image(), Vec::new(), Some(&mut secrets), ask, typed).unwrap()
    }

    #[test]
    fn saying_yes_gives_apply_the_consent_it_requires() {
        let agreed = agree("yes").unwrap();
        assert!(agreed.contains(&"--yes"), "{agreed:?}");
    }

    #[test]
    fn anything_else_stops() {
        assert_eq!(agree("no"), None);
        assert_eq!(agree(""), None);
    }

    #[test]
    fn secrets_are_asked_and_erasing_needs_its_own_word() {
        let plan = plan(&json!({ "target": "/dev/disk/by-id/nvme-Example" }));
        let answer = |word: &'static str| {
            move |prompt: &str| {
                let wants_erase = prompt.contains("erase");
                Ok(if wants_erase { word } else { "yes" }.to_owned())
            }
        };
        let mut secrets = Secrets::default();
        let agreed = consent(
            &plan,
            Vec::new(),
            Some(&mut secrets),
            answer("erase"),
            typed,
        );
        let agreed = agreed.unwrap().unwrap();
        assert!(agreed.contains(&DATA_RISK), "{agreed:?}");
        assert!(secrets.has("password"));
        let refused = consent(&plan, Vec::new(), None, answer("yes"), typed).unwrap();
        assert_eq!(refused, None);
    }

    #[test]
    fn nothing_is_asked_twice() {
        let plan = plan(&json!({ "target": "/dev/disk/by-id/nvme-Example" }));
        let given = known(&[
            "--yes".to_owned(),
            DATA_RISK.to_owned(),
            "--unknown".to_owned(),
        ]);
        let mut secrets = Secrets::default();
        secrets.add("password", "value-given".to_owned());
        let agreed = consent(
            &plan,
            given.clone(),
            Some(&mut secrets),
            |prompt| panic!("asked {prompt}"),
            |reason| panic!("asked {reason}"),
        );
        assert_eq!(agreed.unwrap(), Some(given));
    }
}
