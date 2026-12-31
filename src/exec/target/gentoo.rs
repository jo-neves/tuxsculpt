//! Gentoo. Portage does all the work: `tuxsculpt` unpacks Gentoo's own base system, writes Portage's
//! settings, and asks it for packages.

use std::{fmt::Write as _, path::Path, thread};

use super::{boot, chroot::Chroot, init::Openrc, repos::gpg, system, theme::ENVIRONMENT};
use crate::{
    config::{
        desktop::DesktopEnvironment,
        hardware::Network,
        system::{Bootloader, GentooPackages, Init, Locale},
        text::HttpsUrl,
    },
    detect::linux,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
    },
    resolve::{Resolved, jobs_in_memory},
};

pub(in crate::exec) const DEFAULT_MIRROR: &str = "https://distfiles.gentoo.org";
/// Where the firewall's service reads its rules.
pub(super) const FIREWALL_RULES: &str = "/var/lib/nftables/rules-save";
/// Where the base system's signature is checked, outside the new system.
const WORK_FOLDER: &str = "/run/tuxsculpt/gentoo";
/// The key that signs Gentoo's weekly releases.
const KEY: &str = include_str!("../../../catalog/keys/gentoo-release.asc");
/// Remembers which compiler options the whole system was compiled with.
const COMPILED: &str = "/var/lib/tuxsculpt/compiled";
/// Remembers which compiler options the packages in [`OWN_PACKAGES`] were compiled with.
const COMPILING: &str = "/var/lib/tuxsculpt/compiling";
/// Where Portage keeps the packages that it compiled here.
const OWN_PACKAGES: &str = "/var/cache/binpkgs";
const BOOT: &str = "boot";
const PIPEWIRE: &str = "media-video/pipewire";
const PULSEAUDIO: &str = "media-sound/pulseaudio-daemon";
/// Lets Portage turn on what packages need from each other. What only the user can decide, such as
/// licenses and testing versions, stays off.
const EMERGE_OPTIONS: [&str; 8] = [
    "--usepkg",
    "--quiet-build=y",
    "--color=n",
    "--autounmask-use=y",
    "--autounmask-license=n",
    "--autounmask-keep-keywords=y",
    "--autounmask-keep-masks=y",
    "--autounmask-continue=y",
];

/// Installs Gentoo's base system, and the files and tools that the next steps need. `volumes` are the
/// settings of what `OpenRC` unlocks after the root, and `crypttab` are systemd's. The boot menu gets
/// `kernel_options`.
pub(super) fn bootstrap(
    chroot: Chroot,
    resolved: &Resolved,
    fstab: &str,
    crypttab: &str,
    volumes: &str,
    kernel_options: &str,
) -> Result<(), Failure> {
    unpack_base(chroot, resolved)?;
    chroot.share_dns()?;
    // Administrators use sudo or doas.
    chroot.run("passwd", ["--lock", "root"])?;
    chroot.write("/etc/fstab", "0644", fstab)?;
    // The kernel's package builds the initramfs, so its settings come first. What this computer
    // needs can't be found out reliably from inside the new system.
    let settings = "hostonly=\"no\"\n";
    chroot.write("/etc/dracut.conf.d/10-tuxsculpt.conf", "0644", settings)?;
    if resolved.loader == Bootloader::SystemdBoot {
        // Without them, the package refuses to add the kernel to the menu from a chroot.
        let options = format!("{kernel_options}\n");
        chroot.write("/etc/kernel/cmdline", "0644", options)?;
    }
    let locale = resolved.config.locale.as_ref();
    let keymap = locale.and_then(|locale| locale.console_keymap.as_deref());
    let console = format!("KEYMAP={}\n", keymap.unwrap_or("us"));
    chroot.write("/etc/vconsole.conf", "0644", console)?;
    // Portage adds what packages need from each other to the last file of the folder, which would
    // otherwise be the one with the config's own choices.
    let own_flags = "/etc/portage/package.use/zz-autounmask";
    chroot.run("touch", ["--", own_flags])?;
    // Other distros have this one, which PAM reads and later steps add to.
    chroot.run("touch", ["--", ENVIRONMENT])?;

    run_with_retries(chroot.runner, &Chroot::command("emerge-webrsync", []))?;
    write_settings(chroot, resolved)?;
    let has_openrc = resolved.init == Init::Openrc;
    let tools = [
        ("sys-fs/cryptsetup", resolved.has("encryption.luks")),
        ("sys-fs/mdadm", resolved.has("disk.raid")),
    ];
    let tools: Vec<_> = tools
        .into_iter()
        .filter(|(_, is_needed)| *is_needed)
        .map(|(name, _)| name.to_owned())
        .collect();
    install_packages(chroot, &tools)?;
    if has_openrc {
        return start_with_openrc(chroot, resolved, volumes);
    }
    if crypttab.is_empty() {
        return Ok(());
    }
    chroot.write("/etc/crypttab", "0600", crypttab)
}

/// Turns on what `OpenRC` doesn't start by itself.
fn start_with_openrc(chroot: Chroot, resolved: &Resolved, volumes: &str) -> Result<(), Failure> {
    if resolved.has("disk.raid") {
        // It starts the arrays that the initramfs leaves alone.
        Openrc::enable_in(chroot, BOOT, &["mdraid"])?;
    }
    if !volumes.is_empty() {
        let settings = format!("# Written by tuxsculpt.\n{volumes}");
        chroot.write("/etc/conf.d/dmcrypt", "0644", settings)?;
        Openrc::enable_in(chroot, BOOT, &["dmcrypt"])?;
    }
    for port in system::serial_ports(resolved) {
        // The kernel's speed is kept.
        let id = system::sysvinit_id(port);
        let line = format!("{id}:12345:respawn:/sbin/agetty --keep-baud 115200,9600 {port} vt100");
        system::set_inittab_line(chroot, id, &line)?;
    }
    Ok(())
}

/// Returns which of Gentoo's base systems fits, such as `musl-hardened-openrc`.
fn variant(resolved: &Resolved) -> String {
    let parts = [
        (resolved.target.is_musl, "musl-"),
        (resolved.is_hardened(), "hardened-"),
    ];
    let mut name: String = parts
        .into_iter()
        .filter(|(is_chosen, _)| *is_chosen)
        .map(|(_, part)| part)
        .collect();
    name.push_str(match resolved.init {
        Init::Systemd => "systemd",
        _ => "openrc",
    });
    name
}

