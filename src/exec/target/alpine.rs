//! Alpine.

use super::{chroot::Chroot, init::Openrc, storage::DataVolume, system};
use crate::{
    config::{
        hardware::Network,
        storage::Swap,
        system::{Init, Locale},
        text::HttpsUrl,
    },
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
    },
    resolve::Resolved,
};

pub(in crate::exec) const DEFAULT_MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";
/// Where the keys and repos for the first packages are written, outside the new system.
const KEYS_FOLDER: &str = "/run/tuxsculpt/apk/keys";
const REPOS_FILE: &str = "/run/tuxsculpt/apk/repositories";
/// The key that signs the repos of every release that still gets updates. A signature names its
/// key's file, so the name has to stay.
const KEY_FILE: &str = "alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub";
const KEY: &str =
    include_str!("../../../catalog/keys/alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub");
/// Alpine's own parts, and the full versions of programs that the next steps use, because
/// `BusyBox` doesn't have all of their options.
pub(super) const BASE_PACKAGES: [&str; 14] = [
    "alpine-base",
    "coreutils",
    // Checks the EFI partition on each start.
    "dosfstools",
    // Gives disks and connections names that don't change. NetworkManager needs it too.
    "eudev",
    "findutils",
    "grep",
    // Finds the disks when the system is changed later.
    "lsblk",
    // Runs programs as a user.
    "runuser",
    "sed",
    "shadow",
    "tzdata",
    "udev-init-scripts-openrc",
    "util-linux-misc",
    "mkinitfs",
];
/// The services of a working system, by runlevel. No package turns them on.
const SERVICES: [(&str, &[&str]); 4] = [
    (
        "sysinit",
        &[
            "devfs",
            "dmesg",
            "udev",
            "udev-trigger",
            "udev-settle",
            "hwdrivers",
        ],
    ),
    (
        BOOT,
        &[
            "modules",
            "sysctl",
            "hostname",
            "bootmisc",
            "syslog",
            "hwclock",
            "seedrng",
            "swap",
            // The copies of a disk image start without an ID.
            "machine-id",
        ],
    ),
    ("default", &["udev-postmount", "acpid", "crond"]),
    ("shutdown", &["killprocs", "mount-ro", "savecache"]),
];
const BOOT: &str = "boot";

/// Installs the smallest bootable system, and the files that the next steps need. `volumes` are
/// the settings of what's unlocked after the root, from [`volumes`].
pub(super) fn bootstrap(
    chroot: Chroot,
    resolved: &Resolved,
    fstab: &str,
    volumes: &str,
) -> Result<(), Failure> {
    let repos = repos(resolved);
    let folder = Cmd::new("mkdir", ["--parents", "--", KEYS_FOLDER]);
    chroot.runner.run(&folder)?;
    write_outside(chroot, &format!("{KEYS_FOLDER}/{KEY_FILE}"), KEY)?;
    write_outside(chroot, REPOS_FILE, &repos)?;

    let locale = resolved.config.locale.as_ref();
    let keymap = locale.and_then(|locale| locale.console_keymap.as_deref());
    let options = [
        "--root",
        TARGET,
        "--arch",
        "x86_64",
        "--keys-dir",
        KEYS_FOLDER,
        "--repositories-file",
        REPOS_FILE,
        "--initdb",
        "--update-cache",
        "add",
        "--",
    ];
    let args = options
        .into_iter()
        .chain(BASE_PACKAGES)
        .chain((!volumes.is_empty()).then_some("cryptsetup"))
        .chain(resolved.has("disk.raid").then_some("mdadm"))
        .chain(keymap.map(|_| "kbd-bkeymaps"));
    run_with_retries(chroot.runner, &Cmd::new("apk", args))?;

    chroot.share_dns()?;
    // Administrators use sudo or doas.
    chroot.run("passwd", ["--lock", "root"])?;
    write_repos(chroot, resolved)?;
    chroot.write("/etc/fstab", "0644", fstab)?;
    for (runlevel, services) in SERVICES {
        Openrc::enable_in(chroot, runlevel, services)?;
    }
    if resolved.has("disk.raid") {
        // It starts the arrays that the initramfs leaves alone.
        Openrc::enable_in(chroot, BOOT, &["mdadm-raid"])?;
    }
    if !volumes.is_empty() {
        unlock(chroot, volumes)?;
    }
    if let Some(keymap) = keymap {
        set_keymap(chroot, keymap)?;
    }
    let network = resolved.config.network.as_ref();
    if network.and_then(|network| network.manager).is_none() {
        // Without a manager, nothing else would connect. eudev keeps the kernel's names.
        let wired = "auto lo\niface lo inet loopback\n\nauto eth0\niface eth0 inet dhcp\n";
        chroot.write("/etc/network/interfaces", "0644", wired)?;
        Openrc::enable_in(chroot, BOOT, &["networking"])?;
    }
    add_serial_consoles(chroot, resolved)?;
    // The kernel package builds the initramfs, so this comes first.
    chroot.write(
        "/etc/mkinitfs/mkinitfs.conf",
        "0644",
        initramfs_features(resolved),
    )
}

