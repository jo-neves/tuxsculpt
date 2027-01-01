//! Debian and Ubuntu.

use std::{fs, path::Path};

use crate::{
    catalog::{Availability, Catalog, Source},
    config::{
        hardware::{Network, NetworkManager},
        system::{DistroName, Init, Locale},
        text::HttpsUrl,
    },
    diagnostic::Diagnostic,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        target::{
            chroot::Chroot,
            init::{self, Runit, enable_systemd_only},
            system,
        },
    },
    resolve::Resolved,
};

/// Stops packages from starting their services while they're installed.
const SERVICE_POLICY: &str = "/usr/sbin/policy-rc.d";
/// Packages turn on their runit services through `runit-helper`, which skips that when it's refused.
/// It only starts them when runit is running, which it isn't here.
const SERVICE_POLICY_SCRIPT: &str = r#"#!/bin/sh
case "$(tr '\0' ' ' < /proc/$PPID/cmdline)" in
*runit-helper*) exit 0 ;;
esac
exit 101
"#;
/// Keep settings files that were changed when a package has a new version of them. Otherwise dpkg asks,
/// also without a terminal, and fails now and each time it's tried again.
const KEEP_SETTINGS: [&str; 2] = ["--force-confdef", "--force-confold"];
/// The same for apt, which passes them on to dpkg.
const APT_KEEP_SETTINGS: [&str; 4] = [
    "--option",
    "Dpkg::Options::=--force-confdef",
    "--option",
    "Dpkg::Options::=--force-confold",
];
/// What the next steps need, besides what debootstrap installs.
const BASE_PACKAGES: [&str; 4] = [
    "ca-certificates",
    "console-setup",
    "initramfs-tools",
    "locales",
];
/// What a system with systemd needs too.
const SYSTEMD_PACKAGES: [&str; 2] = [
    "systemd-timesyncd",
    // Debian's debootstrap leaves it out, and without it nobody who signs in gets a session.
    "libpam-systemd",
];
/// What a system with another init needs too.
const OTHER_INIT_PACKAGES: [&str; 14] = [
    // Gives everybody who signs in a session.
    "libpam-elogind",
    // The init scripts that packages such as NetworkManager and nftables no longer have.
    "orphan-sysvinit-scripts",
    // systemd writes the log, runs regular tasks and handles devices by itself.
    "cron",
    "logrotate",
    "rsyslog",
    "udev",
    // The parts of debootstrap's standard variant that people expect.
    "ifupdown",
    "iproute2",
    "iputils-ping",
    "kmod",
    "less",
    "nano",
    "procps",
    "tzdata",
];
/// Keeps apt from replacing the init system. Many packages need either systemd or a smaller
/// package, and apt prefers systemd, now and in every later update.
const INIT_PIN_FILE: &str = "/etc/apt/preferences.d/tuxsculpt-init";
const INIT_PIN: &str = "# Written by tuxsculpt. Without it, apt replaces this system's init with systemd.\nPackage: systemd systemd-sysv\nPin: release *\nPin-Priority: -1\n";
/// Where D-Bus keeps the machine ID, which it creates when it starts without one.
const DBUS_MACHINE_ID: &str = "/var/lib/dbus/machine-id";
/// Creates the SSH keys that are missing, before SSH starts.
const SSH_KEYS_SCRIPT: &str = "#!/bin/sh
# Written by tuxsculpt.
### BEGIN INIT INFO
# Provides:          tuxsculpt-ssh-keys
# Required-Start:    $local_fs $remote_fs
# Required-Stop:
# Default-Start:     S
# Default-Stop:
# Short-Description: Create missing SSH keys
### END INIT INFO
case \"$1\" in
start) ssh-keygen -A ;;
esac
";
/// The same for systemd. The unit in their packages only runs when `/etc/machine-id` is missing, not
/// when it's empty, and Debian 12 and Ubuntu 24.04 have none.
const SSH_KEYS_UNIT: &str = "# Written by tuxsculpt.
[Unit]
Description=Create missing SSH keys
After=sshd-keygen.service
Before=ssh.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/bin/ssh-keygen -A

[Install]
WantedBy=ssh.service
";
/// A list of languages that Ubuntu's `locale-gen` builds. Debian's only reads `/etc/locale.gen`.
const UBUNTU_LOCALES: &str = "/var/lib/locales/supported.d/tuxsculpt";
/// `NetworkManager`'s list of devices to leave to other tools. Ubuntu's leaves out wired ones.
const UBUNTU_UNMANAGED: &str = "/etc/NetworkManager/conf.d/10-globally-managed-devices.conf";

/// Where a distro's packages come from.
struct Archive {
    mirror: &'static str,
    security: &'static str,
    keyring: &'static str,
    components: &'static str,
}