/// Returns the mirrors to download from, best first.
fn mirrors(resolved: &Resolved) -> Vec<&str> {
    let distro = resolved.config.distro.as_ref();
    let chosen = distro.and_then(|distro| distro.mirrors.as_ref());
    let chosen = chosen.into_iter().flatten().map(HttpsUrl::as_str);
    let mut mirrors: Vec<_> = chosen.map(|mirror| mirror.trim_end_matches('/')).collect();
    if mirrors.is_empty() {
        mirrors.push(DEFAULT_MIRROR);
    }
    mirrors
}

/// Downloads the newest base system, checks who signed it, and unpacks it.
fn unpack_base(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let runner = chroot.runner;
    let clean = Cmd::new("rm", ["--recursive", "--force", "--", WORK_FOLDER]);
    // A folder left by a stopped install could hold other keys.
    runner.run(&clean)?;
    let folder = ["--parents", "--mode=0700", "--", WORK_FOLDER];
    runner.run(&Cmd::new("mkdir", folder))?;
    runner.run(&gpg(WORK_FOLDER, &["--import"]).input(KEY))?;

    let base = mirrors(resolved)
        .first()
        .map_or_default(|mirror| format!("{mirror}/releases/amd64/autobuilds"));
    let variant = variant(resolved);
    let list = format!("{WORK_FOLDER}/latest.txt");
    download(
        chroot,
        &format!("{base}/latest-stage3-amd64-{variant}.txt"),
        &list,
    )?;
    // Unlike "--decrypt", this fails when there's no signature at all.
    let verify = gpg(WORK_FOLDER, &["--output", "-", "--verify", "--", &list]);
    let signed = runner.run(&verify).map_err(unsigned)?;
    let path = newest(&signed, &variant).ok_or_else(|| {
        let message =
            format!("Gentoo's list of base systems at {base} has none for \"{variant}\".");
        Failure::problem("download_failed", message)
    })?;

    // On the disk, because it may not fit in memory.
    let archive = format!("{TARGET}/stage3.tar.xz");
    let signature = format!("{WORK_FOLDER}/stage3.tar.xz.asc");
    download(chroot, &format!("{base}/{path}.asc"), &signature)?;
    download(chroot, &format!("{base}/{path}"), &archive)?;
    let verify = gpg(WORK_FOLDER, &["--verify", "--", &signature, &archive]);
    runner.run(&verify).map_err(unsigned)?;
    let unpack = [
        "--extract",
        "--preserve-permissions",
        "--xattrs-include=*.*",
        "--numeric-owner",
        "--file",
        &archive,
        "--directory",
        TARGET,
    ];
    runner.run(&Cmd::new("tar", unpack))?;
    runner.run(&Cmd::new("rm", ["--force", "--", &archive]))?;
    runner.run(&clean).map(|_| ())
}

/// Returns the path of the base system in Gentoo's list, such as
/// `20261227T170109Z/stage3-amd64-openrc-20261227T170109Z.tar.xz`.
fn newest<'a>(list: &'a str, variant: &str) -> Option<&'a str> {
    let start = format!("stage3-amd64-{variant}-");
    let is_date = |text: &str| {
        let is_part = |part: char| part.is_ascii_digit() || matches!(part, 'T' | 'Z');
        !text.is_empty() && text.chars().all(is_part)
    };
    let paths = list.lines().filter_map(|line| line.split(' ').next());
    paths.into_iter().find(|path| {
        path.split_once('/').is_some_and(|(folder, file)| {
            let date = file
                .strip_prefix(&start)
                .and_then(|rest| rest.strip_suffix(".tar.xz"));
            is_date(folder) && date.is_some_and(is_date)
        })
    })
}

fn download(chroot: Chroot, url: &str, file: &str) -> Result<(), Failure> {
    let options = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--output",
        file,
        "--",
        url,
    ];
    run_with_retries(chroot.runner, &Cmd::new("curl", options)).map(|_| ())
}

fn unsigned(failure: Failure) -> Failure {
    match failure {
        Failure::Cancelled => failure,
        Failure::Problem(_) => Failure::problem(
            "wrong_signature",
            "The base system isn't signed by Gentoo, so it wasn't used.".to_owned(),
        ),
    }
}

/// Writes Portage's settings, and brings every package in line with them.
pub(super) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    write_settings(chroot, resolved)?;
    if compiles_everything(resolved) {
        compile_everything(chroot, resolved)?;
    } else {
        // What was compiled isn't anymore, once packages are ready-made again.
        chroot.run("rm", ["--force", "--", COMPILED, COMPILING])?;
        update_world(chroot, &["--update", "--deep", "--changed-use"])?;
    }
    if !resolved.has("desktop") {
        return Ok(());
    }
    // The recipe of xdg-desktop-portal uses its `glib-mkenums`, but doesn't say so. Without it,
    // compiling the portal fails.
    let options = ["--oneshot", "--noreplace", "--", "dev-util/glib-utils"];
    let options = EMERGE_OPTIONS.into_iter().chain(options);
    chroot.run("emerge", options).map(|_| ())
}

/// Compiles every package again, unless they were already compiled with the same options.
fn compile_everything(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let flags = format!("{}\n", compiler_flags(resolved));
    let is_for_flags = |file| -> Result<bool, Failure> {
        // Without the file, nothing was compiled yet.
        let find = [file, "-type", "f", "-exec", "cat", "{}", "+"];
        match chroot.run("find", find) {
            Err(Failure::Problem(_)) => Ok(false),
            result => Ok(result?.trim() == flags.trim()),
        }
    };
    if is_for_flags(COMPILED)? {
        return update_world(chroot, &["--update", "--deep", "--changed-use"]);
    }
    // Portage installs a package that it kept, whatever options it was compiled with. Those of a
    // stopped try have the same options, so they stay.
    if !is_for_flags(COMPILING)? {
        let old = ["--recursive", "--force", "--", OWN_PACKAGES, COMPILED];
        chroot.run("rm", old)?;
        chroot.write(COMPILING, "0644", flags.as_str())?;
    }
    update_world(chroot, &["--emptytree"])?;
    chroot.write(COMPILED, "0644", flags)
}