/// Writes the list of the distro's repos.
pub(super) fn write_repos(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    chroot.write("/etc/apk/repositories", "0644", repos(resolved))
}

/// Installs the updates of every package.
pub(super) fn update(chroot: Chroot) -> Result<(), Failure> {
    let update = Chroot::command("apk", ["upgrade", "--update-cache"]);
    run_with_retries(chroot.runner, &update.must_finish()).map(|_| ())
}

/// Checks that every package can be upgraded to the release in the repos.
pub(super) fn check_upgrade(chroot: Chroot) -> Result<(), Failure> {
    run_with_retries(chroot.runner, &Chroot::command("apk", ["update"]))?;
    chroot
        .run("apk", ["upgrade", "--available", "--simulate"])
        .map(|_| ())
}

/// Upgrades to the release in the repos. `apk` itself goes first, because the new packages may need
/// a newer one.
pub(super) fn upgrade(chroot: Chroot) -> Result<(), Failure> {
    for args in [
        &["add", "--upgrade", "--", "apk-tools"][..],
        &["upgrade", "--available"],
    ] {
        let command = Chroot::command("apk", args.iter().copied()).must_finish();
        run_with_retries(chroot.runner, &command)?;
    }
    Ok(())
}

/// Writes a file of this computer.
fn write_outside(chroot: Chroot, path: &str, text: &str) -> Result<(), Failure> {
    let write = Cmd::new("install", ["--mode", "0644", "--", "/dev/stdin", path]);
    chroot.runner.run(&write.input(text)).map(|_| ())
}

/// Returns the list of Alpine's repos, from the chosen mirrors.
fn repos(resolved: &Resolved) -> String {
    let distro = resolved.config.distro.as_ref();
    let mirrors = distro.and_then(|distro| distro.mirrors.as_ref());
    let mirrors = mirrors.map_or_else(
        || vec![DEFAULT_MIRROR],
        |mirrors| mirrors.iter().map(HttpsUrl::as_str).collect(),
    );
    let release = &resolved.target.release;
    let lines: Vec<_> = mirrors
        .iter()
        .map(|mirror| {
            let mirror = mirror.trim_end_matches('/');
            format!("{mirror}/v{release}/main\n{mirror}/v{release}/community\n")
        })
        .collect();
    lines.concat()
}

/// Returns the settings with the drivers and programs in the initramfs: those for any computer's
/// disk and keyboard, and those that this root filesystem needs.
fn initramfs_features(resolved: &Resolved) -> String {
    let unlock = if resolved.has("encryption.luks") {
        " cryptsetup"
    } else {
        ""
    };
    let combine = if resolved.has("disk.raid") {
        " raid"
    } else {
        ""
    };
    format!(
        "features=\"ata base keymap kms mmc nvme scsi usb virtio {}{combine}{unlock}\"\n",
        resolved.filesystem.driver()
    )
}

/// Returns the settings that unlock swap, with a new random key on each start, and partitions with data.
pub(super) fn volumes(swap: Option<&str>, data: &[DataVolume]) -> String {
    let swap = swap.map(|source| {
        format!(
            "swap=swap\nsource='{source}'\noptions='-c aes-xts-plain64 -s 512 -d /dev/urandom'\n"
        )
    });
    let data = data.iter().map(|DataVolume { name, source, key }| {
        format!("target={name}\nsource='{source}'\nkey='{key}'\n")
    });
    let volumes: Vec<_> = swap.into_iter().chain(data).collect();
    volumes.join("\n")
}

