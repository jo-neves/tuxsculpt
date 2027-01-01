//! Secure Boot with the user's own keys, which sbctl manages.

use super::{Startup, kernels_in_boot, refind};
use crate::{
    config::system::{Bootloader, SecureBoot},
    exec::{Failure, succeeded, target::chroot::Chroot},
    resolve::Resolved,
};

const KEYS: &str = "/var/lib/sbctl/keys/db/db.key";
const SYSTEMD_BOOT: &str = "/usr/lib/systemd/boot/efi/systemd-bootx64.efi";

fn is_wanted(resolved: &Resolved) -> bool {
    resolved.secure_boot() == Some(SecureBoot::Sbctl)
}

/// Creates the keys, and signs the bootloader that later updates copy to the EFI partition.
pub(super) fn prepare(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    if !is_wanted(resolved) {
        return Ok(());
    }
    if !succeeded(chroot.run("test", ["-e", KEYS]))? {
        chroot.run("sbctl", ["create-keys"])?;
    }
    if resolved.loader != Bootloader::SystemdBoot {
        return Ok(());
    }
    let signed = format!("{SYSTEMD_BOOT}.signed");
    let args = ["sign", "--save", "--output", &signed, SYSTEMD_BOOT];
    chroot.run("sbctl", args).map(|_| ())
}

/// Signs what the computer starts, and gives the firmware the keys. sbctl signs the files again after
/// each update.
pub(super) fn finish(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    if !is_wanted(resolved) {
        return Ok(());
    }
    let kernels = kernels_in_boot(chroot)?;
    let kernels = kernels
        .iter()
        .map(|kernel| format!("/boot/vmlinuz-{kernel}"));
    let mut files: Vec<_> = kernels.collect();
    let esp = startup.esp;
    match resolved.loader {
        Bootloader::SystemdBoot => files.extend([
            format!("{esp}/EFI/systemd/systemd-bootx64.efi"),
            format!("{esp}/EFI/BOOT/BOOTX64.EFI"),
        ]),
        Bootloader::Refind => files.extend([
            format!("{esp}{}/{}", refind::FOLDER, refind::PROGRAM),
            format!("{esp}{}/{}", refind::FALLBACK_FOLDER, refind::FALLBACK),
        ]),
        // The firmware starts the kernels. The others are refused before anything is changed.
        _ => {}
    }
    for file in &files {
        // It signs nothing twice.
        chroot.run("sbctl", ["sign", "--save", file.as_str()])?;
    }
    if !startup.has_firmware_access {
        return Ok(());
    }
    // Once the firmware has keys, only their owner can change them, and these are there already.
    if succeeded(chroot.run("sh", ["-c", IN_SETUP_MODE]))? {
        // Microsoft's sign the firmware of graphics cards, without which some computers can't start.
        chroot.run("sbctl", ["enroll-keys", "--microsoft"])?;
    }
    Ok(())
}

/// The variable has 4 bytes of attributes before its value.
const IN_SETUP_MODE: &str = "test \"$(od -An -t u1 -j 4 /sys/firmware/efi/efivars/SetupMode-8be4df61-93ca-11d2-aa0d-00e098032b8c | tr -d ' ')\" = 1";

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::tests::start, *};
    use crate::exec::testing::{Recorder, resolved};

    #[test]
    fn what_the_computer_starts_is_signed_before_the_firmware_gets_the_keys() {
        let resolved =
            resolved(&json!({ "boot": { "loader": "systemd-boot", "secure_boot": "sbctl" } }));
        let runner = Recorder::default()
            .fail("test -e /var/lib/sbctl")
            .answer("find /boot", "vmlinuz-linux\n");
        let chroot = Chroot { runner: &runner };
        prepare(chroot, &resolved).unwrap();
        runner.find("sbctl create-keys");
        runner.find("--output /usr/lib/systemd/boot/efi/systemd-bootx64.efi.signed");
        finish(chroot, &resolved, &start()).unwrap();
        runner.find("sbctl sign --save /boot/vmlinuz-linux");
        runner.find("sbctl sign --save /boot/efi/EFI/BOOT/BOOTX64.EFI");
        let last = runner.lines().last().cloned().unwrap();
        assert!(last.ends_with("sbctl enroll-keys --microsoft"), "{last}");
    }

    #[test]
    fn other_systems_need_no_keys() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        prepare(chroot, &resolved(&json!({}))).unwrap();
        finish(chroot, &resolved(&json!({})), &start()).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }
}