fn update_world(chroot: Chroot, options: &[&str]) -> Result<(), Failure> {
    let options = EMERGE_OPTIONS.iter().chain(options).copied();
    // It can take hours, so it can be stopped. What was compiled is kept for the next try.
    let emerge = Chroot::command("emerge", options.chain(["--", "@world"]));
    chroot.runner.run(&emerge).map(|_| ())
}

fn compiles_everything(resolved: &Resolved) -> bool {
    let gentoo = resolved.config.gentoo.as_ref();
    gentoo.and_then(|gentoo| gentoo.packages) == Some(GentooPackages::Compile)
}

fn compiler_flags(resolved: &Resolved) -> &str {
    let gentoo = resolved.config.gentoo.as_ref();
    let flags = gentoo.and_then(|gentoo| gentoo.cflags.as_ref());
    flags.map_or("-O2 -pipe", |flags| flags.as_str())
}

fn write_settings(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    chroot.write("/etc/portage/make.conf", "0644", make_conf(resolved))?;
    let flags = "/etc/portage/package.use/tuxsculpt";
    chroot.write(flags, "0644", package_flags(resolved))?;
    let gentoo = resolved.config.gentoo.as_ref();
    let testing = gentoo.and_then(|gentoo| gentoo.testing_packages.as_ref());
    let testing = testing.into_iter().flatten();
    let testing = testing.fold(String::from(HEADER), |mut lines, name| {
        let _ = writeln!(lines, "{} ~amd64", name.as_str());
        lines
    });
    let versions = "/etc/portage/package.accept_keywords/tuxsculpt";
    chroot.write(versions, "0644", testing)?;
    if resolved
        .config
        .distro
        .as_ref()
        .is_some_and(|distro| distro.mirrors.is_some())
    {
        let repo = "/etc/portage/binrepos.conf/gentoo.conf";
        chroot.write(repo, "0644", package_repo(resolved))?;
    }
    if resolved.init == Init::Openrc {
        // They need a session of elogind, which only desktops install. Without one, every sign-in
        // would show an error.
        let answer = if resolved.has("desktop") { "YES" } else { "NO" };
        let settings = format!("{HEADER}rc_autostart_user=\"{answer}\"\n");
        chroot.write("/etc/rc.conf.d/tuxsculpt.conf", "0644", settings)?;
    }
    let profile = resolved.gentoo_profile();
    chroot
        .run("eselect", ["profile", "set", &profile])
        .map(|_| ())
}

const HEADER: &str = "# Written by tuxsculpt.\n";

/// Returns Portage's main settings.
fn make_conf(resolved: &Resolved) -> String {
    let gentoo = resolved.config.gentoo.as_ref();
    let compiles_everything = compiles_everything(resolved);
    let chosen = gentoo.and_then(|gentoo| gentoo.jobs);
    let jobs = chosen.map_or_else(possible_jobs, |jobs| usize::from(jobs.get()));
    // Compiles modules such as NVIDIA's again after each update of the distro's kernel.
    let kernel = resolved
        .compiled_kernel()
        .is_none()
        .then_some("dist-kernel");
    let flags = gentoo.and_then(|gentoo| gentoo.use_flags.as_ref());
    let flags = flags
        .into_iter()
        .flatten()
        .map(crate::config::text::UseFlag::as_str);
    let flags: Vec<_> = kernel.into_iter().chain(flags).collect();
    let mut text = format!(
        "{HEADER}COMMON_FLAGS=\"{}\"\n\
         CFLAGS=\"${{COMMON_FLAGS}}\"\n\
         CXXFLAGS=\"${{COMMON_FLAGS}}\"\n\
         FCFLAGS=\"${{COMMON_FLAGS}}\"\n\
         FFLAGS=\"${{COMMON_FLAGS}}\"\n\
         LC_MESSAGES=C.UTF-8\n\
         USE=\"{}\"\n\
         MAKEOPTS=\"--jobs={jobs} --load-average={jobs}\"\n\
         GRUB_PLATFORMS=\"efi-64 pc\"\n",
        compiler_flags(resolved),
        flags.join(" "),
    );
    if compiles_everything {
        text.push_str("FEATURES=\"buildpkg\"\n");
    } else {
        text.push_str("FEATURES=\"buildpkg getbinpkg\"\n");
        // Most of the work is unpacking.
        let _ = writeln!(
            text,
            "EMERGE_DEFAULT_OPTS=\"--jobs=4 --load-average={jobs}\""
        );
    }
    if gentoo.is_some_and(|gentoo| gentoo.testing == Some(true)) {
        text.push_str("ACCEPT_KEYWORDS=\"~amd64\"\n");
    }
    let licenses = gentoo.and_then(|gentoo| gentoo.accept_licenses.as_ref());
    let licenses = licenses
        .into_iter()
        .flatten()
        .map(crate::config::text::LicenseName::as_str);
    let licenses: Vec<_> = licenses.collect();
    if !licenses.is_empty() {
        // Portage adds them to the ones that Gentoo accepts.
        let _ = writeln!(text, "ACCEPT_LICENSE=\"{}\"", licenses.join(" "));
    }
    if resolved
        .config
        .distro
        .as_ref()
        .is_some_and(|distro| distro.mirrors.is_some())
    {
        let _ = writeln!(text, "GENTOO_MIRRORS=\"{}\"", mirrors(resolved).join(" "));
    }
    text
}

/// Returns how many jobs compile at once on this computer. C++ can take 2 GiB each.
fn possible_jobs() -> usize {
    let threads = thread::available_parallelism().map_or(1, usize::from);
    let memory = linux::memory(Path::new("/"));
    let fitting = memory.map_or(threads, |memory| (jobs_in_memory(memory) / 2).max(1));
    threads.min(fitting)
}

