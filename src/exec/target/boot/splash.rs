//! The picture that hides messages while the computer starts.

use crate::{
    config::system::DistroName,
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

/// Comes after the file with the other hooks, and changes them. Plymouth has to start before anything
/// asks for a passphrase.
const ARCH_HOOKS: &str = "/etc/mkinitcpio.conf.d/tuxsculpt-splash.conf";
const ADD_HOOK: &str = "\
# Written by tuxsculpt.
HOOKS=($(printf '%s\\n' \"${HOOKS[@]}\" | sed 's/^systemd$/systemd plymouth/'))
";

fn is_wanted(resolved: &Resolved) -> bool {
    let boot = resolved.config.boot.as_ref();
    boot.is_some_and(|boot| boot.splash == Some(true))
}

/// Puts Plymouth in Arch's initramfs, or takes it out. The other distros' own tools do it when it's
/// installed.
pub(super) fn prepare(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    if resolved.target.distro != DistroName::Arch {
        return Ok(());
    }
    if is_wanted(resolved) {
        return chroot.write(ARCH_HOOKS, "0644", ADD_HOOK);
    }
    // Without the package, building the initramfs would fail.
    chroot.run("rm", ["--force", "--", ARCH_HOOKS]).map(|_| ())
}

/// Returns the kernel parameters that show the picture instead of messages.
pub(super) fn parameters(resolved: &Resolved) -> Vec<String> {
    if !is_wanted(resolved) {
        return Vec::new();
    }
    let show = match resolved.target.distro {
        DistroName::Fedora => "rhgb",
        _ => "splash",
    };
    vec!["quiet".to_owned(), show.to_owned()]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    #[test]
    fn the_picture_comes_and_goes_with_the_option() {
        let wanted = resolved(&json!({ "boot": { "splash": true } }));
        let runner = Recorder::default();
        prepare(Chroot { runner: &runner }, &wanted).unwrap();
        assert!(runner.find(ARCH_HOOKS).has_input("systemd plymouth"));
        assert_eq!(parameters(&wanted), ["quiet", "splash"]);

        let runner = Recorder::default();
        let without = resolved(&json!({}));
        prepare(Chroot { runner: &runner }, &without).unwrap();
        runner.find(&format!("rm --force -- {ARCH_HOOKS}"));
        assert_eq!(parameters(&without), [""; 0]);
    }
}
