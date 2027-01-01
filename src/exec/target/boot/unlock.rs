//! Ways to unlock the disk while the computer starts, besides typing the passphrase.

use super::Startup;
use crate::{
    config::{
        storage::{Encryption, Tpm2Pcr, UnlockMethod},
        system::DistroName,
    },
    exec::{
        Failure,
        target::{
            chroot::Chroot,
            storage::{BOOT_KEY, ENROLL_KEY},
        },
    },
    resolve::Resolved,
};

/// The name of the USB stick with the keyfile, and of the file on it.
const KEY_STICK: &str = "TUXSCULPT";
const KEY_FILE: &str = "tuxsculpt.key";
const ENROLL: &str = "/usr/local/lib/tuxsculpt/enroll-tpm2";
const ENROLL_SERVICE: &str = "/etc/systemd/system/tuxsculpt-enroll-tpm2.service";
const ENROLL_UNIT: &str = "\
# Written by tuxsculpt.
[Unit]
Description=Let the TPM2 chip unlock the disk
ConditionPathExists=/etc/cryptsetup-keys.d/tuxsculpt-enroll.key
After=local-fs.target

[Service]
Type=oneshot
ExecStart=/usr/local/lib/tuxsculpt/enroll-tpm2

[Install]
WantedBy=multi-user.target
";
/// The state of Secure Boot, which updates of the kernel and the bootloader don't change.
const DEFAULT_PCRS: &str = "7";

fn encryption(resolved: &Resolved) -> Option<&Encryption> {
    let encryption = resolved.config.encryption.as_ref();
    encryption.filter(|encryption| encryption.luks == Some(true))
}

fn methods(resolved: &Resolved) -> &[UnlockMethod] {
    encryption(resolved)
        .and_then(|encryption| encryption.unlock.as_deref())
        .unwrap_or_default()
}

pub(super) fn encrypts_boot(resolved: &Resolved) -> bool {
    encryption(resolved).is_some_and(|encryption| encryption.encrypted_boot == Some(true))
}

/// Tells the initramfs what it needs to unlock the disk, before it's built.
pub(super) fn prepare(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let Some(id) = startup.luks_id else {
        return Ok(());
    };
    let methods = methods(resolved);
    let has_keyfile = methods.contains(&UnlockMethod::Keyfile);
    let has_chip = methods.contains(&UnlockMethod::Tpm2);
    if resolved.target.distro == DistroName::Arch {
        let mut settings = String::new();
        if has_keyfile {
            // The stick wasn't plugged in when the drivers were chosen.
            settings
                .push_str("MODULES+=(usb_storage uas vfat nls_cp437 nls_ascii nls_iso8859_1)\n");
        }
        if encrypts_boot(resolved) {
            // GRUB asks for the passphrase. With this, Linux doesn't ask again.
            settings = settings + "FILES+=(" + BOOT_KEY + ")\n";
        }
        if !settings.is_empty() {
            let settings = format!("# Written by tuxsculpt.\n{settings}");
            chroot.write(
                "/etc/mkinitcpio.conf.d/tuxsculpt-unlock.conf",
                "0644",
                settings,
            )?;
        }
    } else if resolved.target.distro == DistroName::Fedora {
        let mut settings = String::new();
        if has_keyfile {
            settings.push_str("add_drivers+=\" usb_storage uas vfat nls_cp437 nls_ascii \"\n");
        }
        if has_chip {
            settings.push_str("add_dracutmodules+=\" tpm2-tss \"\n");
        }
        if methods.contains(&UnlockMethod::Fido2) {
            settings.push_str("add_dracutmodules+=\" fido2 \"\n");
        }
        if startup.resume.is_some() {
            settings.push_str("add_dracutmodules+=\" resume \"\n");
        }
        if !settings.is_empty() {
            let settings = format!("# Written by tuxsculpt.\n{settings}");
            chroot.write(
                "/etc/dracut.conf.d/20-tuxsculpt-unlock.conf",
                "0644",
                settings,
            )?;
        }
    }
    if has_chip {
        enroll_on_first_start(chroot, resolved, id)?;
    }
    Ok(())
}

