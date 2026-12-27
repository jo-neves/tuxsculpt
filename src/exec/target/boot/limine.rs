//! Limine, and its menu.

use std::fmt::Write as _;

use super::{
    Startup, add_kernels, entry_token, firmware_entry, kernel_options, kernels_in_boot, no_kernel,
    timeout, windows,
};
use crate::{
    catalog::{Catalog, PinnedRelease},
    config::system::{DistroName, Firmware},
    exec::{
        Failure,
        command::{Cmd, run_with_retries},
        succeeded,
        target::{
            storage::{KEPT, TARGET},
            system::Chroot,
        },
    },
    resolve::Resolved,
};

/// Where every distro's package puts Limine's files.
const FILES: &str = "/usr/share/limine";
/// Limine's folder on the EFI partition. Every version looks for its menu there.
const FOLDER: &str = "/EFI/limine";
/// The folder where a computer looks for a bootloader when none of its own entries starts one.
const FALLBACK_FOLDER: &str = "/EFI/BOOT";
const PROGRAM: &str = "BOOTX64.EFI";
const MENU: &str = "limine.conf";
/// kernel-install runs this after it added or removed a kernel.
const MENU_SCRIPT: &str = "/etc/kernel/install.d/95-limine.install";
/// Where the release is downloaded to on this computer.
const DOWNLOAD: &str = "/run/tuxsculpt/limine.tar.gz";

/// Returns the release that the catalog pins, for distros that don't package Limine.
pub(in crate::exec) fn release() -> Option<(&'static str, &'static PinnedRelease)> {
    let release = Catalog::get().pinned("boot.loader.limine")?;
    Some((release.homepage.as_str(), release))
}

/// Downloads the pinned release on this computer, checks it, and puts Limine where a package would.
pub(in crate::exec) fn download(chroot: Chroot) -> Result<(), Failure> {
    let (_, release) = release().ok_or_else(|| {
        Failure::problem(
            "no_release",
            "There's no known release of Limine.".to_owned(),
        )
    })?;
    let runner = chroot.runner;
    let url = release.url();
    let download = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--output",
        DOWNLOAD,
        "--",
        &url,
    ];
    run_with_retries(runner, &Cmd::new("curl", download))?;
    let checksum = format!("{}  {DOWNLOAD}\n", release.sha256);
    let check = Cmd::new("sha256sum", ["-c", "-"]).input(checksum);
    if !succeeded(runner.run(&check))? {
        return Err(Failure::problem(
            "unexpected_download",
            format!("The file at {url} isn't the one that tuxsculpt knows, so it wasn't used."),
        ));
    }
    let folder = format!("{TARGET}{FILES}");
    runner.run(&Cmd::new("mkdir", ["--parents", "--", &folder]))?;
    // Short options, because Alpine's tar only knows those.
    let member = format!("limine-binary/{PROGRAM}");
    let unpack = [
        "-xzf",
        DOWNLOAD,
        "-C",
        &folder,
        "-o",
        "--strip-components=1",
        &member,
    ];
    runner.run(&Cmd::new("tar", unpack))?;
    runner
        .run(&Cmd::new("rm", ["--force", "--", DOWNLOAD]))
        .map(|_| ())
}

/// Installs Limine and writes its menu.
pub(super) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<(), Failure> {
    let folders = if resolved.target.firmware == Firmware::Bios {
        install_for_bios(chroot, startup)?;
        vec![startup.kernels.to_owned()]
    } else {
        install_for_uefi(chroot, resolved, startup)?
    };
    if resolved.uses_kernel_install() {
        return write_changing_menu(chroot, resolved, startup, &folders);
    }
    let menu = fixed_menu(chroot, resolved, startup)?;
    folders
        .iter()
        .try_for_each(|folder| chroot.write(&format!("{folder}/{MENU}"), "0600", menu.as_str()))
}