/// Returns where ready-made packages come from, for the chosen mirrors.
fn package_repo(resolved: &Resolved) -> String {
    let kind = match (resolved.target.is_musl, resolved.is_hardened()) {
        (false, false) => "",
        (false, true) => "_hardened",
        (true, false) => "_musl",
        (true, true) => "_musl_hardened",
    };
    let mirrors = mirrors(resolved);
    let mut text = HEADER.to_owned();
    for (index, mirror) in mirrors.iter().enumerate() {
        let _ = write!(
            text,
            "\n[gentoo-{index}]\npriority = {}\n\
             sync-uri = {mirror}/releases/amd64/binpackages/23.0/x86-64{kind}\n\
             location = /var/cache/binhost/gentoo-{index}\n\
             verify-signature = true\n",
            mirrors.len() - index
        );
    }
    text
}

/// Returns the USE flags of single packages: what the config's choices need, and then its own.
fn package_flags(resolved: &Resolved) -> String {
    let has_systemd = resolved.init == Init::Systemd;
    let uses_grub = resolved.loader == Bootloader::Grub;
    let uses_systemd_boot = resolved.loader == Bootloader::SystemdBoot;
    let desktop = resolved.config.desktop.as_ref();
    let environments = desktop.and_then(|desktop| desktop.environments.as_ref());
    let has = |desktop| environments.is_some_and(|all| all.contains(&desktop));
    let is_encrypted = resolved.has("encryption.luks");
    let needed = [
        (uses_grub, "sys-kernel/installkernel dracut grub"),
        (
            uses_systemd_boot,
            "sys-kernel/installkernel dracut systemd systemd-boot",
        ),
        (
            !uses_grub && !uses_systemd_boot,
            "sys-kernel/installkernel dracut",
        ),
        (
            uses_systemd_boot && has_systemd,
            "sys-apps/systemd boot kernel-install",
        ),
        (
            uses_systemd_boot && !has_systemd,
            "sys-apps/systemd-utils boot kernel-install",
        ),
        (has_systemd && is_encrypted, "sys-apps/systemd cryptsetup"),
        (
            resolved.has("encryption.unlock.tpm2"),
            "sys-apps/systemd tpm",
        ),
        (
            resolved.has("encryption.unlock.fido2"),
            "sys-apps/systemd fido2",
        ),
        (resolved.has("disk.lvm"), "sys-fs/lvm2 lvm"),
        (has(DesktopEnvironment::Kde), "sys-libs/minizip-ng compat"),
        (
            resolved.has("shell.desktop_shell.waybar"),
            "gui-apps/waybar network niri pulseaudio tray wifi",
        ),
        // Its own config shows one, and an error without it.
        (has(DesktopEnvironment::Sway), "gui-wm/sway wallpapers"),
        // Gentoo's desktops turn it on, and PulseAudio refuses it. They still need PipeWire itself.
        (
            resolved.has("audio.server.pulseaudio"),
            "media-video/pipewire -pipewire-alsa -sound-server",
        ),
        (
            resolved.target.is_musl || resolved.is_hardened(),
            "net-wireless/wpa_supplicant dbus",
        ),
    ];
    let needed = needed
        .into_iter()
        .filter(|(is_needed, _)| *is_needed)
        .map(|(_, line)| format!("{line}\n"));
    let gentoo = resolved.config.gentoo.as_ref();
    let chosen = gentoo.and_then(|gentoo| gentoo.package_use.as_ref());
    let chosen = chosen.into_iter().flatten().map(|(name, flags)| {
        let flags: Vec<_> = flags
            .iter()
            .map(crate::config::text::UseFlag::as_str)
            .collect();
        format!("{} {}\n", name.as_str(), flags.join(" "))
    });
    [HEADER.to_owned()]
        .into_iter()
        .chain(needed)
        .chain(chosen)
        .collect()
}

/// Installs packages from Gentoo. What was compiled before a failure isn't compiled again.
pub(super) fn install_packages(chroot: Chroot, packages: &[String]) -> Result<(), Failure> {
    if packages.is_empty() {
        return Ok(());
    }
    replace_sound_server(chroot, packages)?;
    let names = packages.iter().map(String::as_str);
    let options = EMERGE_OPTIONS.into_iter().chain(["--noreplace", "--"]);
    chroot.run("emerge", options.chain(names)).map(|_| ())
}

/// Builds an installed `PipeWire` again when one of `packages` decides whether it plays sound. Portage
/// only looks at new flags of the packages that it's told to install, and the 2 sound servers have to
/// change places at once.
fn replace_sound_server(chroot: Chroot, packages: &[String]) -> Result<(), Failure> {
    let has = |package: &str| packages.iter().any(|name| name == package);
    if !has(PIPEWIRE) && !has(PULSEAUDIO) {
        return Ok(());
    }
    let find = [
        "/var/db/pkg",
        "-path",
        "*/media-video/pipewire-[0-9]*",
        "-prune",
    ];
    if chroot.run("find", find)?.trim().is_empty() {
        return Ok(());
    }
    let options = ["--oneshot", "--noreplace", "--changed-use", "--", PIPEWIRE];
    let options = EMERGE_OPTIONS.into_iter().chain(options);
    let options = options.chain(has(PULSEAUDIO).then_some(PULSEAUDIO));
    chroot.run("emerge", options).map(|_| ())
}

/// Gets the newest recipes, and installs the updates of every package. Old kernels stay, because one
/// of them may be running.
pub(super) fn update(chroot: Chroot) -> Result<(), Failure> {
    run_with_retries(chroot.runner, &Chroot::command("emerge-webrsync", []))?;
    update_world(chroot, &["--update", "--deep", "--changed-use"])
}

/// Returns every installed package with its version, the way Portage names a single one.
pub(super) fn installed(chroot: Chroot) -> Result<String, Failure> {
    let args = [
        "/var/db/pkg",
        "-mindepth",
        "2",
        "-maxdepth",
        "2",
        "-type",
        "d",
        "-printf",
        "=%P\\n",
    ];
    chroot.run("find", args)
}

