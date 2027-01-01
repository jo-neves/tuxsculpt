//! rEFInd, and its menu.

use std::fmt::Write as _;

use super::{
    Startup, entries, firmware_entry, kernel_options, kernels_in_boot, no_kernel, timeout,
};
use crate::{
    config::system::DistroName,
    exec::{
        Failure, succeeded,
        target::{chroot::Chroot, storage::KEPT},
    },
    resolve::Resolved,
};

pub(super) const FOLDER: &str = "/EFI/refind";
/// The folder where a computer looks for a bootloader when none of its own entries starts one.
pub(super) const FALLBACK_FOLDER: &str = "/EFI/BOOT";
pub(super) const PROGRAM: &str = "refind_x64.efi";
pub(super) const FALLBACK: &str = "BOOTX64.EFI";
const MENU: &str = "refind.conf";
const STYLE: entries::Style = entries::Style {
    name: "refind",
    menu: MENU,
    // awk prints it for each of kernel-install's entries.
    print: r#"print "\nmenuentry \"" value["title"] " (" value["version"] ")\" {"
                if (volume != "") print "    volume " volume
                print "    loader " value["linux"]
                print "    options \"" value["options"] "\""
                n = split(modules, files, "\n")
                for (i = 1; i < n; i++) print "    initrd " files[i]
                print "}""#,
};

/// Installs rEFInd and writes its menu.
pub(super) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let folders = copy_files(chroot, startup)?;
    if startup.has_firmware_access {
        firmware_entry(chroot, resolved, startup, "\\EFI\\refind\\refind_x64.efi")?;
    }
    let start = menu_start(resolved);
    if resolved.uses_kernel_install() {
        let volume = volume(startup).unwrap_or_default();
        return entries::keep_menu(
            chroot,
            resolved,
            startup,
            &STYLE,
            (volume, &start, ""),
            &folders,
        );
    }
    let menu = start + &fixed_entries(chroot, resolved, startup)?;
    folders
        .iter()
        .try_for_each(|folder| chroot.write(&format!("{folder}/{MENU}"), "0600", menu.as_str()))
}

/// Copies rEFInd to the EFI partition, and returns the folders that need a menu.
fn copy_files(chroot: Chroot, startup: &Startup) -> Result<Vec<String>, Failure> {
    // Each distro has its own place for it, and Fedora's has the version in its name.
    let found = chroot.run("find", ["/usr/share", "-name", PROGRAM])?;
    let program = found.lines().next().ok_or_else(|| {
        let message = "rEFInd's package has no file to start.".to_owned();
        Failure::problem("no_bootloader", message)
    })?;
    let source = program.trim_end_matches(PROGRAM);
    let copy = |folder: &str, name: &str| {
        chroot.run("mkdir", ["--parents", "--", folder])?;
        chroot.run("cp", ["--", program, &format!("{folder}/{name}")])?;
        // Without its pictures, it only has text.
        let icons = format!("{source}icons");
        chroot.run("cp", ["--recursive", "--", &icons, folder])
    };
    let folder = format!("{}{FOLDER}", startup.esp);
    copy(&folder, PROGRAM)?;
    let mut folders = vec![folder];
    // The firmware can forget its entry. Another system's copy goes back there after the install.
    let fallback = format!("{}{FALLBACK_FOLDER}", startup.esp);
    if !succeeded(chroot.run("test", ["-e", &format!("{fallback}/{FALLBACK}{KEPT}")]))? {
        copy(&fallback, FALLBACK)?;
        folders.push(fallback);
    }
    Ok(folders)
}

/// Returns the partition with the kernels, when it isn't the one with rEFInd.
fn volume<'a>(startup: &Startup<'a>) -> Option<&'a str> {
    startup
        .kernels_id
        .filter(|_| startup.kernels != startup.esp)
}