const DEBIAN: Archive = Archive {
    mirror: "https://deb.debian.org/debian",
    security: "https://security.debian.org/debian-security",
    keyring: "/usr/share/keyrings/debian-archive-keyring.gpg",
    components: "main",
};
/// Ubuntu's servers don't all support HTTPS. Packages are signed either way.
const UBUNTU: Archive = Archive {
    mirror: "http://archive.ubuntu.com/ubuntu",
    security: "http://security.ubuntu.com/ubuntu",
    keyring: "/usr/share/keyrings/ubuntu-archive-keyring.gpg",
    components: "main restricted universe multiverse",
};

/// Where Ubuntu moves the packages of a release some time after its end.
const OLD_RELEASES: &str = "https://old-releases.ubuntu.com/ubuntu";
/// Ubuntu's own repos.
const UBUNTU_SOURCES: &str = "/etc/apt/sources.list.d/ubuntu.sources";

/// Installs the smallest bootable system, and the files that the next steps need.
pub(in crate::exec::target) fn bootstrap(
    chroot: Chroot,
    resolved: &Resolved,
    fstab: &str,
    crypttab: &str,
) -> Result<(), Failure> {
    let distro = resolved.target.distro;
    let archive = archive(distro);
    let codename = codename(resolved)?;
    let mirrors = mirrors(resolved);
    let mirror = mirrors.first().copied().unwrap_or(archive.mirror);
    let keyring = format!("--keyring={}", archive.keyring);
    let has_systemd = resolved.init == Init::Systemd;
    // The standard variant always has systemd.
    let variant = (!has_systemd).then_some("--variant=minbase");
    let args = ["--arch=amd64", &keyring]
        .into_iter()
        .chain(variant)
        .chain([codename, TARGET, mirror]);
    run_with_retries(chroot.runner, &Cmd::new("debootstrap", args))?;

    write_sources(chroot, resolved)?;
    // Written by debootstrap, and would list the same packages twice.
    chroot.run("rm", ["--force", "--", "/etc/apt/sources.list"])?;
    // Copied by debootstrap from the live system, whose name this computer would keep. The
    // configured name is written later, and without one the distro's own applies.
    chroot.run("rm", ["--force", "--", "/etc/hostname"])?;

    // Administrators use sudo or doas.
    chroot.run("passwd", ["--lock", "root"])?;
    chroot.write("/etc/fstab", "0644", fstab)?;
    let mut packages: Vec<String> = BASE_PACKAGES.map(str::to_owned).to_vec();
    if has_systemd {
        packages.extend(SYSTEMD_PACKAGES.map(str::to_owned));
    } else {
        chroot.write(INIT_PIN_FILE, "0644", INIT_PIN)?;
        packages.extend(init_packages(resolved));
        packages.extend(OTHER_INIT_PACKAGES.map(str::to_owned));
    }
    // The kernel package builds the initramfs, which needs these first.
    if !crypttab.is_empty() {
        chroot.write("/etc/crypttab", "0600", crypttab)?;
        packages.push("cryptsetup-initramfs".to_owned());
        if !has_systemd {
            // Its init scripts unlock everything that the initramfs doesn't, such as swap.
            packages.push("cryptsetup".to_owned());
        }
    }
    install_packages(chroot, &packages)?;
    if has_systemd {
        return Ok(());
    }
    // Only systemd creates this file. D-Bus creates its own at the first start if it's missing.
    chroot.run(
        "ln",
        [
            "--symbolic",
            "--force",
            "--",
            DBUS_MACHINE_ID,
            "/etc/machine-id",
        ],
    )?;
    add_serial_consoles(chroot, resolved)
}

/// Makes each copy of a Debian or Ubuntu image create its own machine ID and SSH keys when it first
/// starts.
pub(in crate::exec::target) fn renew_identity_at_start(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    let has_systemd = resolved.init == Init::Systemd;
    if has_systemd {
        // systemd fills it in.
        chroot.write("/etc/machine-id", "0444", "")?;
    } else {
        chroot.run("rm", ["--force", "--", DBUS_MACHINE_ID])?;
    }
    if !resolved.has("security.ssh.enable") {
        return Ok(());
    }
    if has_systemd {
        let unit = "/etc/systemd/system/tuxsculpt-ssh-keys.service";
        chroot.write(unit, "0644", SSH_KEYS_UNIT)?;
        return enable_systemd_only(chroot, resolved.init, &["tuxsculpt-ssh-keys"]);
    }
    chroot.write("/etc/init.d/tuxsculpt-ssh-keys", "0755", SSH_KEYS_SCRIPT)?;
    chroot
        .run("update-rc.d", ["tuxsculpt-ssh-keys", "defaults"])
        .map(|_| ())
}

/// Returns the names of the packages that every system gets first.
pub(in crate::exec::target) fn base_packages(init: Init) -> Vec<&'static str> {
    let others = if init == Init::Systemd {
        &SYSTEMD_PACKAGES[..]
    } else {
        &OTHER_INIT_PACKAGES
    };
    [&BASE_PACKAGES, others].concat()
}