/// Removes packages that nothing else needs, and what was only installed for them.
pub(super) fn remove_packages(chroot: Chroot, names: &[&str]) -> Result<(), Failure> {
    if names.is_empty() {
        return Ok(());
    }
    let list = ["--depclean", "--pretend", "--quiet", "--color=n"];
    let unneeded = chroot.run("emerge", list)?;
    let deselect = ["--deselect=y", "--ask=n", "--"];
    chroot.run("emerge", deselect.into_iter().chain(names.iter().copied()))?;
    // What nobody needed before isn't ours to remove.
    let kept = unneeded
        .lines()
        .filter_map(|line| line.split_once(": "))
        .filter(|(name, _)| name.contains('/') && !name.contains(' '))
        .flat_map(|(name, _)| ["--exclude", name]);
    let options = ["--depclean", "--ask=n", "--quiet", "--color=n"];
    let remove = Chroot::command("emerge", options.into_iter().chain(kept));
    chroot.runner.run(&remove.must_finish()).map(|_| ())
}

/// Sets the language, time zone, keyboard and clock.
pub(super) fn configure_locale(
    chroot: Chroot,
    resolved: &Resolved,
    locale: &Locale,
) -> Result<(), Failure> {
    let has_openrc = resolved.init == Init::Openrc;
    if let Some(language) = &locale.language {
        let (language, charset) = system::full_locale(language);
        if resolved.target.is_musl {
            install_packages(chroot, &["sys-apps/musl-locales".to_owned()])?;
        } else {
            chroot.write("/etc/locale.gen", "0644", format!("{language} {charset}\n"))?;
            // `arch-chroot` runs a program as the first process of its own, which gets those that
            // others leave behind. `locale-gen` counts them as its own and fails, so a shell is first.
            chroot.run("sh", ["-c", "locale-gen && true"])?;
        }
        let setting = format!("LANG={language}\n");
        chroot.write("/etc/locale.conf", "0644", setting.as_str())?;
        // Every login reads what Gentoo makes of this one.
        chroot.write("/etc/env.d/02locale", "0644", setting)?;
        chroot.run("env-update", [])?;
    }
    if let Some(timezone) = &locale.timezone {
        system::set_timezone(chroot, timezone)?;
        // The package with the time zones sets this one again after each update.
        chroot.write("/etc/timezone", "0644", format!("{timezone}\n"))?;
    }
    if let Some(keymap) = locale.console_keymap.as_ref().filter(|_| has_openrc) {
        let settings = format!("{HEADER}keymap=\"{keymap}\"\n");
        chroot.write("/etc/conf.d/keymaps", "0644", settings)?;
    }
    system::configure_keyboard(chroot, locale)?;
    if locale.ntp != Some(true) {
        return Ok(());
    }
    if has_openrc {
        install_packages(chroot, &["net-misc/chrony".to_owned()])?;
        return Openrc::enable_in(chroot, "default", &["chronyd"]);
    }
    chroot
        .run("systemctl", ["enable", "--", "systemd-timesyncd"])
        .map(|_| ())
}

/// Sets the computer's name and its DNS servers.
pub(super) fn configure_network(
    chroot: Chroot,
    init: Init,
    network: &Network,
) -> Result<(), Failure> {
    if let Some(hostname) = &network.hostname {
        system::write_hosts(chroot, hostname.as_str())?;
    }
    system::configure_network(chroot, init, network)?;
    if network.manager.is_some() {
        return Ok(());
    }
    let servers = network.dns.iter().flatten();
    let servers = servers.fold(String::new(), |mut lines, server| {
        let _ = writeln!(lines, "nameserver {}", server.as_str());
        lines
    });
    if servers.is_empty() {
        return Ok(());
    }
    // The DHCP client puts these before the router's.
    chroot.write("/etc/resolv.conf.head", "0644", servers)
}

