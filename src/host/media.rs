//! Fills the temporary partition that a computer restarts into.

use std::{fs, io, path::Path};

use super::handover::Handover;
use crate::{diagnostic::Diagnostic, programs::output};

/// The name of the temporary partition.
pub(crate) const LABEL: &str = "TUXSCULPT";
/// Where the handover is on it.
pub(crate) const HANDOVER: &str = "tuxsculpt/handover.json";
/// The boot option with the partition's GUID.
pub(crate) const BOOT_OPTION: &str = "tuxsculpt.handover";
const MENU: &str = "boot/grub/grub.cfg";
/// GRUB's files for computers without UEFI.
const UNUSED: &str = "boot/grub/i386-pc";

/// Copies what's on the live ISO to the partition at `root`, with the handover. `guid` is the
/// partition's GUID, as Linux writes it.
pub(super) fn fill(
    root: &Path,
    iso: &Path,
    guid: &str,
    handover: &Handover,
) -> Result<(), Diagnostic> {
    // The "tar" of Windows and macOS reads ISO files too.
    let args = [
        "-xf".as_ref(),
        iso.as_os_str(),
        "-C".as_ref(),
        root.as_os_str(),
        "--exclude".as_ref(),
        UNUSED.as_ref(),
    ];
    output("tar", &args).map_err(|reason| {
        let message = format!("Couldn't copy the toolbox to the temporary partition. {reason}");
        Diagnostic::general("toolbox_not_copied", message)
            .fix("Make sure that the ISO is complete, then try again.")
    })?;
    let write = || -> io::Result<()> {
        let menu = root.join(MENU);
        fs::write(&menu, with_options(&fs::read_to_string(&menu)?, guid))?;
        let file = root.join(HANDOVER);
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(file, handover.to_json())
    };
    write().map_err(|error| {
        let message = format!("Couldn't write to the temporary partition: {error}.");
        Diagnostic::general("toolbox_not_copied", message)
    })
}

/// Makes every entry of the ISO's menu start from memory, so that the partition can be removed, and
/// from this partition even when a USB stick with the same toolbox is there too.
fn with_options(menu: &str, guid: &str) -> String {
    let lines = menu.lines().map(|line| {
        if !line.trim_start().starts_with("linux ") {
            return format!("{line}\n");
        }
        format!(
            "{line} toram=filesystem.squashfs live-media=/dev/disk/by-partuuid/{guid} {BOOT_OPTION}={guid}\n"
        )
    });
    lines.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_starts_from_memory() {
        let menu = "set timeout=5\nmenuentry \"a\" {\n\tlinux /live/vmlinuz boot=live\n\tinitrd /live/initrd.img\n}\n\
                    menuentry \"b\" {\n\tlinux /live/vmlinuz boot=live nomodeset\n}\n";
        let new = with_options(menu, "abc-1");
        let options = " toram=filesystem.squashfs live-media=/dev/disk/by-partuuid/abc-1 tuxsculpt.handover=abc-1\n";
        assert_eq!(new.matches(options).count(), 2);
        assert_eq!(new.replace(options, "\n"), menu);
    }
}