/// Returns the settings. rEFInd finds other systems by itself, but the kernels of this one only start
/// with the options in the menu.
fn menu_start(resolved: &Resolved) -> String {
    let seconds = match timeout(resolved) {
        // Its own 0 means to wait for a key.
        Some(0) => -1,
        Some(seconds) => i32::from(seconds),
        None => 5,
    };
    format!(
        "# Written by tuxsculpt.\n\
         timeout {seconds}\n\
         scanfor manual,internal,external\n\
         scan_all_linux_kernels false\n\
         dont_scan_dirs +,EFI/BOOT,EFI/refind\n\
         default_selection 1\n"
    )
}

/// Returns the entries for Arch and Alpine, whose kernels keep their names when they're updated.
fn fixed_entries(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<String, Failure> {
    let kernels = kernels_in_boot(chroot)?;
    if kernels.is_empty() {
        return Err(no_kernel());
    }
    let distro = resolved.target.distro;
    let end = if distro == DistroName::Alpine {
        ""
    } else {
        ".img"
    };
    let volume = volume(startup).map_or_default(|id| format!("    volume {id}\n"));
    let options = kernel_options(resolved, startup);
    let mut menu = String::new();
    for kernel in &kernels {
        let _ = write!(
            menu,
            "\nmenuentry \"{distro} ({kernel})\" {{\n{volume}    loader /vmlinuz-{kernel}\n    initrd /initramfs-{kernel}{end}\n    options \"{options}\"\n}}\n"
        );
    }
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use serde_json::{Value, json};

    use super::{super::tests::start, *};
    use crate::exec::testing::{Recorder, resolved};

    fn run(changes: &Value, runner: Recorder) -> Recorder {
        let runner = runner.answer(
            "find /usr/share -name",
            "/usr/share/refind/refind_x64.efi\n",
        );
        install(Chroot { runner: &runner }, &resolved(changes), &start()).unwrap();
        runner
    }

    #[test]
    fn arch_gets_a_menu_with_its_kernels() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-linux\n");
        let changes = json!({ "boot": { "loader": "refind", "timeout_seconds": 0 } });
        let runner = run(&changes, runner);
        runner.find("cp -- /usr/share/refind/refind_x64.efi /boot/efi/EFI/refind/refind_x64.efi");
        runner.find("--loader \\EFI\\refind\\refind_x64.efi");
        let menu = runner.find("/boot/efi/EFI/refind/refind.conf");
        assert!(menu.has_input("timeout -1\n"));
        assert!(menu.has_input("menuentry \"Arch (linux)\" {\n    loader /vmlinuz-linux\n    initrd /initramfs-linux.img\n    options \"rd.luks.name=3333-4444=root root=UUID=1111-2222 rw\"\n}\n"));
    }

    #[test]
    fn the_script_writes_entries_that_refind_reads() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap();
        let entry = "title Debian\nversion 6.12\noptions root=UUID=1 quiet\nlinux /debian/6.12/linux\ninitrd /debian/6.12/initrd.img\n";
        fs::write(format!("{root}/debian-6.12.conf"), entry).unwrap();
        let folders = [root.to_owned()];
        let script = entries::menu_script(&STYLE, (root, "debian"), ("abcd", "", ""), &folders);
        let status = Command::new("sh").args(["-c", &script]).status().unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(format!("{root}/refind.conf")).unwrap(),
            "\nmenuentry \"Debian (6.12)\" {\n    volume abcd\n    loader /debian/6.12/linux\n    options \"root=UUID=1 quiet\"\n    initrd /debian/6.12/initrd.img\n}\n"
        );
    }

    #[test]
    fn debian_writes_the_menu_again_after_each_kernel() {
        let runner = Recorder::default().answer("find /boot", "vmlinuz-6.12\n");
        let changes = json!({ "distro": { "name": "debian" }, "boot": { "loader": "refind" } });
        let runner = run(&changes, runner);
        let script = runner.find("/etc/kernel/install.d/95-refind.install");
        assert!(script.has_input("menuentry"));
        runner.find("/etc/kernel/postinst.d/zz-refind");
    }
}
