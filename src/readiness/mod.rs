//! Finds what keeps a plan from being applied, before anything is changed. Installing from Linux,
//! Windows and macOS needs the same answers.

pub(crate) mod proxy;
mod secrets;
pub(crate) mod support;

pub(crate) use self::secrets::Secrets;
use crate::{
    config::{
        system::{Firmware, SecureBoot},
        text::SecretRef,
    },
    diagnostic::Diagnostic,
    plan::{Mode, Need, NeedKind, Plan},
    resolve::Resolved,
};

/// The flag that agrees to an install or a change.
pub(crate) const CONFIRM: &str = "--yes";
/// The code for a secret without a value.
pub(crate) const MISSING_SECRET: &str = "missing_secret";

/// Returns what the user still has to provide. Without `secrets`, the ones that the config names are
/// asked for later.
pub(crate) fn missing(plan: &Plan, agreed: &[&str], secrets: Option<&Secrets>) -> Vec<Diagnostic> {
    let has = |need: &Need| {
        let Some(provide_with) = need.provide_with.as_deref() else {
            return false;
        };
        match need.kind {
            NeedKind::Confirmation => agreed.contains(&provide_with),
            NeedKind::Secret => provide_with
                .strip_prefix(SecretRef::VARIABLE_PREFIX)
                .is_some_and(|name| secrets.is_none_or(|secrets| secrets.has(name))),
        }
    };
    let needs = plan.needs.iter().filter(|need| !has(need)).map(|need| {
        let (code, fix) = match (need.kind, &need.provide_with) {
            (NeedKind::Confirmation, Some(flag)) => {
                ("needs_confirmation", format!("If that's OK, add {flag}."))
            }
            (NeedKind::Secret, Some(variable)) => (
                MISSING_SECRET,
                format!("Set the environment variable {variable}, or use --secrets-file."),
            ),
            (_, None) => (
                MISSING_SECRET,
                "Name a secret there, like { \"secret\": \"my_secret\" }.".to_owned(),
            ),
        };
        Diagnostic {
            path: need.path.clone(),
            ..Diagnostic::general(code, need.reason.clone()).fix(fix)
        }
    });
    let mut missing: Vec<_> = needs.collect();
    missing.extend(secrets.and_then(|secrets| short_passphrase(plan, secrets)));
    if !agreed.contains(&CONFIRM) {
        let message = match plan.mode {
            Mode::Install => "Installing changes this computer.",
            Mode::Manage => "This changes the system you're using.",
        };
        let message = message.to_owned();
        let problem = Diagnostic::general("needs_confirmation", message);
        let review = match plan.mode {
            Mode::Install => "\"tuxsculpt plan\"",
            Mode::Manage => "\"--dry-run\"",
        };
        missing.push(problem.fix(format!(
            "Check the steps with {review}. If they're OK, add {CONFIRM}."
        )));
    }
    missing
}

/// The code of [`needs_setup_mode`].
pub(crate) const SETUP_MODE_CODE: &str = "needs_setup_mode";

/// Finds a passphrase that `ssh-keygen` would refuse, which would stop an install near its end.
fn short_passphrase(plan: &Plan, secrets: &Secrets) -> Option<Diagnostic> {
    const PATH: &str = "apps.git.ssh_key_passphrase";
    const MIN_LENGTH: usize = 5;
    let need = plan
        .needs
        .iter()
        .find(|need| need.path.as_deref() == Some(PATH))?;
    let name = need.provide_with.as_deref()?;
    let value = secrets.by_name(name.strip_prefix(SecretRef::VARIABLE_PREFIX)?)?;
    if value.len() >= MIN_LENGTH {
        return None;
    }
    let message = "The passphrase for the new SSH key is too short.".to_owned();
    let problem = Diagnostic {
        path: Some(PATH.to_owned()),
        ..Diagnostic::general("passphrase_too_short", message)
    };
    Some(problem.fix(format!("Use {MIN_LENGTH} characters or more.")))
}

/// Returns the problem of a firmware that only takes new Secure Boot keys once its own are gone.
pub(crate) fn needs_setup_mode() -> Diagnostic {
    let message = "Secure Boot already has keys, so the new system's own can't be added.";
    Diagnostic::error(SETUP_MODE_CODE, "boot.secure_boot", message.to_owned())
        .fix("In this computer's firmware settings, clear the Secure Boot keys. Some call it \"setup mode\". Then try again.")
}

/// Finds out whether the new system would start with Secure Boot on. A config that turns it down
/// says that the user takes care of it.
pub(crate) fn secure_boot(resolved: &Resolved) -> Option<Diagnostic> {
    let hardware = resolved.hardware.as_ref()?;
    let is_on = hardware.secure_boot == Some(true) && resolved.target.firmware == Firmware::Uefi;
    if is_on && resolved.secure_boot() == Some(SecureBoot::Sbctl) {
        return Some(needs_setup_mode());
    }
    if !is_on || resolved.secure_boot().is_some() {
        return None;
    }
    let (message, other) = match resolved.unsigned() {
        Some(unsigned) if resolved.target.distro.has_signed_files() => (
            format!(
                "Secure Boot is on, and it would block the new system. {} isn't signed by {}.",
                unsigned.name, resolved.target.distro
            ),
            "",
        ),
        _ => (
            "Secure Boot is on, and it would block the new system.".to_owned(),
            " Debian, Ubuntu and Fedora with GRUB also start with it on.",
        ),
    };
    let fix = format!(
        "Turn off Secure Boot in this computer's firmware settings, then try again. To install first and turn it off before the new system starts, set \"boot.secure_boot\" to \"none\".{other}"
    );
    Some(Diagnostic::error("secure_boot_on", "boot.secure_boot", message).fix(fix))
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_passphrase_that_is_too_short_stops_before_the_first_step() {
        let config = json!({
            "distro": { "name": "arch" },
            "disk": { "target": "/dev/sdz" },
            "users": { "accounts": [{ "name": "me", "admin": true }] },
            "apps": { "git": {
                "user": "me",
                "ssh_key": "generate",
                "ssh_key_passphrase": { "secret": "my_key" },
            } },
        });
        let config = serde_json::from_value(config).unwrap();
        let plan = crate::plan::plan(&config, None, date(2026, 12, 29))
            .unwrap_or_else(|found| panic!("{found:#?}"));
        let codes = |value: &str| -> Vec<&str> {
            let mut secrets = Secrets::default();
            secrets.add("my_key", value.to_owned());
            let found = missing(&plan, &[], Some(&secrets));
            found.into_iter().map(|problem| problem.code).collect()
        };
        assert!(codes("1234").contains(&"passphrase_too_short"));
        assert!(!codes("12345").contains(&"passphrase_too_short"));
    }
}