/// Returns the packages of the chosen init system.
fn init_packages(resolved: &Resolved) -> Vec<String> {
    let key = match resolved.init {
        Init::Openrc => "init.openrc",
        Init::Runit => "init.runit",
        Init::Systemd | Init::S6 | Init::Dinit => return Vec::new(),
    };
    let availability = Catalog::get()
        .entry(key)
        .map(|entry| entry.availability(&resolved.target));
    let Some(Availability::Available(sources)) = availability else {
        return Vec::new();
    };
    let package = |source| match source {
        Source::Package(name) => Some(name),
        _ => None,
    };
    sources.into_iter().filter_map(package).collect()
}

/// Lets people sign in on the serial ports that the kernel writes to, as systemd does by itself.
fn add_serial_consoles(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let is_runit = resolved.init == Init::Runit;
    for (index, port) in system::serial_ports(resolved).enumerate() {
        let getty = format!("/sbin/getty --keep-baud 115200,57600,38400,9600 {port} vt100");
        if !is_runit {
            let id = system::sysvinit_id(port);
            system::set_inittab_line(chroot, id, &format!("{id}:2345:respawn:{getty}"))?;
            continue;
        }
        if index == 0 {
            // It only uses the kernel's last console, which may be a screen or one of these ports.
            Runit::remove(chroot, "getty-ttyS0")?;
        }
        let folder = format!("/etc/sv/tuxsculpt-getty-{port}");
        // A console needs a session of its own.
        let script = format!("#!/bin/sh\n# Written by tuxsculpt.\nexec chpst -P {getty}\n");
        chroot.write(&format!("{folder}/run"), "0755", script)?;
        Runit::add(chroot, &folder)?;
    }
    Ok(())
}

/// Returns where the distro's packages come from.
fn archive(distro: DistroName) -> &'static Archive {
    if distro == DistroName::Ubuntu {
        &UBUNTU
    } else {
        &DEBIAN
    }
}

/// Returns the server that packages come from when the config names none.
pub(in crate::exec) fn default_mirror(distro: DistroName) -> &'static str {
    archive(distro).mirror
}

/// Returns the name that the repos use for the release.
fn codename(resolved: &Resolved) -> Result<&'static str, Failure> {
    codename_of(resolved.target.distro, &resolved.target.release)
}

fn codename_of(distro: DistroName, release: &str) -> Result<&'static str, Failure> {
    Catalog::get()
        .releases(distro)
        .and_then(|releases| releases.codenames.get(release))
        .map(String::as_str)
        .ok_or_else(|| {
            Failure::in_config(
                "unknown_release",
                format!("{distro} {release} can't be installed."),
            )
        })
}

/// Returns the mirrors that the config chose, in its order.
fn mirrors(resolved: &Resolved) -> Vec<&str> {
    let distro = resolved.config.distro.as_ref();
    let mirrors = distro.and_then(|distro| distro.mirrors.as_ref());
    mirrors
        .into_iter()
        .flatten()
        .map(HttpsUrl::as_str)
        .collect()
}

/// Returns the mirrors that the config chose, or the distro's own, as apt's `URIs`.
fn uris(resolved: &Resolved) -> String {
    let mirrors = mirrors(resolved);
    if mirrors.is_empty() {
        archive(resolved.target.distro).mirror.to_owned()
    } else {
        mirrors.join(" ")
    }
}

/// Returns the repos of a release with `components`, in apt's format.
fn sources(resolved: &Resolved, codename: &str, components: &str) -> String {
    let archive = archive(resolved.target.distro);
    let servers = [&uris(resolved), archive.security];
    stanzas(archive.keyring, servers, codename, components)
}

/// Returns a release's repos on the servers for packages and for security updates, in apt's format.
fn stanzas(
    keyring: &str,
    [mirror, security_mirror]: [&str; 2],
    codename: &str,
    components: &str,
) -> String {
    let stanza = |uris: &str, suites: &str| {
        format!(
            "Types: deb\nURIs: {uris}\nSuites: {suites}\nComponents: {components}\nSigned-By: {keyring}\n"
        )
    };
    let updates = format!("{codename} {codename}-updates");
    let security = format!("{codename}-security");
    format!(
        "# Written by tuxsculpt.\n{}\n{}",
        stanza(mirror, &updates),
        stanza(security_mirror, &security)
    )
}

/// Returns the address that's there once Ubuntu moved `release`. `None` for an unknown one.
pub(in crate::exec) fn old_release_index(release: &str) -> Option<String> {
    let codename = codename_of(DistroName::Ubuntu, release).ok()?;
    Some(format!("{OLD_RELEASES}/dists/{codename}/InRelease"))
}

/// Points Ubuntu's own repos at where it moved `release`.
pub(in crate::exec) fn use_old_releases(chroot: Chroot, release: &str) -> Result<(), Failure> {
    let codename = codename_of(DistroName::Ubuntu, release)?;
    let servers = [OLD_RELEASES; 2];
    let sources = stanzas(UBUNTU.keyring, servers, codename, UBUNTU.components);
    chroot.write(UBUNTU_SOURCES, "0644", sources)
}

