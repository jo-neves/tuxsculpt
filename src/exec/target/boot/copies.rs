//! Starting from any of several combined disks. The computer's firmware can't read an array, so each
//! disk has a bootloader of its own.

use std::fmt::Write as _;

use super::Startup;
use crate::{
    config::system::DistroName,
    exec::{
        Failure,
        target::{chroot::Chroot, storage::ArrayId},
    },
    resolve::Resolved,
};

/// Copies the EFI partition to the other disks.
const SCRIPT: &str = "/usr/local/sbin/tuxsculpt-copy-efi";
/// Every bootloader puts a copy of itself there.
const LOADER: &str = "\\EFI\\BOOT\\BOOTX64.EFI";

/// Tells the initramfs which arrays belong to the system. It needs `mdadm`'s package.
pub(super) fn describe_arrays(
    chroot: Chroot,
    resolved: &Resolved,
    arrays: &[ArrayId],
) -> Result<(), Failure> {
    if arrays.is_empty() {
        return Ok(());
    }
    // mdadm refuses to watch the disks without an address.
    let mut settings = "# Written by tuxsculpt.\nMAILADDR root\n".to_owned();
    for ArrayId { device, id } in arrays {
        let _ = writeln!(settings, "ARRAY {device} metadata=1.2 UUID={id}");
    }
    let path = if resolved.target.distro.uses_apt() {
        "/etc/mdadm/mdadm.conf"
    } else {
        "/etc/mdadm.conf"
    };
    chroot.write(path, "0644", settings)
}

/// Adds the other disks to what the firmware can start. The one that's added last starts first, so
/// this comes before the bootloader adds its own.
pub(super) fn add_firmware_entries(chroot: Chroot, startup: &Startup) -> Result<(), Failure> {
    if !startup.has_firmware_access || startup.copies.is_empty() {
        return Ok(());
    }
    let known = chroot.run("efibootmgr", ["--verbose"])?.to_lowercase();
    for (index, copy) in startup.copies.iter().enumerate().rev() {
        let (Some(id), Some(number)) = (copy.esp_id, copy.esp_number) else {
            continue;
        };
        if known.contains(&id.to_lowercase()) {
            continue;
        }
        let number = number.to_string();
        // grub-install removes the entries whose name has the distro's in it.
        let label = format!("Linux on disk {}", index + 2);
        let args = ["--create", "--disk", copy.path, "--part", &number];
        let args = args
            .into_iter()
            .chain(["--label", &label, "--loader", LOADER]);
        chroot.run("efibootmgr", args)?;
    }
    Ok(())
}

/// Copies the EFI partition to the other disks, now and after each update.
pub(super) fn keep_updated(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let ids: Vec<_> = startup.all_esp_ids.iter().map(String::as_str).collect();
    if ids.len() < 2 {
        return Ok(());
    }
    chroot.write(SCRIPT, "0755", script(startup.esp, &ids))?;
    let (path, mode, hook) = match resolved.target.distro {
        DistroName::Arch => (
            // It's named to come after every other hook.
            "/etc/pacman.d/hooks/zz-tuxsculpt-copy-efi.hook",
            "0644",
            format!(
                "# Written by tuxsculpt.\n[Trigger]\nOperation = Install\nOperation = Upgrade\nOperation = Remove\nType = Package\nTarget = *\n\n\
                 [Action]\nDescription = Copying the EFI partition to the other disks...\nWhen = PostTransaction\nExec = {SCRIPT}\n"
            ),
        ),
        DistroName::Debian | DistroName::Ubuntu => (
            "/etc/apt/apt.conf.d/zz-tuxsculpt-copy-efi",
            "0644",
            format!("// Written by tuxsculpt.\nDPkg::Post-Invoke {{ \"{SCRIPT}\"; }};\n"),
        ),
        DistroName::Fedora => (
            "/etc/dnf/libdnf5-plugins/actions.d/zz-tuxsculpt-copy-efi.actions",
            "0644",
            format!("# Written by tuxsculpt.\npost_transaction::::{SCRIPT}\n"),
        ),
        // Portage has no such hook. Only new kernels change the EFI partition.
        DistroName::Gentoo => (
            if resolved.uses_kernel_install() {
                "/etc/kernel/install.d/99-tuxsculpt-copy-efi.install"
            } else {
                "/etc/kernel/postinst.d/99-tuxsculpt-copy-efi.install"
            },
            "0755",
            format!("#!/bin/sh\n# Written by tuxsculpt.\nexec {SCRIPT}\n"),
        ),
        DistroName::Alpine => (
            "/etc/apk/commit_hooks.d/zz-tuxsculpt-copy-efi",
            "0755",
            format!(
                "#!/bin/sh\n# Written by tuxsculpt.\n[ \"$1\" != post-commit ] || exec {SCRIPT}\n"
            ),
        ),
    };
    chroot.write(path, mode, hook)?;
    chroot.run(SCRIPT, [""; 0]).map(|_| ())
}