fn unlock(chroot: Chroot, volumes: &str) -> Result<(), Failure> {
    let settings = format!("# Written by tuxsculpt.\n{volumes}");
    chroot.write("/etc/conf.d/dmcrypt", "0644", settings)?;
    Openrc::enable_in(chroot, BOOT, &["dmcrypt"])
}

/// Sets the console's keymap, also for typing the disk's passphrase. Fails with `unknown_keymap`
/// when Alpine doesn't have it.
fn set_keymap(chroot: Chroot, keymap: &str) -> Result<(), Failure> {
    let layout = keymap.split('-').next().unwrap_or(keymap);
    let source = format!("/usr/share/bkeymaps/{layout}/{keymap}.bmap.gz");
    chroot
        .run("test", ["-f", &source])
        .map_err(|failure| match failure {
            Failure::Cancelled => failure,
            Failure::Problem(_) => Failure::in_config(
                "unknown_keymap",
                format!("There's no console keymap named \"{keymap}\"."),
            ),
        })?;
    let file = format!("/etc/keymap/{keymap}.bmap.gz");
    chroot.run("install", ["-D", "--mode", "0644", "--", &source, &file])?;
    chroot.write("/etc/conf.d/loadkmap", "0644", format!("KEYMAP={file}\n"))?;
    Openrc::enable_in(chroot, BOOT, &["loadkmap"])
}

/// Lets people sign in on the serial ports that the kernel writes to, as systemd does by itself.
fn add_serial_consoles(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    for port in system::serial_ports(resolved) {
        // A speed of 0 keeps the kernel's.
        let line = format!("{port}::respawn:/sbin/getty -L 0 {port} vt100");
        system::set_inittab_line(chroot, port, &line)?;
    }
    Ok(())
}

/// Installs packages from the distro. A failed try can be repeated: `apk` remembers which packages
/// aren't set up, and keeps failing until they are.
pub(super) fn install_packages(chroot: Chroot, packages: &[String]) -> Result<(), Failure> {
    let names = packages.iter().map(String::as_str);
    let add = Chroot::command(
        "apk",
        ["add", "--update-cache", "--"].into_iter().chain(names),
    );
    // Stopping it would leave packages that aren't set up.
    run_with_retries(chroot.runner, &add.must_finish()).map(|_| ())
}

/// Sets the language, time zone, keyboard and clock.
pub(super) fn configure_locale(chroot: Chroot, locale: &Locale) -> Result<(), Failure> {
    if let Some(language) = &locale.language {
        install_packages(chroot, &["musl-locales".to_owned()])?;
        let (language, _) = system::full_locale(language);
        // Before Alpine's own file, which keeps a language that's already set.
        chroot.write(
            "/etc/profile.d/10-tuxsculpt-language.sh",
            "0644",
            format!("export LANG={language}\n"),
        )?;
    }
    if let Some(timezone) = &locale.timezone {
        system::set_timezone(chroot, timezone)?;
    }
    if let Some(layouts) = &locale.keyboard_layouts {
        system::configure_desktop_keyboard(chroot, &layouts.join(","))?;
    }
    if locale.ntp == Some(true) {
        install_packages(chroot, &["chrony".to_owned()])?;
        Openrc::enable_in(chroot, "default", &["chronyd"])?;
    }
    Ok(())
}

/// Sets the computer's name and its DNS servers.
pub(super) fn configure_network(chroot: Chroot, network: &Network) -> Result<(), Failure> {
    system::configure_network(chroot, Init::Openrc, network)?;
    if let Some(hostname) = &network.hostname {
        system::write_hosts(chroot, hostname.as_str())?;
    }
    let servers: Vec<_> = network
        .dns
        .iter()
        .flatten()
        .map(|server| format!("nameserver {}\n", server.as_str()))
        .collect();
    if network.manager.is_some() || servers.is_empty() {
        return Ok(());
    }
    // Outside the chroot, which has this computer's own file mounted there.
    write_outside(
        chroot,
        &format!("{TARGET}/etc/resolv.conf"),
        &servers.concat(),
    )?;
    // The DHCP client would replace them with the router's.
    chroot.write("/etc/udhcpc/udhcpc.conf", "0644", "RESOLV_CONF=no\n")
}