/// The chip only gives its key back to a computer that started the same way, and the live system
/// started in another way. So the new system adds it, once.
fn enroll_on_first_start(chroot: Chroot, resolved: &Resolved, id: &str) -> Result<(), Failure> {
    let chosen = encryption(resolved).and_then(|encryption| encryption.tpm2_pcrs.as_deref());
    let chosen = chosen.filter(|chosen| !chosen.is_empty());
    let pcrs = chosen.map_or_else(
        || DEFAULT_PCRS.to_owned(),
        |chosen| {
            let numbers: Vec<_> = chosen.iter().copied().map(Tpm2Pcr::get).collect();
            let numbers: Vec<_> = numbers.iter().map(u8::to_string).collect();
            numbers.join("+")
        },
    );
    let script = format!(
        "#!/bin/sh\n\
         # Written by tuxsculpt. Lets the TPM2 chip unlock the disk, and removes the key that allowed it.\n\
         set -eu\n\
         disk=/dev/disk/by-uuid/{id}\n\
         key={ENROLL_KEY}\n\
         systemd-cryptenroll --unlock-key-file=\"$key\" --wipe-slot=tpm2 --tpm2-device=auto --tpm2-pcrs={pcrs} \"$disk\"\n\
         cryptsetup luksRemoveKey --batch-mode \"$disk\" \"$key\"\n\
         rm --force -- \"$key\"\n"
    );
    chroot.write(ENROLL, "0755", script)?;
    chroot.write(ENROLL_SERVICE, "0644", ENROLL_UNIT)?;
    chroot
        .run("systemctl", ["enable", "tuxsculpt-enroll-tpm2.service"])
        .map(|_| ())
}

/// Returns the kernel parameters for these ways. systemd asks for the passphrase when none works.
pub(super) fn parameters(resolved: &Resolved, id: &str) -> Vec<String> {
    let mut options = Vec::new();
    let mut parameters = Vec::new();
    for method in methods(resolved) {
        match method {
            UnlockMethod::Passphrase => {}
            UnlockMethod::Tpm2 => options.push("tpm2-device=auto".to_owned()),
            UnlockMethod::Fido2 => options.push("fido2-device=auto".to_owned()),
            UnlockMethod::Keyfile => {
                parameters.push(format!("rd.luks.key={id}=/{KEY_FILE}:LABEL={KEY_STICK}"));
                options.push("keyfile-timeout=10s".to_owned());
            }
        }
    }
    if !options.is_empty() {
        parameters.push(format!("rd.luks.options={id}={}", options.join(",")));
    }
    parameters
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{super::tests::start, *};
    use crate::exec::testing::{Recorder, resolved};

    fn with(changes: &Value) -> Resolved {
        let mut encryption = json!({ "luks": true, "passphrase": { "secret": "disk" } });
        for (name, value) in changes.as_object().unwrap() {
            encryption[name] = value.clone();
        }
        resolved(&json!({ "encryption": encryption }))
    }

    #[test]
    fn a_passphrase_alone_needs_nothing_else() {
        let resolved = with(&json!({}));
        let runner = Recorder::default();
        prepare(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
        assert_eq!(parameters(&resolved, "1"), [""; 0]);
    }

    #[test]
    fn the_chip_is_set_up_by_the_new_system() {
        let resolved = with(&json!({ "unlock": ["passphrase", "tpm2"], "tpm2_pcrs": [0, 7] }));
        let runner = Recorder::default();
        prepare(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let script = runner.find(ENROLL);
        assert!(script.has_input("--tpm2-pcrs=0+7 \"$disk\""));
        assert!(script.has_input("disk=/dev/disk/by-uuid/3333-4444\n"));
        runner.find("systemctl enable tuxsculpt-enroll-tpm2.service");
        assert_eq!(
            parameters(&resolved, "1"),
            ["rd.luks.options=1=tpm2-device=auto"]
        );
    }

    #[test]
    fn a_keyfile_is_on_a_usb_stick() {
        let resolved =
            with(&json!({ "unlock": ["passphrase", "keyfile"], "keyfile": { "secret": "key" } }));
        let runner = Recorder::default();
        prepare(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        assert!(runner.find("tuxsculpt-unlock.conf").has_input("vfat"));
        assert_eq!(
            parameters(&resolved, "1"),
            [
                "rd.luks.key=1=/tuxsculpt.key:LABEL=TUXSCULPT",
                "rd.luks.options=1=keyfile-timeout=10s"
            ]
        );
    }

    #[test]
    fn linux_does_not_ask_again_after_grub() {
        let resolved = with(&json!({ "encrypted_boot": true }));
        let runner = Recorder::default();
        prepare(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let files = runner.find("tuxsculpt-unlock.conf");
        assert!(files.has_input("FILES+=(/etc/cryptsetup-keys.d/root.key)"));
    }
}
