//! Environment variables for every user of the new system.

use std::fmt::Write as _;

use super::chroot::Chroot;
use crate::{config::system::Init, exec::Failure};

const WRITTEN_BY: &str = "# Written by tuxsculpt.\n";

/// Sets `variables` for login shells, and for what systemd starts for each user, such as GNOME.
/// `name` is the name of the files.
pub(super) fn set<N: AsRef<str>, V: AsRef<str>>(
    chroot: Chroot,
    init: Init,
    name: &str,
    variables: &[(N, V)],
) -> Result<(), Failure> {
    let pairs = || {
        variables
            .iter()
            .map(|(name, value)| (name.as_ref(), value.as_ref()))
    };
    let shell = pairs().fold(WRITTEN_BY.to_owned(), |mut text, (name, value)| {
        let _ = writeln!(text, "export {name}='{}'", value.replace('\'', "'\\''"));
        text
    });
    chroot.write(
        &format!("/etc/profile.d/tuxsculpt-{name}.sh"),
        "0644",
        shell,
    )?;
    if init != Init::Systemd {
        return Ok(());
    }
    let user = pairs().fold(WRITTEN_BY.to_owned(), |mut text, (name, value)| {
        let _ = writeln!(text, "{name}=\"{}\"", quoted(value).replace('$', "\\$"));
        text
    });
    chroot.write(
        &format!("/etc/environment.d/90-tuxsculpt-{name}.conf"),
        "0644",
        user,
    )
}

/// Escapes a value between double quotes in the files of systemd.
pub(super) fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    #[test]
    fn values_stay_what_they_are() {
        let runner = Recorder::default();
        let variables = [("NAME", "a'b$c\"d")];
        set(
            Chroot { runner: &runner },
            Init::Systemd,
            "test",
            &variables,
        )
        .unwrap();
        assert!(
            runner
                .find("/etc/profile.d/tuxsculpt-test.sh")
                .has_input("export NAME='a'\\''b$c\"d'\n")
        );
        assert!(
            runner
                .find("/etc/environment.d/90-tuxsculpt-test.conf")
                .has_input("NAME=\"a'b\\$c\\\"d\"\n")
        );

        let runner = Recorder::default();
        set(Chroot { runner: &runner }, Init::Openrc, "test", &variables).unwrap();
        assert_eq!(runner.lines().len(), 1);
    }
}