/// Builds the initramfs of each kernel again, with every setting in place.
pub(in crate::exec) fn initramfs(chroot: Chroot) -> Result<(), Failure> {
    for version in boot::fedora_kernels(chroot)? {
        let file = format!("/boot/initramfs-{version}.img");
        chroot.run("dracut", ["--force", &file, &version])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    const LIST: &str = "# Latest as of Wed, 30 Dec 2026 20:00:01 +0000\n\
                        20261227T170109Z/stage3-amd64-openrc-20261227T170109Z.tar.xz 279077944\n";

    fn gentoo(changes: &Value) -> Resolved {
        let mut config = json!({ "distro": { "name": "gentoo" } });
        json_patch::merge(&mut config, changes);
        resolved(&config)
    }

    /// Returns the list of Gentoo's newest base systems, with the one for `config`.
    fn list(config: &Resolved) -> String {
        LIST.replace("openrc", &variant(config))
    }

    fn booted(changes: &Value) -> Recorder {
        let list = list(&gentoo(changes));
        let runner = Recorder::default().answer("--output - --verify", &list);
        let chroot = Chroot { runner: &runner };
        bootstrap(
            chroot,
            &gentoo(changes),
            "fstab line\n",
            "",
            "",
            "root=UUID=1111 rw",
        )
        .unwrap();
        runner
    }

    fn configured(changes: &Value) -> Recorder {
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &gentoo(changes)).unwrap();
        runner
    }

    fn position(runner: &Recorder, part: &str) -> usize {
        let lines = runner.lines();
        let found = lines.iter().position(|line| line.contains(part));
        found.unwrap_or_else(|| panic!("no {part} in {lines:#?}"))
    }

    #[test]
    fn the_base_system_is_only_unpacked_after_its_signature_was_checked() {
        let runner = booted(&json!({}));
        let key = runner.find("--import");
        assert!(key.has_input("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
        let base = "https://distfiles.gentoo.org/releases/amd64/autobuilds";
        runner.find(&format!("{base}/latest-stage3-amd64-openrc.txt"));
        let archive = "20261227T170109Z/stage3-amd64-openrc-20261227T170109Z.tar.xz";
        runner.find(&format!("{base}/{archive}.asc"));
        assert!(position(&runner, "stage3.tar.xz.asc /run") < position(&runner, "tar --extract"));
        let unpack = runner.find("tar --extract").to_string();
        for option in ["--xattrs-include=*.*", "--numeric-owner"] {
            assert!(unpack.contains(option), "{unpack}");
        }
        assert!(runner.find("/etc/fstab").has_input("fstab line\n"));
        runner.find("passwd --lock root");
    }

    #[test]
    fn a_wrong_signature_stops_before_anything_is_unpacked() {
        for step in ["--output - --verify", "stage3.tar.xz.asc /run"] {
            let runner = Recorder::default()
                .fail(step)
                .answer("--output - --verify", LIST);
            let chroot = Chroot { runner: &runner };
            let result = bootstrap(chroot, &gentoo(&json!({})), "", "", "", "");
            let Err(Failure::Problem(problem)) = result else {
                panic!("{step} was ignored");
            };
            assert_eq!(problem.code, "wrong_signature");
            assert!(!runner.lines().concat().contains("tar --extract"));
        }
    }

    #[test]
    fn a_list_without_a_base_system_is_a_failure() {
        for list in [
            "",
            "../../evil/stage3-amd64-openrc-1.tar.xz 5\n",
            "x/other.tar.xz 5\n",
        ] {
            let runner = Recorder::default().answer("--output - --verify", list);
            let chroot = Chroot { runner: &runner };
            let result = bootstrap(chroot, &gentoo(&json!({})), "", "", "", "");
            assert!(result.is_err(), "{list}");
        }
    }

    #[test]
    fn each_choice_has_its_own_base_system_and_profile() {
        for (changes, stage, profile) in [
            (json!({}), "openrc", "23.0"),
            (json!({ "init": "systemd" }), "systemd", "23.0/systemd"),
            (
                json!({ "gentoo": { "hardened": true } }),
                "hardened-openrc",
                "23.0/hardened",
            ),
            (
                json!({ "init": "systemd", "gentoo": { "hardened": true } }),
                "hardened-systemd",
                "23.0/hardened/systemd",
            ),
            (
                json!({ "system_libs": { "libc": "musl" } }),
                "musl-openrc",
                "23.0/musl",
            ),
            (
                json!({ "system_libs": { "libc": "musl" }, "gentoo": { "hardened": true } }),
                "musl-hardened-openrc",
                "23.0/musl/hardened",
            ),
            (
                json!({ "desktop": { "environments": ["kde"] } }),
                "openrc",
                "23.0/desktop/plasma",
            ),
            (
                json!({ "init": "systemd", "desktop": { "environments": ["sway", "gnome"] } }),
                "systemd",
                "23.0/desktop/gnome/systemd",
            ),
            (
                json!({ "desktop": { "environments": ["sway"] } }),
                "openrc",
                "23.0/desktop",
            ),
        ] {
            assert_eq!(variant(&gentoo(&changes)), stage);
            let set = configured(&changes).find("eselect profile set").to_string();
            assert!(
                set.ends_with(&format!("default/linux/amd64/{profile}")),
                "{set}"
            );
        }
    }

    #[test]
    fn the_config_decides_how_packages_are_made() {
        let runner = configured(&json!({ "gentoo": {
            "packages": "compile",
            "testing": true,
            "testing_packages": ["app-editors/neovim"],
            "use": ["wayland", "-X"],
            "package_use": { "media-video/mpv": ["pipewire", "-cuda"] },
            "cflags": "-O2 -march=native",
            "jobs": 3,
            "accept_licenses": ["linux-fw-redistributable"],
        } }));
        let settings = runner.find("/etc/portage/make.conf");
        for line in [
            "COMMON_FLAGS=\"-O2 -march=native\"\n",
            "USE=\"dist-kernel wayland -X\"\n",
            "MAKEOPTS=\"--jobs=3 --load-average=3\"\n",
            "ACCEPT_KEYWORDS=\"~amd64\"\n",
            "ACCEPT_LICENSE=\"linux-fw-redistributable\"\n",
            "FEATURES=\"buildpkg\"\n",
        ] {
            assert!(settings.has_input(line), "{line}");
        }
        let flags = runner.find("/etc/portage/package.use/tuxsculpt");
        assert!(flags.has_input("media-video/mpv pipewire -cuda\n"));
        let testing = runner.find("/etc/portage/package.accept_keywords/tuxsculpt");
        assert!(testing.has_input("app-editors/neovim ~amd64\n"));
    }

    #[test]
    fn ready_made_packages_are_the_default() {
        let settings = configured(&json!({})).find("/etc/portage/make.conf");
        assert!(settings.has_input("FEATURES=\"buildpkg getbinpkg\"\n"));
        assert!(settings.has_input("COMMON_FLAGS=\"-O2 -pipe\"\n"));
        assert!(!settings.has_input("ACCEPT_KEYWORDS"));
    }

    #[test]
    fn services_of_users_only_start_where_something_opens_their_session() {
        let desktop = json!({ "environments": ["sway"] });
        for (changes, answer) in [
            (json!({}), Some("NO")),
            (json!({ "desktop": desktop }), Some("YES")),
            (json!({ "init": "systemd" }), None),
        ] {
            let runner = configured(&changes);
            let settings = "/etc/rc.conf.d/tuxsculpt.conf";
            let Some(answer) = answer else {
                assert!(!runner.lines().concat().contains(settings));
                continue;
            };
            let line = format!("rc_autostart_user=\"{answer}\"\n");
            assert!(runner.find(settings).has_input(&line), "{changes}");
        }
    }

    #[test]
    fn the_settings_are_there_before_the_first_package() {
        let runner = configured(&json!({}));
        let update = position(&runner, "@world");
        assert!(position(&runner, "/etc/portage/make.conf") < update);
        assert!(position(&runner, "eselect profile set") < update);
    }

    #[test]
    fn a_desktop_gets_a_tool_that_a_recipe_forgets() {
        let desktop = json!({ "desktop": { "environments": ["sway"] } });
        for changes in [
            desktop.clone(),
            json!({ "desktop": desktop["desktop"], "gentoo": { "packages": "compile" } }),
        ] {
            let runner = configured(&changes);
            let tool = position(&runner, "--oneshot --noreplace -- dev-util/glib-utils");
            assert!(position(&runner, "eselect profile set") < tool);
        }
        let server = configured(&json!({}));
        assert!(!server.lines().concat().contains("glib-utils"));
    }

    #[test]
    fn desktops_get_the_flags_that_they_need() {
        for (environment, line) in [
            ("sway", "gui-wm/sway wallpapers\n"),
            ("kde", "sys-libs/minizip-ng compat\n"),
        ] {
            let has_line = |environment: &str| {
                let changes = json!({ "desktop": { "environments": [environment] } });
                let flags = "/etc/portage/package.use/tuxsculpt";
                configured(&changes).find(flags).has_input(line)
            };
            assert!(has_line(environment), "{environment}");
            assert!(!has_line("xfce"), "{environment}");
        }
    }

    #[test]
    fn pipewire_leaves_sound_to_pulseaudio() {
        // Desktops need PipeWire for sharing the screen, whatever plays sound.
        let is_silent = |server: &str| {
            let changes = json!({ "audio": { "server": server } });
            configured(&changes)
                .find("/etc/portage/package.use/tuxsculpt")
                .has_input("media-video/pipewire -pipewire-alsa -sound-server\n")
        };
        assert!(is_silent("pulseaudio"));
        assert!(!is_silent("pipewire"));
    }

    #[test]
    fn another_sound_server_builds_pipewire_again_when_it_is_there() {
        let installed = "/var/db/pkg/media-video/pipewire-1.6.12\n";
        let rebuilt = |found: &str, package: &str| {
            let runner = Recorder::default().answer("find /var/db/pkg", found);
            let chroot = Chroot { runner: &runner };
            install_packages(chroot, &[package.to_owned()]).unwrap();
            let lines = runner.lines();
            let line = lines.iter().find(|line| line.contains("--changed-use"));
            line.map(|line| line.rsplit(" -- ").next().unwrap().to_owned())
        };
        // Both at once, because each refuses the other as it was.
        let both = "media-video/pipewire media-sound/pulseaudio-daemon";
        let names = rebuilt(installed, "media-sound/pulseaudio-daemon").unwrap();
        assert!(names.starts_with(both), "{names}");
        let names = rebuilt(installed, "media-video/pipewire").unwrap();
        assert!(!names.contains("pulseaudio"), "{names}");
        assert_eq!(rebuilt("", "media-sound/pulseaudio-daemon"), None);
        assert_eq!(rebuilt(installed, "app-editors/neovim"), None);
    }

    #[test]
    fn the_bar_can_show_what_its_settings_name() {
        let has_flags = |bar: &str| {
            let changes = json!({
                "desktop": { "environments": ["sway"] },
                "shell": { "desktop_shell": bar },
            });
            configured(&changes)
                .find("/etc/portage/package.use/tuxsculpt")
                .has_input("gui-apps/waybar network niri pulseaudio tray wifi\n")
        };
        assert!(has_flags("waybar"));
        assert!(!has_flags("none"));
    }

    #[test]
    fn kernels_are_added_to_the_menu_of_the_chosen_bootloader() {
        let flags =
            |changes: Value| configured(&changes).find("/etc/portage/package.use/tuxsculpt");
        let grub = flags(json!({}));
        assert!(grub.has_input("sys-kernel/installkernel dracut grub\n"));
        let systemd = flags(json!({ "init": "systemd", "boot": { "loader": "systemd-boot" } }));
        assert!(systemd.has_input("sys-kernel/installkernel dracut systemd systemd-boot\n"));
        assert!(systemd.has_input("sys-apps/systemd boot kernel-install\n"));
    }

    #[test]
    fn the_kernel_s_options_are_there_before_its_package() {
        // Its installer refuses to add a kernel to systemd-boot's menu in a chroot without them.
        let systemd = json!({ "init": "systemd", "boot": { "loader": "systemd-boot" } });
        let options = booted(&systemd).find("/etc/kernel/cmdline");
        assert!(options.has_input("root=UUID=1111 rw\n"));
    }

    #[test]
    fn the_initramfs_is_for_any_computer() {
        // Its builder would look at the computer that installs, and refuses to in a chroot.
        let runner = booted(&json!({}));
        assert!(
            runner
                .find("/etc/dracut.conf.d/10-tuxsculpt.conf")
                .has_input("hostonly=\"no\"\n")
        );
    }

    #[test]
    fn encrypted_data_is_unlocked_the_way_the_init_system_does_it() {
        let unlock = |init: &str| {
            let config = gentoo(&json!({ "init": init, "encryption": { "luks": true } }));
            let runner = Recorder::default().answer("--output - --verify", &list(&config));
            let chroot = Chroot { runner: &runner };
            bootstrap(chroot, &config, "", "swap line\n", "swap=swap\n", "").unwrap();
            runner
        };
        let openrc = unlock("openrc");
        assert!(openrc.find("/etc/conf.d/dmcrypt").has_input("swap=swap\n"));
        // The service comes with the package.
        assert!(
            position(&openrc, "sys-fs/cryptsetup")
                < position(&openrc, "rc-update add dmcrypt boot")
        );
        assert!(!openrc.lines().concat().contains("/etc/crypttab"));
        let systemd = unlock("systemd");
        assert!(systemd.find("/etc/crypttab").has_input("swap line\n"));
        assert!(!systemd.lines().concat().contains("rc-update"));
    }

    #[test]
    fn systemd_connects_without_a_network_manager_in_the_config() {
        let resolved = gentoo(&json!({ "init": "systemd" }));
        let runner = Recorder::default();
        let network = resolved.config.network.unwrap();
        configure_network(Chroot { runner: &runner }, resolved.init, &network).unwrap();
        assert!(runner.find("20-wired.network").has_input("DHCP=yes"));
        runner.find("systemctl enable -- systemd-resolved");
    }

    #[test]
    fn people_can_sign_in_on_a_serial_port() {
        let runner = booted(&json!({ "boot": { "kernel_parameters": ["console=ttyS0,115200"] } }));
        // sysvinit ignores a line whose name is longer than 4 characters.
        runner.find("$a S0:12345:respawn:/sbin/agetty --keep-baud 115200,9600 ttyS0 vt100");
    }

    #[test]
    fn packages_are_installed_without_asking() {
        let runner = Recorder::default();
        let names = ["app-editors/nano".to_owned()];
        install_packages(Chroot { runner: &runner }, &names).unwrap();
        let line = runner.find("emerge").to_string();
        for part in [
            // What was compiled before an interruption isn't compiled again.
            "--usepkg",
            "--noreplace",
            // A package may need a USE flag of another one.
            "--autounmask-continue=y",
            // These are the user's to accept.
            "--autounmask-license=n",
            "--autounmask-keep-keywords=y",
            "--autounmask-keep-masks=y",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert!(line.ends_with("app-editors/nano"), "{line}");
    }

    #[test]
    fn no_packages_need_no_command() {
        let runner = Recorder::default();
        install_packages(Chroot { runner: &runner }, &[]).unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn an_update_starts_with_newer_recipes_and_keeps_old_kernels() {
        let runner = Recorder::default();
        update(Chroot { runner: &runner }).unwrap();
        assert!(position(&runner, "emerge-webrsync") < position(&runner, "@world"));
        // The running kernel's modules would be gone.
        assert!(!runner.lines().concat().contains("--depclean"));
    }

    #[test]
    fn everything_is_only_compiled_again_with_other_options() {
        let config = gentoo(&json!({ "gentoo": { "packages": "compile" } }));
        let run = |runner: Recorder| {
            configure(Chroot { runner: &runner }, &config).unwrap();
            runner
        };
        let first = run(Recorder::default());
        // Only once it's done, so that a stopped one continues.
        let done = "/dev/stdin /var/lib/tuxsculpt/compiled";
        assert!(position(&first, "--emptytree") < position(&first, done));
        assert!(first.find(done).has_input("-O2 -pipe\n"));
        let again = run(Recorder::default().answer("-exec cat", "-O2 -pipe\n"));
        assert!(!again.lines().concat().contains("--emptytree"));
        let other = run(Recorder::default().answer("-exec cat", "-O3\n"));
        other.find("--emptytree");
    }

    #[test]
    fn packages_compiled_with_other_options_are_not_used_again() {
        let config = gentoo(&json!({ "gentoo": { "packages": "compile" } }));
        let run = |runner: Recorder| {
            configure(Chroot { runner: &runner }, &config).unwrap();
            runner
        };
        let forget = "rm --recursive --force -- /var/cache/binpkgs";
        let other = run(Recorder::default().answer("-exec cat", "-O3\n"));
        assert!(position(&other, forget) < position(&other, "--emptytree"));
        // What a stopped try compiled has the same options.
        let stopped = "find /var/lib/tuxsculpt/compiling";
        let continued = run(Recorder::default().answer(stopped, "-O2 -pipe\n"));
        continued.find("--emptytree");
        assert!(!continued.lines().concat().contains(forget));
    }

    #[test]
    fn chosen_mirrors_are_used_for_everything() {
        let changes = json!({
            "distro": { "mirrors": ["https://mirror.example/gentoo/"] },
            "gentoo": { "hardened": true },
        });
        let runner = booted(&changes);
        runner.find("https://mirror.example/gentoo/releases/amd64/autobuilds/latest-stage3");
        assert!(!runner.lines().concat().contains(DEFAULT_MIRROR));
        let settings = runner.find("/etc/portage/make.conf");
        assert!(settings.has_input("GENTOO_MIRRORS=\"https://mirror.example/gentoo\"\n"));
        let packages = runner.find("/etc/portage/binrepos.conf/gentoo.conf");
        assert!(packages.has_input(
            "sync-uri = https://mirror.example/gentoo/releases/amd64/binpackages/23.0/x86-64_hardened\n"
        ));
        assert!(packages.has_input("verify-signature = true\n"));
    }

    #[test]
    fn removing_a_package_leaves_what_was_unneeded_before() {
        let runner = Recorder::default().answer(
            "--pretend",
            "dev-libs/old: 1.2 none none \n\nAll selected packages: =dev-libs/old-1.2\nPackages installed:   317\n",
        );
        remove_packages(Chroot { runner: &runner }, &["app-shells/zsh"]).unwrap();
        runner.find("emerge --deselect=y --ask=n -- app-shells/zsh");
        let clean = runner.lines();
        let clean = clean
            .iter()
            .rfind(|line| line.contains("--depclean"))
            .unwrap();
        assert!(clean.contains("--exclude dev-libs/old"), "{clean}");
        assert!(!clean.contains("Packages"), "{clean}");
    }

    #[test]
    fn the_language_and_keyboard_are_set_for_each_init_system() {
        let locale = json!({ "locale": {
            "language": "pt_PT.UTF-8", "timezone": "Europe/Lisbon",
            "console_keymap": "pt-latin1", "keyboard_layouts": ["pt"], "ntp": true,
        } });
        let run = |changes: &Value| {
            let mut config = locale.clone();
            json_patch::merge(&mut config, changes);
            let config = gentoo(&config);
            let runner = Recorder::default();
            let chroot = Chroot { runner: &runner };
            configure_locale(chroot, &config, config.config.locale.as_ref().unwrap()).unwrap();
            runner
        };
        let openrc = run(&json!({}));
        assert!(
            openrc
                .find("/etc/locale.gen")
                .has_input("pt_PT.UTF-8 UTF-8\n")
        );
        assert!(position(&openrc, "/etc/env.d/02locale") < position(&openrc, "env-update"));
        assert!(
            openrc
                .find("/etc/conf.d/keymaps")
                .has_input("keymap=\"pt-latin1\"\n")
        );
        // As the first process, it would count the ones that others leave behind.
        openrc.find("sh -c \"locale-gen && true\"");
        openrc.find("net-misc/chrony");
        openrc.find("rc-update add chronyd default");
        let systemd = run(&json!({ "init": "systemd" }));
        assert!(
            systemd
                .find("/etc/locale.conf")
                .has_input("LANG=pt_PT.UTF-8\n")
        );
        systemd.find("systemctl enable -- systemd-timesyncd");
        let musl = run(&json!({ "system_libs": { "libc": "musl" } }));
        musl.find("sys-apps/musl-locales");
        assert!(!musl.lines().concat().contains("locale-gen"));
    }

    #[test]
    fn every_kernel_gets_an_initramfs() {
        let runner = Recorder::default().answer("find", "/usr/lib/modules/6.18.71-gentoo\n");
        initramfs(Chroot { runner: &runner }).unwrap();
        runner.find("dracut --force /boot/initramfs-6.18.71-gentoo.img 6.18.71-gentoo");
        let runner = Recorder::default();
        assert!(initramfs(Chroot { runner: &runner }).is_err());
    }
}
