//! Kernels that the computer's firmware starts by itself, without a bootloader.

use super::{Startup, kernel_options, kernels_in_boot, no_kernel};
use crate::{
    config::system::DistroName,
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

/// Adds an entry to the firmware for each kernel in `/boot`, which is the EFI partition. Kernel
/// updates keep the names of the files, so the entries stay right.
pub(super) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let kernels = kernels_in_boot(chroot)?;
    if kernels.is_empty() {
        return Err(no_kernel());
    }
    let distro = resolved.target.distro;
    remove_entries(chroot, startup, &distro.to_string())?;
    let end = if distro == DistroName::Alpine {
        ""
    } else {
        ".img"
    };
    let options = kernel_options(resolved, startup);
    let number = startup.esp_number()?.to_string();
    // The one that's added last starts first.
    for kernel in kernels.iter().rev() {
        let label = format!("{distro} ({kernel})");
        let loader = format!("\\vmlinuz-{kernel}");
        let options = format!("initrd=\\initramfs-{kernel}{end} {options}");
        let args = [
            "--create",
            "--disk",
            startup.disk.path,
            "--part",
            &number,
            "--label",
            &label,
            "--loader",
            &loader,
            "--unicode",
            &options,
        ];
        chroot.run("efibootmgr", args)?;
    }
    Ok(())
}

/// Removes the entries that [`install`] added before, which may have other options.
fn remove_entries(chroot: Chroot, startup: &Startup, distro: &str) -> Result<(), Failure> {
    let Some(esp) = startup.disk.esp_id.map(str::to_lowercase) else {
        return Ok(());
    };
    let entries = chroot.run("efibootmgr", ["--verbose"])?;
    let start = format!("{distro} (");
    for line in entries.lines() {
        let Some((number, rest)) = line
            .strip_prefix("Boot")
            .and_then(|line| line.split_at_checked(4))
        else {
            continue;
        };
        let is_number = number.bytes().all(|byte| byte.is_ascii_hexdigit());
        let label = rest.trim_start_matches(['*', ' ']);
        if is_number && label.starts_with(&start) && rest.to_lowercase().contains(&esp) {
            chroot.run("efibootmgr", ["--bootnum", number, "--delete-bootnum"])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::tests::start, *};
    use crate::exec::testing::{Recorder, resolved};

    #[test]
    fn the_firmware_gets_an_entry_for_each_kernel() {
        let entries = "BootOrder: 0001,0002\n\
            Boot0001* Arch (linux)\tHD(1,GPT,AAAA-1,0x800)/\\vmlinuz-linux\n\
            Boot0002* Arch (linux)\tHD(1,GPT,bbbb-2,0x800)/\\vmlinuz-linux\n\
            Boot0003* Windows Boot Manager\tHD(1,GPT,aaaa-1,0x800)\n";
        let runner = Recorder::default()
            .answer("find /boot", "vmlinuz-linux\nvmlinuz-linux-lts\n")
            .answer("efibootmgr --verbose", entries);
        let resolved = resolved(&json!({ "boot": { "loader": "efi-stub" } }));
        install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let lines = runner.lines();
        let deleted = |line: &&String| line.contains("--delete-bootnum");
        assert_eq!(lines.iter().filter(deleted).count(), 1);
        runner.find("--bootnum 0001 --delete-bootnum");
        let last = lines.last().unwrap();
        assert!(
            last.contains("--label \"Arch (linux)\" --loader \\vmlinuz-linux --unicode "),
            "{last}"
        );
        assert!(
            last.contains("initramfs-linux.img rd.luks.name=3333-4444=root root=UUID=1111-2222 rw"),
            "{last}"
        );
    }

    #[test]
    fn a_system_without_a_kernel_is_a_problem() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "boot": { "loader": "efi-stub" } }));
        assert!(install(Chroot { runner: &runner }, &resolved, &start()).is_err());
    }
}