fn install_for_bios(chroot: Chroot, startup: &Startup) -> Result<(), Failure> {
    let stage = format!("{FILES}/limine-bios.sys");
    chroot.run("cp", ["--", &stage, startup.kernels])?;
    let number = startup.bios_partition.map(|number| number.to_string());
    let args = ["bios-install", startup.disk];
    let install = Chroot::command("limine", args.into_iter().chain(number.as_deref()));
    chroot.runner.run(&install.must_finish()).map(|_| ())
}

/// Returns the folders that need a menu.
fn install_for_uefi(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
) -> Result<Vec<String>, Failure> {
    let program = format!("{FILES}/{PROGRAM}");
    let copy = |folder: &str| {
        chroot.run("mkdir", ["--parents", "--", folder])?;
        chroot.run("cp", ["--", &program, folder])
    };
    let folder = format!("{}{FOLDER}", startup.esp);
    copy(&folder)?;
    if startup.has_firmware_access {
        firmware_entry(chroot, resolved, startup, "\\EFI\\limine\\BOOTX64.EFI")?;
    }
    let mut folders = vec![folder];
    // The firmware can forget its entry. Another system's copy goes back there after the install.
    let fallback = format!("{}{FALLBACK_FOLDER}", startup.esp);
    let kept = format!("{fallback}/{PROGRAM}{KEPT}");
    if !succeeded(chroot.run("test", ["-e", &kept]))? {
        copy(&fallback)?;
        folders.push(fallback);
    }
    Ok(folders)
}

/// Returns the start of a path to the kernels, as Limine writes it.
fn kernel_volume(startup: &Startup) -> String {
    match startup.kernels_id {
        Some(id) if startup.kernels != startup.esp && !startup.esp.is_empty() => {
            format!("guid({id}):")
        }
        // The same partition as the menu's.
        _ => "boot():".to_owned(),
    }
}

/// Returns the menu for Arch and Alpine, whose kernels keep their names when they're updated.
fn fixed_menu(chroot: Chroot, resolved: &Resolved, startup: &Startup) -> Result<String, Failure> {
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
    let volume = kernel_volume(startup);
    let options = kernel_options(resolved, startup);
    let mut menu = menu_start(resolved);
    for kernel in &kernels {
        let _ = write!(
            menu,
            "\n/{distro} ({kernel})\n    protocol: linux\n    path: {volume}/vmlinuz-{kernel}\n    cmdline: {options}\n    module_path: {volume}/initramfs-{kernel}{end}\n"
        );
    }
    menu.push_str(&startup.windows.map_or_default(windows::limine_entry));
    Ok(menu)
}

fn menu_start(resolved: &Resolved) -> String {
    let seconds = timeout(resolved).unwrap_or(5);
    format!("# Written by tuxsculpt.\ntimeout: {seconds}\n")
}

/// Sets up the menu for Debian, Ubuntu and Fedora, where each kernel update has a new name. A
/// script writes the menu again whenever kernel-install adds or removes a kernel.
fn write_changing_menu(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
    folders: &[String],
) -> Result<(), Failure> {
    let script = menu_script(
        &format!("{}/loader/entries", startup.kernels),
        &entry_token(resolved),
        &kernel_volume(startup),
        &menu_start(resolved),
        &startup.windows.map_or_default(windows::limine_entry),
        folders,
    );
    chroot.write(MENU_SCRIPT, "0755", script)?;
    if resolved.target.distro.uses_apt() {
        for (path, hook) in APT_HOOKS {
            chroot.write(path, "0755", hook)?;
        }
    }
    add_kernels(chroot, resolved, startup)?;
    // kernel-install can succeed when a script of its fails.
    folders.iter().try_for_each(|folder| {
        let menu = format!("{folder}/{MENU}");
        chroot
            .run("grep", ["--quiet", "--", "module_path: ", &menu])
            .map(|_| ())
    })
}