/// Refuses to update Ubuntu's moved `release` from the mirrors that someone chose, unless the repos of
/// the system in `root` were already changed. Nothing says whether those mirrors still have it.
pub(in crate::exec) fn mirrors_problem(root: &Path, release: &str) -> Option<Diagnostic> {
    let sources = fs::read_to_string(root.join(UBUNTU_SOURCES.trim_start_matches('/')));
    if sources.is_ok_and(|sources| sources.contains(OLD_RELEASES)) {
        return None;
    }
    let message = format!(
        "Ubuntu moved the packages of {release} to its server for old releases, and the mirrors in the config may not have them anymore."
    );
    let fix = format!(
        "In {UBUNTU_SOURCES}, replace each address after \"URIs:\" with {OLD_RELEASES}. Then try again with \"--overwrite-edited-files\". The new release uses your mirrors again."
    );
    Some(Diagnostic::general("release_moved", message).fix(fix))
}

/// Writes the distro's own repos.
pub(in crate::exec::target) fn write_sources(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    let distro = resolved.target.distro;
    let name = distro.to_string().to_lowercase();
    chroot.write(
        &format!("/etc/apt/sources.list.d/{name}.sources"),
        "0644",
        sources(resolved, codename(resolved)?, archive(distro).components),
    )
}

/// Turns on a part of the distro's repos that's off by default, such as "non-free".
pub(in crate::exec::target) fn add_component(
    chroot: Chroot,
    resolved: &Resolved,
    component: &str,
) -> Result<(), Failure> {
    chroot.write(
        &format!("/etc/apt/sources.list.d/tuxsculpt-{component}.sources"),
        "0644",
        sources(resolved, codename(resolved)?, component),
    )
}

/// Adds Debian's backports, from the same mirrors as the rest of the release. apt only takes a
/// package from them when it's asked for, as `package/<codename>-backports`.
pub(in crate::exec::target) fn add_backports(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    let keyring = archive(resolved.target.distro).keyring;
    let uris = uris(resolved);
    let codename = codename(resolved)?;
    chroot.write(
        "/etc/apt/sources.list.d/tuxsculpt-backports.sources",
        "0644",
        format!(
            "# Written by tuxsculpt.\nTypes: deb\nURIs: {uris}\nSuites: {codename}-backports\nComponents: main\nSigned-By: {keyring}\n"
        ),
    )
}

/// Sets the language, time zone, keyboard and clock the way Debian and Ubuntu read them.
pub(in crate::exec::target) fn configure_locale(
    chroot: Chroot,
    distro: DistroName,
    init: Init,
    locale: &Locale,
) -> Result<(), Failure> {
    if let Some(language) = &locale.language {
        let (language, charset) = system::full_locale(language);
        let line = format!("{language} {charset}\n");
        // Also where the locales package rebuilds them from after an update. Ubuntu's own tool
        // has changed which list it reads, so it gets both.
        chroot.write("/etc/locale.gen", "0644", line.as_str())?;
        if distro == DistroName::Ubuntu {
            chroot.write(UBUNTU_LOCALES, "0644", line)?;
        }
        chroot.run("locale-gen", [])?;
        // Their own tool knows which file each release reads.
        chroot.run("update-locale", [format!("LANG={language}").as_str()])?;
    }
    if let Some(timezone) = &locale.timezone {
        system::set_timezone(chroot, timezone)?;
    }
    if let Some(layouts) = &locale.keyboard_layouts {
        let layouts = layouts.join(",");
        let keyboard =
            format!("XKBMODEL=\"pc105\"\nXKBLAYOUT=\"{layouts}\"\nBACKSPACE=\"guess\"\n");
        chroot.write("/etc/default/keyboard", "0644", keyboard)?;
        system::configure_plasma_keyboard(chroot, &layouts)?;
    }
    match (locale.ntp, init) {
        (Some(true), Init::Systemd) => enable_systemd_only(chroot, init, &["systemd-timesyncd"]),
        (Some(true), _) => {
            install_packages(chroot, &["chrony".to_owned()])?;
            init::backend(distro, init)?.enable(chroot, &["chrony"])
        }
        (Some(false) | None, _) => Ok(()),
    }
}

/// Sets up the network, and lets the computer find itself by its name.
pub(in crate::exec::target) fn configure_network(
    chroot: Chroot,
    distro: DistroName,
    init: Init,
    network: &Network,
) -> Result<(), Failure> {
    system::configure_network(chroot, init, network)?;
    if let Some(hostname) = &network.hostname {
        system::write_hosts(chroot, hostname.as_str())?;
    }
    if distro == DistroName::Ubuntu && network.manager == Some(NetworkManager::Networkmanager) {
        chroot.write(UBUNTU_UNMANAGED, "0644", "")?;
    }
    Ok(())
}