/// Sets up compressed swap in memory, and nothing else that `zram-init` offers.
pub(super) fn configure_zram(chroot: Chroot, swap: &Swap) -> Result<(), Failure> {
    // The service reads this file as a script, so the size can depend on the computer: half its
    // memory, up to 4 GiB.
    let size = swap.size.as_ref().map_or_else(
        || {
            "$(awk '/^MemTotal:/ { half = int($2 / 2048); print half < 4096 ? half : 4096 }' /proc/meminfo)"
                .to_owned()
        },
        |size| (size.bytes() >> 20).to_string(),
    );
    let settings = format!(
        "# Written by tuxsculpt.\nload_on_start=yes\nunload_on_stop=yes\n\
         num_devices=1\ntype0=swap\nsize0={size}\nalgo0=zstd\n"
    );
    chroot.write("/etc/conf.d/zram-init", "0644", settings)?;
    Openrc::enable_in(chroot, BOOT, &["zram-init"])
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    /// Returns what installing the base system with `changes` runs. `swap` is where encrypted
    /// swap is.
    fn booted(changes: &Value, swap: Option<&str>) -> Recorder {
        let runner = Recorder::default();
        let mut config = json!({ "distro": { "name": "alpine" } });
        json_patch::merge(&mut config, changes);
        let chroot = Chroot { runner: &runner };
        bootstrap(
            chroot,
            &resolved(&config),
            "fstab line\n",
            &volumes(swap, &[]),
        )
        .unwrap();
        runner
    }

    /// Returns the services that were turned on in `runlevel`.
    fn services(runner: &Recorder, runlevel: &str) -> Vec<String> {
        let lines = runner.lines();
        lines
            .iter()
            .filter_map(|line| line.split_once("rc-update add ")?.1.split_once(' '))
            .filter(|(_, level)| *level == runlevel)
            .map(|(service, _)| service.to_owned())
            .collect()
    }

    #[test]
    fn alpine_is_installed_into_the_target_with_checked_packages() {
        let runner = booted(&json!({}), None);
        let line = runner.find("apk --root /run/tuxsculpt/target").to_string();
        for part in [
            "--arch x86_64",
            "--keys-dir /run/tuxsculpt/apk/keys",
            "--repositories-file /run/tuxsculpt/apk/repositories",
            "--initdb",
            " alpine-base ",
            // Finds the disks when the system is changed later.
            " lsblk ",
            " eudev ",
            " mkinitfs",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert!(!line.contains("--allow-untrusted"), "{line}");
        // Only Alpine's own key is trusted, whatever this computer has.
        let key = runner.find("/keys/alpine-devel@lists.alpinelinux.org-6165ee59.rsa.pub");
        assert!(key.has_input("-----BEGIN PUBLIC KEY-----\n"));
        let repos = "https://dl-cdn.alpinelinux.org/alpine/v3.25/main\n\
                     https://dl-cdn.alpinelinux.org/alpine/v3.25/community\n";
        assert!(
            runner
                .find("/run/tuxsculpt/apk/repositories")
                .has_input(repos)
        );
        // The new system starts without a list of its own.
        assert!(runner.find("/etc/apk/repositories").has_input(repos));
        assert!(runner.find("/etc/fstab").has_input("fstab line\n"));
        runner.find("passwd --lock root");
    }

    #[test]
    fn later_steps_can_look_up_addresses() {
        let runner = booted(&json!({}), None);
        let lines = runner.lines();
        let at = |part: &str| lines.iter().position(|line| line.contains(part));
        // `arch-chroot` only shares this computer's file with a system that has one already.
        let file = at("/dev/stdin /run/tuxsculpt/target/etc/resolv.conf");
        assert!(file.is_some() && file < at("arch-chroot"), "{lines:#?}");
    }

    #[test]
    fn chosen_mirrors_replace_alpines_own() {
        let changes = json!({ "distro": { "mirrors": ["https://mirror.example/alpine/"] } });
        let repos = booted(&changes, None).find("/etc/apk/repositories");
        assert!(repos.has_input("https://mirror.example/alpine/v3.25/main\n"));
        assert!(!repos.has_input("dl-cdn"));
    }

    #[test]
    fn an_empty_list_of_mirrors_means_alpines_own() {
        let repos = booted(&json!({ "distro": { "mirrors": [] } }), None);
        assert!(
            repos
                .find("/etc/apk/repositories")
                .has_input("https://dl-cdn.alpinelinux.org/alpine/v3.25/main\n")
        );
    }

    #[test]
    fn the_services_of_a_working_system_are_turned_on() {
        let runner = booted(&json!({}), None);
        for (runlevel, expected) in [
            ("sysinit", ["devfs", "udev", "hwdrivers"].as_slice()),
            (
                "boot",
                &["hostname", "modules", "swap", "machine-id", "networking"],
            ),
            ("default", &["udev-postmount", "acpid"]),
            ("shutdown", &["killprocs", "mount-ro", "savecache"]),
        ] {
            let found = services(&runner, runlevel);
            for service in expected {
                assert!(
                    found.iter().any(|name| name == service),
                    "{service}: {found:?}"
                );
            }
        }
        assert!(!services(&runner, "boot").contains(&"dmcrypt".to_owned()));
    }

    #[test]
    fn the_initramfs_gets_what_the_disk_needs_before_a_kernel_builds_it() {
        let settings = |changes: &Value| booted(changes, None).find("/etc/mkinitfs/mkinitfs.conf");
        let plain = settings(&json!({}));
        assert!(plain.has_input(" ext4\"\n"));
        assert!(!plain.has_input("cryptsetup"));
        let encrypted = settings(&json!({
            "disk": { "filesystem": "btrfs" },
            "encryption": { "luks": true },
        }));
        assert!(encrypted.has_input(" btrfs cryptsetup\"\n"));
    }

    #[test]
    fn the_passphrase_can_be_typed_with_the_chosen_keymap() {
        let changes = json!({ "locale": { "console_keymap": "pt-nativo" } });
        let runner = booted(&changes, None);
        runner.find(" kbd-bkeymaps");
        // mkinitfs copies what's in this folder.
        runner.find("/usr/share/bkeymaps/pt/pt-nativo.bmap.gz /etc/keymap/pt-nativo.bmap.gz");
        assert!(
            runner
                .find("/etc/conf.d/loadkmap")
                .has_input("KEYMAP=/etc/keymap/pt-nativo.bmap.gz\n")
        );
        assert!(services(&runner, "boot").contains(&"loadkmap".to_owned()));
        assert!(
            !booted(&json!({}), None)
                .lines()
                .concat()
                .contains("loadkmap")
        );
    }

    #[test]
    fn an_unknown_keymap_is_named() {
        let runner = Recorder::default().fail("test -f /usr/share/bkeymaps");
        let config = resolved(&json!({
            "distro": { "name": "alpine" }, "locale": { "console_keymap": "nope" },
        }));
        let result = bootstrap(Chroot { runner: &runner }, &config, "", "");
        let Err(Failure::Problem(problem)) = result else {
            panic!("{result:?}");
        };
        assert_eq!(problem.code, "unknown_keymap");
        assert!(problem.message.contains("\"nope\""), "{}", problem.message);
    }

    #[test]
    fn encrypted_swap_gets_a_new_key_on_each_start() {
        let runner = booted(&json!({}), Some("PARTUUID=aaaa-3"));
        let settings = runner.find("/etc/conf.d/dmcrypt");
        assert!(settings.has_input("swap=swap\nsource='PARTUUID=aaaa-3'\n"));
        assert!(settings.has_input("-d /dev/urandom"));
        runner.find("mkinitfs cryptsetup");
        assert!(services(&runner, "boot").contains(&"dmcrypt".to_owned()));
    }

    #[test]
    fn encrypted_data_is_unlocked_with_its_key() {
        let home = DataVolume {
            name: "home".to_owned(),
            source: "UUID=3333-4444".to_owned(),
            key: "/etc/cryptsetup-keys.d/home.key".to_owned(),
        };
        assert_eq!(
            volumes(None, &[home]),
            "target=home\nsource='UUID=3333-4444'\nkey='/etc/cryptsetup-keys.d/home.key'\n"
        );
    }

    #[test]
    fn a_wired_connection_works_without_a_network_manager() {
        let runner = booted(&json!({}), None);
        assert!(
            runner
                .find("/etc/network/interfaces")
                .has_input("auto eth0\niface eth0 inet dhcp\n")
        );
        // It would compete for the same connection.
        let managed = booted(&json!({ "network": { "manager": "networkmanager" } }), None);
        assert!(!managed.lines().concat().contains("/etc/network/interfaces"));
        assert!(!services(&managed, "boot").contains(&"networking".to_owned()));
    }

    #[test]
    fn a_serial_console_can_be_signed_in_to() {
        let changes =
            json!({ "boot": { "kernel_parameters": ["console=tty0", "console=ttyS1,115200"] } });
        let runner = booted(&changes, None);
        let line = runner.find("/etc/inittab").to_string();
        assert!(
            line.contains("ttyS1::respawn:/sbin/getty -L 0 ttyS1 vt100"),
            "{line}"
        );
        assert!(!line.contains("tty0"), "{line}");
        assert!(
            !booted(&json!({}), None)
                .lines()
                .concat()
                .contains("inittab")
        );
    }

    #[test]
    fn an_install_of_packages_is_never_stopped_halfway() {
        let runner = Recorder::default();
        install_packages(Chroot { runner: &runner }, &["htop".to_owned()]).unwrap();
        let line = runner.find("apk add");
        assert!(
            line.to_string().ends_with("apk add --update-cache -- htop"),
            "{line}"
        );
        assert!(!line.can_be_stopped());
    }

    #[test]
    fn the_language_is_set_for_every_login() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({
            "language": "pt_PT", "timezone": "Europe/Lisbon", "keyboard_layouts": ["pt"], "ntp": true,
        }))
        .unwrap();
        configure_locale(Chroot { runner: &runner }, &locale).unwrap();
        runner.find("-- musl-locales");
        assert!(
            runner
                .find("/etc/profile.d/10-tuxsculpt-language.sh")
                .has_input("export LANG=pt_PT.UTF-8\n")
        );
        runner.find("/usr/share/zoneinfo/Europe/Lisbon /etc/localtime");
        assert!(runner.find("00-keyboard.conf").has_input("\"pt\""));
        runner.find("-- chrony");
        runner.find("rc-update add chronyd default");
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("systemctl") && !lines.contains("vconsole"),
            "{lines}"
        );
    }

    #[test]
    fn chosen_dns_servers_are_kept_without_a_network_manager() {
        let runner = Recorder::default();
        let network =
            serde_json::from_value(json!({ "hostname": "web-1", "dns": ["9.9.9.9", "1.1.1.1"] }))
                .unwrap();
        configure_network(Chroot { runner: &runner }, &network).unwrap();
        assert!(runner.find("/etc/hostname").has_input("web-1\n"));
        assert!(runner.find("/etc/hosts").has_input("127.0.1.1 web-1\n"));
        // Outside the chroot, which has this computer's own file mounted there.
        assert!(
            runner
                .find("/run/tuxsculpt/target/etc/resolv.conf")
                .has_input("nameserver 9.9.9.9\nnameserver 1.1.1.1\n")
        );
        assert!(
            runner
                .find("/etc/udhcpc/udhcpc.conf")
                .has_input("RESOLV_CONF=no\n")
        );
    }

    #[test]
    fn a_network_manager_gets_the_dns_servers_itself() {
        let runner = Recorder::default();
        let network =
            serde_json::from_value(json!({ "manager": "networkmanager", "dns": ["9.9.9.9"] }))
                .unwrap();
        configure_network(Chroot { runner: &runner }, &network).unwrap();
        assert!(
            runner
                .find("/etc/NetworkManager/conf.d/10-tuxsculpt.conf")
                .has_input("servers=9.9.9.9\n")
        );
        assert!(!runner.lines().concat().contains("resolv.conf"));
    }

    #[test]
    fn compressed_swap_is_the_only_zram_device() {
        for (swap, size) in [
            (json!({ "type": "zram", "size": "2G" }), "size0=2048\n"),
            // Half the memory, up to 4 GiB, worked out when the computer starts.
            (json!({ "type": "zram" }), "/proc/meminfo"),
        ] {
            let runner = Recorder::default();
            let swap = serde_json::from_value(swap).unwrap();
            configure_zram(Chroot { runner: &runner }, &swap).unwrap();
            let settings = runner.find("/etc/conf.d/zram-init");
            assert!(settings.has_input("num_devices=1\ntype0=swap\n"));
            assert!(settings.has_input(size), "{size}");
            runner.find("rc-update add zram-init boot");
        }
    }
}