/// Debian's and Ubuntu's kernels only tell kernel-install about themselves when systemd-boot's
/// package is there. These do the same after a kernel or its initramfs changed.
const APT_HOOKS: [(&str, &str); 3] = [
    ("/etc/kernel/postinst.d/zz-limine", ADD_HOOK),
    ("/etc/initramfs/post-update.d/limine", ADD_HOOK),
    (
        "/etc/kernel/postrm.d/zz-limine",
        "#!/bin/sh\n# Written by tuxsculpt. Removes a kernel from Limine's menu.\nset -eu\nkernel-install remove \"$1\" >&2\n",
    ),
];
const ADD_HOOK: &str = "#!/bin/sh
# Written by tuxsculpt. Adds a kernel to Limine's menu.
set -eu
kernel=\"/boot/vmlinuz-$1\"
initramfs=\"/boot/initrd.img-$1\"
# The kernel is installed first, and can't start without its initramfs.
[ -f \"$kernel\" ] && [ -f \"$initramfs\" ] || exit 0
kernel-install add \"$1\" \"$kernel\" \"$initramfs\" >&2
";

/// Returns the script that turns kernel-install's entries in the folder `entries` into Limine's
/// menu, newest kernel first, and writes it to each of `folders`.
fn menu_script(
    entries: &str,
    token: &str,
    volume: &str,
    start: &str,
    end: &str,
    folders: &[String],
) -> String {
    let folders = folders.join(" ");
    format!(
        r#"#!/bin/sh
# Written by tuxsculpt. Lists every kernel that kernel-install added in Limine's menu.
set -eu
umask 077
menu() {{
    cat <<'END'
{start}END
    find {entries} -name '{token}-*.conf' | sort --version-sort --reverse | while read -r entry; do
        awk -v volume='{volume}' '
            {{ key = $1; sub(/^[^ \t]+[ \t]+/, "") }}
            key == "initrd" {{ modules = modules "    module_path: " volume $0 "\n"; next }}
            {{ value[key] = $0 }}
            END {{
                print "\n/" value["title"] " (" value["version"] ")"
                print "    protocol: linux"
                print "    path: " volume value["linux"]
                print "    cmdline: " value["options"]
                printf "%s", modules
            }}' "$entry"
    done
    cat <<'END'
{end}END
}}
for folder in {folders}; do
    # Half a menu would start nothing.
    menu > "$folder/{MENU}.new"
    mv "$folder/{MENU}.new" "$folder/{MENU}"
done
"#
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use serde_json::json;

    use super::*;
    use crate::exec::{
        target::storage::Windows,
        testing::{Recorder, resolved},
    };

    fn windows() -> Windows {
        let esp_id = "ABCD-1234".to_owned();
        Windows::Uefi { esp_id }
    }

    /// Arch on its own disk, where the EFI partition has the kernels too.
    fn alone<'a>() -> Startup<'a> {
        Startup {
            disk: "/dev/sda",
            root_id: "1111-2222",
            luks_id: None,
            subvolume: None,
            has_firmware_access: true,
            esp: "/boot",
            esp_number: Some(1),
            esp_id: Some("aaaa-1"),
            kernels: "/boot",
            kernels_id: None,
            bios_partition: None,
            windows: None,
        }
    }

    fn arch(firmware: &str) -> Resolved {
        resolved(
            &json!({ "boot": { "loader": "limine", "firmware": firmware, "timeout_seconds": 3 } }),
        )
    }

    fn kernels() -> Recorder {
        Recorder::default().answer("find /boot", "vmlinuz-linux\nvmlinuz-linux-lts\n")
    }

    #[test]
    fn the_menu_lists_each_kernel() {
        let runner = kernels().fail("test -e /boot/EFI/BOOT/BOOTX64.EFI.tuxsculpt");
        install(Chroot { runner: &runner }, &arch("uefi"), &alone()).unwrap();
        runner.find("cp -- /usr/share/limine/BOOTX64.EFI /boot/EFI/limine");
        runner.find("efibootmgr --create --disk /dev/sda --part 1 --label Arch --loader \\EFI\\limine\\BOOTX64.EFI");
        // No other system has a copy there, so the disk also starts on a computer that doesn't know it.
        runner.find("cp -- /usr/share/limine/BOOTX64.EFI /boot/EFI/BOOT");
        for folder in ["limine", "BOOT"] {
            let menu = runner.find(&format!("/boot/EFI/{folder}/limine.conf"));
            assert!(menu.has_input(
                "timeout: 3\n\n/Arch (linux)\n    protocol: linux\n    path: boot():/vmlinuz-linux\n    cmdline: root=UUID=1111-2222 rw\n    module_path: boot():/initramfs-linux.img\n\n/Arch (linux-lts)\n"
            ), "{menu:?}");
            assert!(!menu.has_input("Windows"));
        }
    }

    #[test]
    fn next_to_windows_the_kernels_are_on_their_own_partition() {
        let runner = kernels();
        let windows = windows();
        let startup = Startup {
            esp: "/boot/efi",
            kernels_id: Some("aaaa-3"),
            windows: Some(&windows),
            ..alone()
        };
        install(Chroot { runner: &runner }, &arch("uefi"), &startup).unwrap();
        let menu = runner.find("/boot/efi/EFI/limine/limine.conf");
        assert!(menu.has_input("path: guid(aaaa-3):/vmlinuz-linux\n"));
        assert!(menu.has_input("module_path: guid(aaaa-3):/initramfs-linux.img\n"));
        assert!(menu.has_input("\n/Windows\n    protocol: efi\n"));
        // Windows' own copy stays.
        runner.find("test -e /boot/efi/EFI/BOOT/BOOTX64.EFI.tuxsculpt");
        assert!(!runner.lines().concat().contains("EFI/BOOT/limine.conf"));
        assert!(!runner.lines().concat().contains("/boot/efi/EFI/BOOT\""));
    }

    #[test]
    fn old_computers_get_it_on_the_disk_itself() {
        let runner = kernels();
        let startup = Startup {
            esp: "",
            esp_number: None,
            kernels_id: Some("aaaa-2"),
            bios_partition: Some(1),
            ..alone()
        };
        install(Chroot { runner: &runner }, &arch("bios"), &startup).unwrap();
        runner.find("cp -- /usr/share/limine/limine-bios.sys /boot");
        let command = runner.find("limine bios-install");
        assert!(
            command
                .to_string()
                .ends_with("limine bios-install /dev/sda 1")
        );
        assert!(!command.can_be_stopped());
        assert!(
            runner
                .find("/boot/limine.conf")
                .has_input("path: boot():/vmlinuz-linux\n")
        );
        assert!(!runner.lines().concat().contains("efibootmgr"));
        // MBR disks have room for it before the first partition.
        let runner = kernels();
        let startup = Startup {
            bios_partition: None,
            ..startup
        };
        install(Chroot { runner: &runner }, &arch("bios"), &startup).unwrap();
        assert!(
            runner
                .find("limine bios-install")
                .to_string()
                .ends_with("/dev/sda")
        );
    }

    #[test]
    fn alpine_names_its_initramfs_differently() {
        let runner = Recorder::default()
            .answer("find /boot", "vmlinuz-lts\n")
            .answer("kernel.release", "7.3.10-0-lts\n");
        let resolved =
            resolved(&json!({ "distro": { "name": "alpine" }, "boot": { "loader": "limine" } }));
        super::super::install(Chroot { runner: &runner }, &resolved, &alone()).unwrap();
        let menu = runner.find("limine.conf");
        assert!(
            menu.has_input("module_path: boot():/initramfs-lts\n"),
            "{menu:?}"
        );
        assert!(
            menu.has_input("cmdline: root=UUID=1111-2222 modules="),
            "{menu:?}"
        );
    }

    #[test]
    fn no_kernel_is_a_problem() {
        let runner = Recorder::default();
        assert!(install(Chroot { runner: &runner }, &arch("uefi"), &alone()).is_err());
    }

    #[test]
    fn debian_and_fedora_write_the_menu_again_after_each_update() {
        for (distro, uses_apt) in [("debian", true), ("ubuntu", true), ("fedora", false)] {
            let runner = Recorder::default()
                .fail("BOOTX64.EFI.tuxsculpt")
                .answer("find /boot", "vmlinuz-6.12.0-amd64\n")
                .answer("find /usr/lib/modules", "/usr/lib/modules/7.3.9.fc45\n");
            let resolved =
                resolved(&json!({ "distro": { "name": distro }, "boot": { "loader": "limine" } }));
            let startup = Startup {
                esp: "/boot/efi",
                kernels: "/boot/efi",
                ..alone()
            };
            super::super::install(Chroot { runner: &runner }, &resolved, &startup).unwrap();
            let lines = runner.lines();
            let at = |text: &str| {
                let found = lines.iter().position(|line| line.contains(text));
                found.unwrap_or_else(|| panic!("{text}: {lines:#?}"))
            };
            // The script has to be there before the first kernel is added.
            assert!(at(MENU_SCRIPT) < at("kernel-install add"), "{distro}");
            at("grep --quiet -- \"module_path: \" /boot/efi/EFI/limine/limine.conf");
            let has_hooks = lines.concat().contains("/etc/kernel/postinst.d/zz-limine");
            assert_eq!(has_hooks, uses_apt, "{distro}");
            assert!(!lines.concat().contains("bootctl"), "{distro}");
        }
    }

    #[test]
    fn the_script_lists_the_newest_kernel_first() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap();
        let entries = format!("{root}/entries");
        fs::create_dir(&entries).unwrap();
        for version in ["6.9.1", "6.12.0"] {
            let entry = format!(
                "title      Debian GNU/Linux 13\nversion    {version}\nsort-key   debian\noptions    root=UUID=1 quiet  rw\nlinux      /debian/{version}/linux\ninitrd     /debian/{version}/microcode\ninitrd     /debian/{version}/initrd.img\n"
            );
            fs::write(format!("{entries}/debian-{version}.conf"), entry).unwrap();
        }
        fs::write(format!("{entries}/other-7.conf"), "title Other\n").unwrap();
        let folders = ["one", "two"].map(|name| format!("{root}/{name}"));
        for folder in &folders {
            fs::create_dir(folder).unwrap();
        }
        let end = windows::limine_entry(&windows());
        let script = menu_script(
            &entries,
            "debian",
            "guid(aaaa-3):",
            "timeout: 5\n",
            &end,
            &folders,
        );
        let status = Command::new("sh").args(["-c", &script]).status().unwrap();
        assert!(status.success());
        for folder in &folders {
            let menu = fs::read_to_string(format!("{folder}/limine.conf")).unwrap();
            assert_eq!(
                menu,
                "timeout: 5\n\n/Debian GNU/Linux 13 (6.12.0)\n    protocol: linux\n    path: guid(aaaa-3):/debian/6.12.0/linux\n    cmdline: root=UUID=1 quiet  rw\n    module_path: guid(aaaa-3):/debian/6.12.0/microcode\n    module_path: guid(aaaa-3):/debian/6.12.0/initrd.img\n\n/Debian GNU/Linux 13 (6.9.1)\n    protocol: linux\n    path: guid(aaaa-3):/debian/6.9.1/linux\n    cmdline: root=UUID=1 quiet  rw\n    module_path: guid(aaaa-3):/debian/6.9.1/microcode\n    module_path: guid(aaaa-3):/debian/6.9.1/initrd.img\n\n/Windows\n    protocol: efi\n    path: boot():/EFI/Microsoft/Boot/bootmgfw.efi\n"
            );
            assert!(!fs::exists(format!("{folder}/limine.conf.new")).unwrap());
        }
    }

    #[test]
    fn only_the_pinned_release_is_unpacked() {
        let runner = Recorder::default();
        download(Chroot { runner: &runner }).unwrap();
        let (_, release) = release().unwrap();
        runner.find(&format!(
            "https://github.com/limine-bootloader/limine/releases/download/v{}/",
            release.version
        ));
        assert!(runner.find("sha256sum").has_input(&release.sha256));
        runner.find(&format!("tar -xzf {DOWNLOAD} -C {TARGET}/usr/share/limine"));

        let runner = Recorder::default().fail("sha256sum");
        let Err(Failure::Problem(problem)) = download(Chroot { runner: &runner }) else {
            panic!("it should fail");
        };
        assert_eq!(problem.code, "unexpected_download");
        assert!(!runner.lines().concat().contains("tar "));
    }
}