/// Installs packages from the repos that are on. Updates the others too.
pub(in crate::exec::target) fn install_packages(
    chroot: Chroot,
    packages: &[String],
) -> Result<(), Failure> {
    if packages.iter().any(|name| name == "refind") {
        // Otherwise it writes to the EFI partition and the firmware by itself.
        let answer = "refind refind/install_to_esp boolean false\n";
        let answer = Chroot::command("debconf-set-selections", [""; 0]).input(answer);
        chroot.runner.run(&answer)?;
    }
    chroot.write(SERVICE_POLICY, "0755", SERVICE_POLICY_SCRIPT)?;
    let installed = install_without_services(chroot, packages);
    // Also after a failure, so that services can start on the new system.
    let removed = chroot.run("rm", ["--force", "--", SERVICE_POLICY]);
    installed?;
    removed.map(|_| ())
}

fn apt(options: &[&'static str], names: &[String]) -> Cmd {
    let start = ["DEBIAN_FRONTEND=noninteractive", "apt-get"];
    let names = names.iter().map(String::as_str);
    Chroot::command(
        "env",
        start
            .into_iter()
            .chain(options.iter().copied())
            .chain(names),
    )
}

/// Sets up the packages that an interrupted run left unfinished.
fn finish_packages(chroot: Chroot) -> Result<(), Failure> {
    let configure = ["DEBIAN_FRONTEND=noninteractive", "dpkg"]
        .into_iter()
        .chain(KEEP_SETTINGS)
        .chain(["--configure", "--pending"]);
    let configure = Chroot::command("env", configure).must_finish();
    chroot.runner.run(&configure).map(|_| ())
}

/// Without recommended packages, as in an install. They can turn on services, like a mail server.
const FULL_UPGRADE: [&str; 3] = ["full-upgrade", "--yes", "--no-install-recommends"];

/// Installs the updates of every package, also when they need new packages.
pub(in crate::exec::target) fn update(chroot: Chroot) -> Result<(), Failure> {
    finish_packages(chroot)?;
    download_upgrade(chroot)?;
    upgrade_all(chroot)
}

fn upgrade_all(chroot: Chroot) -> Result<(), Failure> {
    let upgrade = [&FULL_UPGRADE[..], &APT_KEEP_SETTINGS].concat();
    // Stopping it would leave packages that aren't set up.
    let upgrade = apt(&upgrade, &[]).must_finish();
    chroot.runner.run(&upgrade).map(|_| ())
}

/// Downloads what upgrading every package takes.
pub(in crate::exec::target) fn download_upgrade(chroot: Chroot) -> Result<(), Failure> {
    run_with_retries(chroot.runner, &apt(&["update"], &[]))?;
    let download = apt(&[&FULL_UPGRADE[..], &["--download-only"]].concat(), &[]);
    run_with_retries(chroot.runner, &download).map(|_| ())
}

/// Upgrades to the release in the repos, in the 2 parts that Debian recommends.
pub(in crate::exec::target) fn upgrade(chroot: Chroot) -> Result<(), Failure> {
    finish_packages(chroot)?;
    let first = [
        "upgrade",
        "--yes",
        "--no-install-recommends",
        "--without-new-pkgs",
    ];
    let first = apt(&[&first[..], &APT_KEEP_SETTINGS].concat(), &[]);
    chroot.runner.run(&first.must_finish())?;
    upgrade_all(chroot)
}

/// Installs Ubuntu's own upgrade tool, tells it which releases it can go to, and checks that it finds
/// one.
pub(in crate::exec::target) fn prepare_ubuntu_upgrade(
    chroot: Chroot,
    release: &str,
) -> Result<(), Failure> {
    let options = ["install", "--yes", "--no-install-recommends", "--"];
    let install = apt(&options, &["ubuntu-release-upgrader-core".to_owned()]);
    run_with_retries(chroot.runner, &install.must_finish())?;
    // The ones with long support come out in April of every second year.
    let year = release.strip_suffix(".04");
    let year = year.and_then(|year| year.parse::<u32>().ok());
    let prompt = if year.is_some_and(|year| year.is_multiple_of(2)) {
        "lts"
    } else {
        "normal"
    };
    let settings = format!("# Written by tuxsculpt.\n[DEFAULT]\nPrompt={prompt}\n");
    chroot.write("/etc/update-manager/release-upgrades", "0644", settings)?;
    // Ubuntu offers a release with long support months after it comes out. Until then, the upgrade
    // would fail when it can't be undone anymore.
    let check = Chroot::command("do-release-upgrade", ["--check-dist-upgrade-only"]);
    run_with_retries(chroot.runner, &check).map(|_| ())
}

/// Upgrades Ubuntu with its own tool, which also handles what's special about each release.
pub(in crate::exec) fn run_ubuntu_upgrade(chroot: Chroot) -> Result<(), Failure> {
    finish_packages(chroot)?;
    let command = [
        "DEBIAN_FRONTEND=noninteractive",
        "do-release-upgrade",
        "--frontend=DistUpgradeViewNonInteractive",
        // Otherwise it turns off the repos of apps that manage them by themselves.
        "--allow-third-party",
    ];
    chroot
        .runner
        .run(&Chroot::command("env", command).must_finish())
        .map(|_| ())
}

/// Downloads, then installs `packages` and the updates, while services can't start.
fn install_without_services(chroot: Chroot, packages: &[String]) -> Result<(), Failure> {
    finish_packages(chroot)?;
    run_with_retries(chroot.runner, &apt(&["update"], &[]))?;
    let download = [
        "install",
        "--yes",
        "--no-install-recommends",
        "--download-only",
        "--",
    ];
    run_with_retries(chroot.runner, &apt(&download, packages))?;
    let updates = ["upgrade", "--yes", "--download-only"];
    run_with_retries(chroot.runner, &apt(&updates, &[]))?;
    // Stopping these would leave packages that aren't set up.
    let upgrade = [&["upgrade", "--yes"][..], &APT_KEEP_SETTINGS].concat();
    let upgrade = apt(&upgrade, &[]).must_finish();
    chroot.runner.run(&upgrade)?;
    let end = ["--no-install-recommends", "--"];
    let install = [&["install", "--yes"][..], &APT_KEEP_SETTINGS, &end].concat();
    chroot
        .runner
        .run(&apt(&install, packages).must_finish())
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn booted(changes: &Value, crypttab: &str) -> Recorder {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        bootstrap(chroot, &resolved(changes), "fstab line\n", crypttab).unwrap();
        runner
    }

    #[test]
    fn debian_is_bootstrapped_with_its_signing_keys() {
        let runner = booted(&json!({ "distro": { "name": "debian" } }), "");
        let line = runner.find("debootstrap").to_string();
        for part in [
            "--keyring=/usr/share/keyrings/debian-archive-keyring.gpg",
            "trixie /run/tuxsculpt/target https://deb.debian.org/debian",
        ] {
            assert!(line.contains(part), "{line}");
        }
        let sources = runner.find("/etc/apt/sources.list.d/debian.sources");
        assert!(sources.has_input("Suites: trixie trixie-updates\n"));
        assert!(sources.has_input("Suites: trixie-security\n"));
        assert!(runner.find("/etc/fstab").has_input("fstab line\n"));
        runner.find("passwd --lock root");
        // debootstrap copies the live system's name, which this computer would keep.
        runner.find("rm --force -- /etc/hostname");
        assert!(!runner.lines().concat().contains("cryptsetup-initramfs"));
        // debootstrap leaves it out, and without it nobody who signs in gets a session.
        runner.find("--no-install-recommends -- ca-certificates console-setup initramfs-tools locales systemd-timesyncd libpam-systemd");
    }

    #[test]
    fn debian_without_systemd_never_installs_it() {
        for (init, packages) in [("openrc", "openrc sysvinit-core"), ("runit", "runit-init")] {
            let changes = json!({ "distro": { "name": "debian" }, "init": init });
            let runner = booted(&changes, "root line\n");
            let line = runner.find("debootstrap").to_string();
            // The standard variant always has systemd.
            assert!(line.contains("--variant=minbase"), "{line}");
            let pin = runner.find("/etc/apt/preferences.d/tuxsculpt-init");
            assert!(pin.has_input("Package: systemd systemd-sysv\n"));
            assert!(pin.has_input("Pin-Priority: -1\n"));
            let lines = runner.lines();
            let position = |text: &str| lines.iter().position(|line| line.contains(text));
            assert!(position("tuxsculpt-init") < position("apt-get update"));
            let install = runner
                .find("--no-install-recommends -- ca-certificates")
                .to_string();
            for package in [
                packages,
                "libpam-elogind",
                "orphan-sysvinit-scripts",
                "cryptsetup-initramfs",
                // Its init script unlocks encrypted swap.
                "cryptsetup",
                "tzdata",
                "udev",
            ] {
                assert!(
                    install.contains(&format!(" {package}")),
                    "{package}: {install}"
                );
            }
            assert!(!install.contains("systemd"), "{install}");
        }
    }

    #[test]
    fn debian_without_systemd_has_one_machine_id() {
        let link = "ln --symbolic --force -- /var/lib/dbus/machine-id /etc/machine-id";
        for init in ["openrc", "runit"] {
            let changes = json!({ "distro": { "name": "debian" }, "init": init });
            booted(&changes, "").find(link);
        }
        let systemd = booted(&json!({ "distro": { "name": "debian" } }), "");
        assert!(!systemd.lines().concat().contains(link));
    }

    #[test]
    fn a_copied_image_without_systemd_gets_its_own_identity() {
        let image = |ssh: bool| {
            let runner = Recorder::default();
            let changes = json!({
                "distro": { "name": "debian" },
                "init": "runit",
                "disk": { "target": "image" },
                "security": { "ssh": { "enable": ssh } },
            });
            renew_identity_at_start(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
            runner
        };
        let with_ssh = image(true);
        // Emptying the file instead would leave it empty: only systemd fills it in.
        with_ssh.find("rm --force -- /var/lib/dbus/machine-id");
        let script = with_ssh.find("/etc/init.d/tuxsculpt-ssh-keys");
        assert!(script.has_input("ssh-keygen -A"));
        assert!(script.has_input("# Default-Start:     S\n"));
        with_ssh.find("update-rc.d tuxsculpt-ssh-keys defaults");
        assert!(!image(false).lines().concat().contains("ssh-keys"));
    }

    #[test]
    fn a_copied_image_with_systemd_gets_its_own_identity() {
        for distro in ["debian", "ubuntu"] {
            for ssh in [true, false] {
                let runner = Recorder::default();
                let changes = json!({
                    "distro": { "name": distro },
                    "disk": { "target": "image" },
                    "security": { "ssh": { "enable": ssh } },
                });
                renew_identity_at_start(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
                runner.find("/etc/machine-id");
                if !ssh {
                    assert!(!runner.lines().concat().contains("ssh-keys"), "{distro}");
                    continue;
                }
                let unit = runner.find("/etc/systemd/system/tuxsculpt-ssh-keys.service");
                assert!(unit.has_input("ExecStart=/usr/bin/ssh-keygen -A\n"));
                // Also when the socket starts the server.
                assert!(unit.has_input("Before=ssh.service\n"));
                assert!(unit.has_input("WantedBy=ssh.service\n"));
                runner.find("systemctl enable -- tuxsculpt-ssh-keys");
            }
        }
    }

    #[test]
    fn debian_with_systemd_is_not_changed_by_the_other_inits() {
        let runner = booted(&json!({ "distro": { "name": "debian" } }), "");
        let lines = runner.lines().join("\n");
        for part in ["--variant", "preferences.d", "elogind", "inittab"] {
            assert!(!lines.contains(part), "{part}: {lines}");
        }
    }

    #[test]
    fn people_can_sign_in_on_a_serial_port_without_systemd() {
        let with = |init: &str| {
            let changes = json!({
                "distro": { "name": "debian" },
                "init": init,
                "boot": { "kernel_parameters": ["console=tty0", "console=ttyS1,115200"] },
            });
            booted(&changes, "")
        };
        let inittab = with("openrc").find("/etc/inittab").to_string();
        assert!(
            inittab.contains(
                "$a S1:2345:respawn:/sbin/getty --keep-baud 115200,57600,38400,9600 ttyS1 vt100"
            ),
            "{inittab}"
        );
        // Its own service only uses the kernel's last console.
        let runit = with("runit");
        runit.find("update-service --remove /etc/sv/getty-ttyS0");
        let script = runit.find("/etc/sv/tuxsculpt-getty-ttyS1/run");
        assert!(script.has_input(
            "exec chpst -P /sbin/getty --keep-baud 115200,57600,38400,9600 ttyS1 vt100\n"
        ));
        runit.find("update-service --add /etc/sv/tuxsculpt-getty-ttyS1");
    }

    #[test]
    fn packages_can_turn_on_their_runit_services() {
        let runner = Recorder::default();
        install_packages(Chroot { runner: &runner }, &["dnsmasq".to_owned()]).unwrap();
        let policy = runner.find(SERVICE_POLICY);
        assert!(policy.has_input("*runit-helper*) exit 0 ;;\n"));
        assert!(policy.has_input("\nexit 101\n"));
    }

    #[test]
    fn the_clock_is_set_by_chrony_without_systemd() {
        for init in [Init::Openrc, Init::Runit] {
            let runner = Recorder::default().fail("test -d /etc/sv/");
            let locale = serde_json::from_value(json!({ "ntp": true })).unwrap();
            let chroot = Chroot { runner: &runner };
            configure_locale(chroot, DistroName::Debian, init, &locale).unwrap();
            runner.find("--no-install-recommends -- chrony");
            runner.find("update-rc.d chrony enable");
            assert!(!runner.lines().concat().contains("systemctl"));
        }
    }

    #[test]
    fn ubuntu_gets_all_of_its_components() {
        let runner = booted(&json!({ "distro": { "name": "ubuntu" } }), "");
        let line = runner.find("debootstrap").to_string();
        assert!(line.contains("ubuntu-archive-keyring.gpg"), "{line}");
        assert!(line.contains("resolute"), "{line}");
        let sources = runner.find("/etc/apt/sources.list.d/ubuntu.sources");
        assert!(sources.has_input("Components: main restricted universe multiverse\n"));
    }

    #[test]
    fn chosen_mirrors_replace_the_distro_server_but_not_security_updates() {
        let changes = json!({ "distro": {
            "name": "debian", "mirrors": ["https://mirror.example/debian"],
        } });
        let runner = booted(&changes, "");
        let sources = runner.find("debian.sources");
        assert!(sources.has_input("URIs: https://mirror.example/debian\n"));
        assert!(sources.has_input("URIs: https://security.debian.org/debian-security\n"));
    }

    #[test]
    fn backports_come_from_the_chosen_mirrors_with_debians_keys() {
        let changes = json!({ "distro": {
            "name": "debian", "release": "12", "mirrors": ["https://mirror.example/debian"],
        } });
        let runner = Recorder::default();
        add_backports(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
        let sources = runner.find("/etc/apt/sources.list.d/tuxsculpt-backports.sources");
        assert!(sources.has_input(
            "URIs: https://mirror.example/debian\nSuites: bookworm-backports\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n"
        ));
    }

    #[test]
    fn an_encrypted_root_is_unlocked_by_the_initramfs() {
        let changes = json!({
            "distro": { "name": "debian" },
            "encryption": { "luks": true },
        });
        let runner = booted(&changes, "root UUID=1 none luks,initramfs\n");
        runner.find("cryptsetup-initramfs");
        assert!(
            runner
                .find("/etc/crypttab")
                .has_input("root UUID=1 none luks")
        );
    }

    #[test]
    fn packages_are_downloaded_first_and_start_no_service() {
        let runner = Recorder::default();
        install_packages(Chroot { runner: &runner }, &["htop".to_owned()]).unwrap();
        let lines = runner.lines();
        let position = |part: &str| {
            lines
                .iter()
                .position(|line| line.contains(part))
                .unwrap_or_else(|| panic!("no {part} in {lines:#?}"))
        };
        let policy = position("/usr/sbin/policy-rc.d");
        // Otherwise dpkg would ask about a settings file that was changed, and fail.
        let keep = APT_KEEP_SETTINGS.join(" ");
        position("dpkg --force-confdef --force-confold --configure --pending");
        let update = position("apt-get update");
        let download = position("--download-only -- htop");
        let updates = position("apt-get upgrade --yes --download-only");
        let upgrade = lines
            .iter()
            .position(|line| line.ends_with(&format!("apt-get upgrade --yes {keep}")))
            .unwrap();
        assert!(updates < upgrade, "{lines:#?}");
        assert!(
            runner
                .find("upgrade --yes --download-only")
                .can_be_stopped()
        );
        let install = position(&format!(
            "apt-get install --yes {keep} --no-install-recommends -- htop"
        ));
        let removed = position("rm --force -- /usr/sbin/policy-rc.d");
        assert!(policy < update && update < download && download < install && install < removed);
        assert!(lines[install].contains("DEBIAN_FRONTEND=noninteractive"));
    }

    #[test]
    fn services_can_start_again_after_a_failed_install() {
        let runner = Recorder::default().fail("apt-get install --yes --option");
        assert!(install_packages(Chroot { runner: &runner }, &["htop".to_owned()]).is_err());
        runner.find("rm --force -- /usr/sbin/policy-rc.d");
    }

    #[test]
    fn language_and_keyboard_go_where_debian_looks() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({
            "language": "pt_PT", "keyboard_layouts": ["pt", "us"],
        }))
        .unwrap();
        configure_locale(
            Chroot { runner: &runner },
            DistroName::Debian,
            Init::Systemd,
            &locale,
        )
        .unwrap();
        assert!(
            runner
                .find("/etc/locale.gen")
                .has_input("pt_PT.UTF-8 UTF-8\n")
        );
        runner.find("update-locale LANG=pt_PT.UTF-8");
        assert!(
            runner
                .find("/etc/default/keyboard")
                .has_input("XKBLAYOUT=\"pt,us\"\n")
        );
        // Plasma doesn't read the file above.
        assert!(
            runner
                .find("/etc/xdg/kxkbrc")
                .has_input("LayoutList=pt,us\n")
        );
        runner.find("locale-gen");
    }

    #[test]
    fn ubuntu_also_lists_its_languages_where_its_own_locale_gen_reads_them() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({ "language": "pt_PT" })).unwrap();
        configure_locale(
            Chroot { runner: &runner },
            DistroName::Ubuntu,
            Init::Systemd,
            &locale,
        )
        .unwrap();
        assert!(
            runner
                .find("/var/lib/locales/supported.d/tuxsculpt")
                .has_input("pt_PT.UTF-8 UTF-8\n")
        );
        runner.find("update-locale LANG=pt_PT.UTF-8");
    }

    #[test]
    fn the_computer_can_find_itself_by_name() {
        let runner = Recorder::default();
        let network = serde_json::from_value(json!({
            "hostname": "web-1", "manager": "networkmanager",
        }))
        .unwrap();
        let chroot = Chroot { runner: &runner };
        configure_network(chroot, DistroName::Ubuntu, Init::Systemd, &network).unwrap();
        assert!(runner.find("/etc/hosts").has_input("127.0.1.1 web-1\n"));
        // Otherwise NetworkManager leaves wired connections to netplan.
        runner.find("10-globally-managed-devices.conf");
    }

    #[test]
    fn a_component_is_added_as_its_own_repo() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "distro": { "name": "debian" } }));
        let chroot = Chroot { runner: &runner };
        add_component(chroot, &resolved, "non-free-firmware").unwrap();
        let repo = runner.find("tuxsculpt-non-free-firmware.sources");
        assert!(repo.has_input("Components: non-free-firmware\n"));
        assert!(repo.has_input("Suites: trixie trixie-updates\n"));
    }
}