/// Returns the script that copies what's mounted at `esp` to the other partitions in `ids`. It only
/// writes what changed, and leaves out the disks that aren't there.
fn script(esp: &str, ids: &[&str]) -> String {
    let ids = ids.join(" ");
    format!(
        r#"#!/bin/sh
# Written by tuxsculpt. Copies the EFI partition to the other disks, so that the computer can start
# from any of them. Run it after you replaced a disk or changed something in {esp}.
set -eu
esp={esp}
mounted=$(while read -r device folder _; do
    [ "$folder" != "$esp" ] || echo "$device"
done < /proc/mounts | tail -n 1)
# Without it, there's nothing to copy from.
[ -b "$mounted" ] || exit 0
failed=0
copy=$(mktemp -d)
trap 'umount "$copy" 2> /dev/null || true; rmdir "$copy"' EXIT
for id in {ids}; do
    device=$(readlink -f "/dev/disk/by-partuuid/$id") || continue
    [ -b "$device" ] && [ "$device" != "$(readlink -f "$mounted")" ] || continue
    # A broken disk must not leave the ones after it without the update.
    if ! mount -t vfat -o umask=0077 "$device" "$copy"; then
        failed=1
        continue
    fi
    (cd "$copy" && find . -type f) | while IFS= read -r file; do
        [ -e "$esp/$file" ] || rm -f "$copy/$file" || exit 1
    done || failed=1
    (cd "$esp" && find . -type f) | while IFS= read -r file; do
        ! cmp -s "$esp/$file" "$copy/$file" || continue
        # An interruption leaves the old file, so the disk can still start.
        mkdir -p "$copy/${{file%/*}}" &&
            cp "$esp/$file" "$copy/tuxsculpt.new" &&
            mv -f "$copy/tuxsculpt.new" "$copy/$file" || exit 1
    done || failed=1
    umount "$copy"
done
exit "$failed"
"#
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::{
        target::{boot::tests::start, storage::StartDisk},
        testing::{Recorder, resolved},
    };

    const COPIES: [StartDisk; 1] = [StartDisk {
        path: "/dev/sdb",
        esp_number: Some(1),
        esp_id: Some("bbbb-1"),
        bios_partition: None,
    }];

    fn combined(changes: &Value) -> Recorder {
        let runner = Recorder::default()
            .answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n")
            .answer("find /boot", "vmlinuz-lts\n")
            .answer("kernel.release", "6.18.1-0-lts\n");
        let ids = ["aaaa-1".to_owned(), "bbbb-1".to_owned()];
        let arrays = [ArrayId {
            device: "/dev/md/tuxsculpt-root".to_owned(),
            id: "1:2:3:4".to_owned(),
        }];
        let startup = Startup {
            copies: &COPIES,
            all_esp_ids: &ids,
            arrays: &arrays,
            luks_id: None,
            ..start()
        };
        let chroot = Chroot { runner: &runner };
        super::super::install(chroot, &resolved(changes), &startup).unwrap();
        runner
    }

    fn position(runner: &Recorder, text: &str) -> usize {
        let lines = runner.lines();
        let found = lines.iter().position(|line| line.contains(text));
        found.unwrap_or_else(|| panic!("no {text} in {lines:#?}"))
    }

    #[test]
    fn every_distro_copies_the_efi_partition_after_updates() {
        for (distro, hook) in [
            ("arch", "/etc/pacman.d/hooks/zz-"),
            ("debian", "/etc/apt/apt.conf.d/zz-"),
            ("ubuntu", "/etc/apt/apt.conf.d/zz-"),
            ("fedora", "/etc/dnf/libdnf5-plugins/actions.d/zz-"),
            ("alpine", "/etc/apk/commit_hooks.d/zz-"),
            ("gentoo", "/etc/kernel/postinst.d/99-"),
        ] {
            let runner = combined(&json!({ "distro": { "name": distro } }));
            let written = runner.find("0755 -- /dev/stdin /usr/local/sbin/tuxsculpt-copy-efi");
            assert!(
                written.has_input("for id in aaaa-1 bbbb-1; do\n"),
                "{distro}"
            );
            assert!(runner.find(hook).has_input(SCRIPT), "{distro}");
            let last = runner.lines().pop().unwrap();
            assert!(last.ends_with(SCRIPT), "{distro}: {last}");
        }
    }

    #[test]
    fn the_initramfs_is_built_after_the_arrays_are_described() {
        for (distro, path, build) in [
            ("arch", " /etc/mdadm.conf", "mkinitcpio --"),
            ("debian", " /etc/mdadm/mdadm.conf", "update-initramfs"),
            ("fedora", " /etc/mdadm.conf", "kernel-install add"),
            ("alpine", " /etc/mdadm.conf", "mkinitfs"),
            ("gentoo", " /etc/mdadm.conf", "dracut"),
        ] {
            let runner = combined(&json!({ "distro": { "name": distro } }));
            let settings = runner.find(path);
            assert!(
                settings.has_input("ARRAY /dev/md/tuxsculpt-root metadata=1.2 UUID=1:2:3:4\n"),
                "{distro}"
            );
            assert!(
                position(&runner, path) < position(&runner, build),
                "{distro}"
            );
        }
    }

    #[test]
    fn the_firmware_can_start_each_disk_and_starts_the_first_one() {
        let runner = combined(&json!({}));
        runner.find(
            "efibootmgr --create --disk /dev/sdb --part 1 --label \"Linux on disk 2\" --loader \\EFI\\BOOT\\BOOTX64.EFI",
        );
        assert!(position(&runner, "Linux on disk 2") < position(&runner, "grub-install"));
    }

    #[test]
    fn grub_for_bios_is_on_every_disk() {
        for (distro, program) in [("arch", "grub-install"), ("fedora", "grub2-install")] {
            let runner =
                combined(&json!({ "distro": { "name": distro }, "boot": { "firmware": "bios" } }));
            for disk in ["/dev/sda", "/dev/sdb"] {
                runner.find(&format!("{program} --target=i386-pc -- {disk}"));
            }
        }
    }

    #[test]
    fn dracut_looks_for_the_array_with_its_root() {
        for distro in ["fedora", "gentoo"] {
            let runner = combined(&json!({ "distro": { "name": distro } }));
            let settings = runner.find("/etc/default/grub");
            assert!(settings.has_input("rd.md.uuid=1:2:3:4\"\n"), "{distro}");
        }
    }

    /// Runs the script with folders for partitions, and programs that treat them as such.
    fn copy(esp: &std::path::Path, other: &std::path::Path) {
        use std::process::Command;
        let script = script("/boot/efi", &["b"]);
        // Mounting takes root, so the other partition is a folder that's there already.
        let start = script.find("    (cd \"$copy\" && find").unwrap();
        let end = script.find("    umount \"$copy\"\ndone").unwrap();
        let body = format!("set -eu\nesp=$1\ncopy=$2\n{}", &script[start..end]);
        let mut shell = Command::new("sh");
        shell.args(["-c", &body, "sh"]).args([esp, other]);
        assert!(shell.status().unwrap().success());
    }

    #[test]
    fn a_copy_ends_up_with_the_same_files() {
        use std::fs;
        let (esp, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let write = |folder: &tempfile::TempDir, file: &str, text: &str| {
            let path = folder.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(&esp, "EFI/BOOT/BOOTX64.EFI", "new");
        write(&esp, "a file", "same");
        write(&other, "EFI/BOOT/BOOTX64.EFI", "old");
        write(&other, "a file", "same");
        write(&other, "vmlinuz-old", "gone");
        copy(esp.path(), other.path());
        let read = |file: &str| fs::read_to_string(other.path().join(file)).ok();
        assert_eq!(read("EFI/BOOT/BOOTX64.EFI").as_deref(), Some("new"));
        assert_eq!(read("a file").as_deref(), Some("same"));
        assert_eq!(read("vmlinuz-old"), None);
        assert_eq!(read("tuxsculpt.new"), None);
    }

    #[test]
    fn a_broken_disk_does_not_stop_the_copy_to_the_next_one() {
        use std::{fs, process::Command};
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().display().to_string();
        let esp = format!("{path}/esp");
        fs::create_dir(&esp).unwrap();
        for file in ["first", "broken", "good"] {
            fs::write(folder.path().join(file), "").unwrap();
        }
        fs::write(
            folder.path().join("mounts"),
            format!("{path}/first {esp} vfat rw\n"),
        )
        .unwrap();
        // Files take the place of partitions, and only the broken one can't be mounted.
        let script = script(&esp, &["missing", "broken", "good"])
            .replace("/proc/mounts", &format!("{path}/mounts"))
            .replace("/dev/disk/by-partuuid", &path)
            .replace("[ -b ", "[ -e ");
        let programs = format!(
            "mount() {{ case \"$*\" in */broken*) return 1;; esac; echo \"$*\" >> {path}/log; }}\numount() {{ :; }}\n"
        );
        let mut shell = Command::new("sh");
        let status = shell.args(["-c", &(programs + &script)]).status().unwrap();
        // The package manager says that something is wrong.
        assert!(!status.success());
        let log = fs::read_to_string(folder.path().join("log")).unwrap();
        assert!(log.contains("/good") && log.lines().count() == 1, "{log}");
    }

    #[test]
    fn a_full_disk_does_not_stop_the_copy_to_the_next_one() {
        use std::{fs, process::Command};
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().display().to_string();
        let esp = format!("{path}/esp");
        fs::create_dir(&esp).unwrap();
        fs::write(format!("{esp}/loader"), "new").unwrap();
        for file in ["first", "full", "good"] {
            fs::write(folder.path().join(file), "").unwrap();
        }
        fs::write(
            folder.path().join("mounts"),
            format!("{path}/first {esp} vfat rw\n"),
        )
        .unwrap();
        let script = script(&esp, &["full", "good"])
            .replace("/proc/mounts", &format!("{path}/mounts"))
            .replace("/dev/disk/by-partuuid", &path)
            .replace("[ -b ", "[ -e ");
        let programs = format!(
            "mount() {{ echo \"$*\" >> {path}/log; }}\numount() {{ rm -f \"$1\"/*; }}\ncp() {{ ! tail -n 1 {path}/log | grep -q /full && command cp \"$@\" && echo copied >> {path}/log; }}\n"
        );
        let mut shell = Command::new("sh");
        let status = shell.args(["-c", &(programs + &script)]).status().unwrap();
        assert!(!status.success());
        let log = fs::read_to_string(folder.path().join("log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        assert!(
            matches!(lines[..], [full, good, "copied"] if full.contains("/full") && good.contains("/good")),
            "{log}"
        );
    }

    #[test]
    fn a_single_disk_needs_none_of_this() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({}));
        super::super::install(Chroot { runner: &runner }, &resolved, &start()).unwrap();
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("copy-efi") && !lines.contains("mdadm"),
            "{lines}"
        );
    }
}
