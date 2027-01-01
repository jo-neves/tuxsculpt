//! The new system's base: packages, files, settings and services.

use std::{fmt::Write as _, num::NonZeroU16};

use super::{chroot::Chroot, init::enable_systemd_only, ufw};
use crate::{
    config::{
        hardware::{Network, NetworkManager},
        security::{Firewall, Security, SshServer},
        storage::{Clock, Swap, SwapKind},
        system::{DistroName, Init, Locale},
        text::{HttpsUrl, Size},
    },
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
    },
    resolve::{DEFAULT_SWAP_FILE_GIB, Resolved},
};

/// The variables of every session.
pub(in crate::exec) const ENVIRONMENT: &str = "/etc/environment";
const SSH_PORT: u16 = 22;
const SWAP_FILE: &str = "/swapfile";
pub(in crate::exec) const PACMAN_LOCK: &str = "/var/lib/pacman/db.lck";
/// Where the config for `pacstrap` goes when the user chose the mirrors.
const PACMAN_CONFIG: &str = "/run/tuxsculpt/pacman.conf";

/// Installs the smallest bootable set of packages, and the files that the next steps need.
pub(in crate::exec) fn bootstrap(
    chroot: Chroot,
    resolved: &Resolved,
    fstab: &str,
    crypttab: &str,
) -> Result<(), Failure> {
    let config = &resolved.config;
    let mirrors = config
        .distro
        .as_ref()
        .and_then(|distro| distro.mirrors.as_ref());
    let servers = mirrors.map(|mirrors| mirror_list(mirrors));
    let options = if let Some(servers) = &servers {
        std::fs::write(PACMAN_CONFIG, pacman_config(servers)).map_err(|error| {
            Failure::problem(
                "file_not_written",
                format!("Couldn't write {PACMAN_CONFIG}: {error}."),
            )
        })?;
        vec!["-C", PACMAN_CONFIG, "-M"]
    } else {
        Vec::new()
    };
    // An earlier try may have been stopped halfway. It leaves a lock, and files that belong to no
    // package yet.
    let lock = format!("{TARGET}{PACMAN_LOCK}");
    let unlock = Cmd::new("rm", ["--force", "--", &lock]);
    chroot.runner.run(&unlock)?;
    let packages = ["-K", TARGET, "base", "--overwrite", "*"];
    let install = Cmd::new("pacstrap", options.into_iter().chain(packages));
    let installed = run_with_retries(chroot.runner, &install);
    // pacstrap leaves it running. Unless someone is signed in, its sockets are in the new system,
    // and then the disk can't be unmounted.
    let keys = format!("{TARGET}/etc/pacman.d/gnupg");
    let agent = Cmd::new("gpgconf", ["--homedir", &keys, "--kill", "all"]);
    let stopped = chroot.runner.run(&agent.must_finish());
    installed?;
    stopped?;
    if let Some(servers) = &servers {
        chroot.write("/etc/pacman.d/mirrorlist", "0644", servers.as_str())?;
    }
    // Administrators use sudo or doas.
    chroot.run("passwd", ["--lock", "root"])?;
    chroot.write("/etc/fstab", "0644", fstab)?;
    if !crypttab.is_empty() {
        chroot.write("/etc/crypttab", "0600", crypttab)?;
    }
    // The kernel package builds the initramfs, so these come first.
    let keymap = config
        .locale
        .as_ref()
        .and_then(|locale| locale.console_keymap.as_deref());
    let keymap = format!("KEYMAP={}\n", keymap.unwrap_or("us"));
    chroot.write("/etc/vconsole.conf", "0644", keymap)?;
    chroot.write(
        "/etc/mkinitcpio.conf.d/tuxsculpt.conf",
        "0644",
        initramfs_hooks(resolved),
    )
}

fn initramfs_hooks(resolved: &Resolved) -> String {
    let is_encrypted = resolved
        .config
        .encryption
        .as_ref()
        .is_some_and(|encryption| encryption.luks == Some(true));
    // What it starts on may need other drivers, so it gets every one.
    let detect = if resolved.starts_elsewhere() {
        ""
    } else {
        "autodetect "
    };
    let combine = if resolved.has("disk.raid") {
        "mdadm_udev "
    } else {
        ""
    };
    let unlock = if is_encrypted { "sd-encrypt " } else { "" };
    let volumes = if resolved.has("disk.lvm") {
        "lvm2 "
    } else {
        ""
    };
    format!(
        "HOOKS=(base systemd {detect}microcode modconf kms keyboard sd-vconsole block {combine}{unlock}{volumes}filesystems fsck)\n"
    )
}

/// Returns the config for `pacstrap`. Packages need a signature, as in Arch's own config. Without
/// `SigLevel`, pacman also accepts unsigned ones.
fn pacman_config(servers: &str) -> String {
    format!(
        "[options]\nArchitecture = auto\nSigLevel = Required DatabaseOptional\n\n[core]\n{servers}\n[extra]\n{servers}"
    )
}

fn mirror_list(mirrors: &[HttpsUrl]) -> String {
    let servers = mirrors.iter().map(|mirror| {
        let mirror = mirror.as_str();
        if mirror.contains("$repo") {
            return format!("Server = {mirror}\n");
        }
        format!("Server = {}/$repo/os/$arch\n", mirror.trim_end_matches('/'))
    });
    servers.collect()
}

/// Removes the lock that `pacman` left behind when the computer lost power while installing. Nothing
/// else installs packages on a new system.
pub(in crate::exec) fn unlock_packages(chroot: Chroot) -> Result<(), Failure> {
    chroot.run("rm", ["--force", "--", PACMAN_LOCK]).map(|_| ())
}

/// Installs packages from the distro. Updates the others too, because Arch doesn't support a
/// system with packages from different days.
pub(in crate::exec) fn install_packages(
    chroot: Chroot,
    packages: &[String],
) -> Result<(), Failure> {
    // Packages that are already installed are installed again, because an interrupted install may
    // not have set them up.
    let pacman = |options: &[&'static str]| {
        let names = packages.iter().map(String::as_str);
        let options = options.iter().copied().chain(["--noconfirm", "--"]);
        Chroot::command("pacman", options.chain(names))
    };
    let download = pacman(&["--sync", "--refresh", "--sysupgrade", "--downloadonly"]);
    run_with_retries(chroot.runner, &download)?;
    // Stopping this part would leave packages that aren't set up, so only the download can be.
    let install = pacman(&["--sync", "--sysupgrade"]).must_finish();
    chroot.runner.run(&install).map(|_| ())
}

pub(in crate::exec) fn configure_locale(
    chroot: Chroot,
    init: Init,
    locale: &Locale,
) -> Result<(), Failure> {
    if let Some(language) = &locale.language {
        let (language, charset) = full_locale(language);
        chroot.write("/etc/locale.gen", "0644", format!("{language} {charset}\n"))?;
        chroot.run("locale-gen", [])?;
        chroot.write("/etc/locale.conf", "0644", format!("LANG={language}\n"))?;
    }
    if let Some(timezone) = &locale.timezone {
        set_timezone(chroot, timezone)?;
    }
    configure_keyboard(chroot, locale)?;
    if locale.ntp == Some(true) {
        enable_systemd_only(chroot, init, &["systemd-timesyncd"])?;
    }
    Ok(())
}

/// Tells the new system whether the hardware clock has local time, as Windows expects, or UTC. Every
/// distro assumes UTC.
pub(in crate::exec) fn configure_clock(
    chroot: Chroot,
    init: Init,
    clock: Option<Clock>,
) -> Result<(), Failure> {
    if clock != Some(Clock::Local) {
        return Ok(());
    }
    chroot.write("/etc/adjtime", "0644", "0.0 0 0.0\n0\nLOCAL\n")?;
    if init != Init::Openrc {
        return Ok(());
    }
    // OpenRC's service doesn't read the file above.
    chroot.write(
        "/etc/conf.d/hwclock",
        "0644",
        "# Written by tuxsculpt.\nclock=\"local\"\n",
    )
}

/// Sets the time zone. Fails with `unknown_timezone` when the new system doesn't have it.
pub(super) fn set_timezone(chroot: Chroot, timezone: &str) -> Result<(), Failure> {
    let file = format!("/usr/share/zoneinfo/{timezone}");
    chroot
        .run("test", ["-f", &file])
        .map_err(|failure| match failure {
            Failure::Cancelled => failure,
            Failure::Problem(_) => Failure::in_config(
                "unknown_timezone",
                format!("There's no time zone named \"{timezone}\"."),
            ),
        })?;
    chroot
        .run(
            "ln",
            ["--symbolic", "--force", "--", &file, "/etc/localtime"],
        )
        .map(|_| ())
}

/// Sets the keyboard layouts of the console and of desktops.
pub(super) fn configure_keyboard(chroot: Chroot, locale: &Locale) -> Result<(), Failure> {
    if locale.console_keymap.is_none() && locale.keyboard_layouts.is_none() {
        return Ok(());
    }
    let keymap = locale.console_keymap.as_deref().unwrap_or("us");
    let mut console = format!("KEYMAP={keymap}\n");
    let layouts = locale.keyboard_layouts.as_ref();
    let layouts = layouts.map(|layouts| layouts.join(","));
    if let Some(layouts) = &layouts {
        let _ = writeln!(console, "XKBLAYOUT={layouts}");
    }
    // The base system has this file too, but a change to an installed system only comes here.
    chroot.write("/etc/vconsole.conf", "0644", console)?;
    layouts.map_or(Ok(()), |layouts| {
        configure_desktop_keyboard(chroot, &layouts)
    })
}

/// Sets the keyboard layouts of desktops only, not the console's.
pub(super) fn configure_desktop_keyboard(chroot: Chroot, layouts: &str) -> Result<(), Failure> {
    let x11 = format!(
        "# Written by tuxsculpt.\nSection \"InputClass\"\n    Identifier \"keyboard\"\n    MatchIsKeyboard \"on\"\n    Option \"XkbLayout\" \"{layouts}\"\nEndSection\n"
    );
    chroot.write("/etc/X11/xorg.conf.d/00-keyboard.conf", "0644", x11)?;
    configure_plasma_keyboard(chroot, layouts)
}

/// Sets Plasma's keyboard layouts, which it reads from no other file.
pub(super) fn configure_plasma_keyboard(chroot: Chroot, layouts: &str) -> Result<(), Failure> {
    let kde = format!("[Layout]\nLayoutList={layouts}\nUse=true\n");
    chroot.write("/etc/xdg/kxkbrc", "0644", kde)
}

/// Adds the character set to a language such as `sr_RS@latin`, where it goes before the `@`. Returns
/// the character set too.
pub(super) fn full_locale(language: &str) -> (String, &str) {
    let (name, modifier) = language
        .find('@')
        .map_or((language, ""), |start| language.split_at(start));
    let (name, charset) = name.split_once('.').unwrap_or((name, "UTF-8"));
    (format!("{name}.{charset}{modifier}"), charset)
}

pub(in crate::exec) fn configure_network(
    chroot: Chroot,
    init: Init,
    network: &Network,
) -> Result<(), Failure> {
    if let Some(hostname) = &network.hostname {
        chroot.write("/etc/hostname", "0644", format!("{}\n", hostname.as_str()))?;
    }
    let dns: Vec<_> = network
        .dns
        .iter()
        .flatten()
        .map(crate::config::text::IpAddress::as_str)
        .collect();
    match network.manager {
        // iwd only connects Wi-Fi, so the wired ports are left to networkd.
        Some(NetworkManager::SystemdNetworkd | NetworkManager::Iwd) => {
            let servers: String = dns.iter().fold(String::new(), |mut lines, server| {
                let _ = writeln!(lines, "DNS={server}");
                lines
            });
            // Virtual interfaces, such as those of containers, also have the type "ether".
            let wired = format!("[Match]\nType=ether\nKind=!*\n\n[Network]\nDHCP=yes\n{servers}");
            chroot.write("/etc/systemd/network/20-wired.network", "0644", wired)?;
            enable_systemd_only(chroot, init, &["systemd-resolved"])?;
            // Outside the chroot, which has this computer's own file mounted there.
            let link = format!("{TARGET}/etc/resolv.conf");
            let stub = "../run/systemd/resolve/stub-resolv.conf";
            let args = [
                "--symbolic",
                "--force",
                "--no-dereference",
                "--",
                stub,
                &link,
            ];
            chroot.runner.run(&Cmd::new("ln", args))?;
        }
        Some(NetworkManager::Networkmanager) if !dns.is_empty() => {
            let servers = format!("[global-dns-domain-*]\nservers={}\n", dns.join(","));
            chroot.write(
                "/etc/NetworkManager/conf.d/10-tuxsculpt.conf",
                "0644",
                servers,
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// Returns the serial ports that the kernel writes to, such as `ttyS0`.
pub(super) fn serial_ports(resolved: &Resolved) -> impl Iterator<Item = &str> {
    let boot = resolved.config.boot.as_ref();
    let parameters = boot.and_then(|boot| boot.kernel_parameters.as_ref());
    parameters
        .into_iter()
        .flatten()
        .filter_map(|parameter| parameter.strip_prefix("console="))
        .filter_map(|console| console.split(',').next())
        .filter(|port| {
            port.starts_with("ttyS") && port.chars().all(|part| part.is_ascii_alphanumeric())
        })
}

/// Returns the name of a serial port in sysvinit's `/etc/inittab`, which takes up to 4 characters.
pub(super) fn sysvinit_id(port: &str) -> &str {
    port.trim_start_matches("tty")
}

/// Adds a line to `/etc/inittab`, or replaces the one with the same `id` from an earlier try.
pub(super) fn set_inittab_line(chroot: Chroot, id: &str, line: &str) -> Result<(), Failure> {
    let remove = format!("/^{id}:/d");
    let add = format!("$a {line}");
    // Added first, because removing the last line would end the script before the new one is added.
    chroot
        .run("sed", ["-i", "-e", &add, "-e", &remove, "/etc/inittab"])
        .map(|_| ())
}

/// Lets programs look up the computer's own name, on distros without another way to.
pub(super) fn write_hosts(chroot: Chroot, hostname: &str) -> Result<(), Failure> {
    let hosts = format!(
        "127.0.0.1 localhost\n127.0.1.1 {hostname}\n::1 localhost ip6-localhost ip6-loopback\n"
    );
    chroot.write("/etc/hosts", "0644", hosts)
}

/// Lets printers answer through firewalld. The priority marks the rule as `tuxsculpt`'s, so that
/// removing it leaves the user's and the distro's own rules alone.
const FIREWALLD_PRINTERS: &str = r#"rule priority="5353" service name="mdns" accept"#;

/// Sets up the SSH server, the firewall and automatic updates. `tor_rules` go after the firewall's
/// own rules, in the same file, so that they're loaded at once.
pub(in crate::exec) fn configure_security(
    chroot: Chroot,
    security: &Security,
    distro: DistroName,
    finds_printers: bool,
    tor_rules: &str,
) -> Result<(), Failure> {
    let ssh = security.ssh.as_ref().filter(|ssh| ssh.enable == Some(true));
    if let Some(ssh) = ssh {
        chroot.write(
            "/etc/ssh/sshd_config.d/10-tuxsculpt.conf",
            "0600",
            ssh_settings(ssh),
        )?;
    }
    if security.firewall == Some(Firewall::Nftables) {
        let rules = match distro {
            DistroName::Fedora => "/etc/sysconfig/nftables.conf",
            DistroName::Alpine => "/etc/nftables.nft",
            DistroName::Gentoo => "/var/lib/nftables/rules-save",
            DistroName::Arch | DistroName::Debian | DistroName::Ubuntu => "/etc/nftables.conf",
        };
        let text = firewall_rules(ssh, finds_printers) + tor_rules;
        chroot.write(rules, "0644", text)?;
        if distro == DistroName::Gentoo {
            // Otherwise its service replaces the rules with the ones in use when it stops.
            let settings = format!(
                "# Written by tuxsculpt.\nNFTABLES_SAVE=\"{rules}\"\nSAVE_OPTIONS=\"-n\"\nSAVE_ON_STOP=\"no\"\n"
            );
            chroot.write("/etc/conf.d/nftables", "0644", settings)?;
        }
    }
    if security.firewall == Some(Firewall::Ufw) {
        // It already lets printers answer.
        ufw::configure(chroot, ssh.map(ssh_port))?;
    }
    if security.firewall == Some(Firewall::Firewalld) {
        let option = if finds_printers { "add" } else { "remove" };
        let option = format!("--{option}-rich-rule={FIREWALLD_PRINTERS}");
        // Works without firewalld running, as while installing. Succeeds when there's nothing to do.
        chroot.run("firewall-offline-cmd", [option.as_str()])?;
    }
    if security.automatic_updates == Some(true) && distro == DistroName::Fedora {
        // Without this, it only downloads them. Debian's and Ubuntu's package installs them.
        let settings = "# Written by tuxsculpt.\n[commands]\napply_updates = yes\n";
        chroot.write("/etc/dnf/automatic.conf", "0644", settings)?;
    }
    Ok(())
}

fn ssh_settings(ssh: &SshServer) -> String {
    let answer = |allowed| if allowed { "yes" } else { "no" };
    let mut settings = "# Written by tuxsculpt.\n".to_owned();
    if let Some(port) = ssh.port {
        let _ = writeln!(settings, "Port {port}");
    }
    if let Some(allowed) = ssh.password_login {
        let _ = writeln!(settings, "PasswordAuthentication {}", answer(allowed));
        // It also asks for passwords, through PAM.
        let _ = writeln!(settings, "KbdInteractiveAuthentication {}", answer(allowed));
    }
    if let Some(allowed) = ssh.root_login {
        let _ = writeln!(settings, "PermitRootLogin {}", answer(allowed));
    }
    settings
}

/// Returns the port of the SSH server.
pub(super) fn ssh_port(ssh: &SshServer) -> u16 {
    ssh.port.map_or(SSH_PORT, NonZeroU16::get)
}

/// Blocks every connection from outside, except to the SSH server, from printers that answer, and to
/// ports that containers publish. Docker's and Podman's own rules can't let their traffic through,
/// because a packet that any chain drops is dropped. Podman's containers also ask this computer for
/// each other's addresses.
fn firewall_rules(ssh: Option<&SshServer>, finds_printers: bool) -> String {
    let ssh = ssh.map_or_default(|ssh| {
        let port = ssh_port(ssh);
        format!("    tcp dport {port} accept\n")
    });
    let printers = if finds_printers {
        "    ip daddr 224.0.0.251 udp dport 5353 accept\n    ip6 daddr ff02::fb udp dport 5353 accept\n"
    } else {
        ""
    };
    format!(
        "#!/usr/bin/nft -f\n\
         # Written by tuxsculpt.\n\
         flush ruleset\n\n\
         table inet filter {{\n  \
         chain input {{\n    \
         type filter hook input priority filter; policy drop;\n    \
         ct state invalid drop\n    \
         ct state established,related accept\n    \
         iif lo accept\n    \
         meta l4proto {{ icmp, ipv6-icmp }} accept\n    \
         udp dport dhcpv6-client accept\n\
         {ssh}{printers}    \
         iifname \"podman*\" meta l4proto {{ tcp, udp }} th dport 53 accept\n  }}\n  \
         chain forward {{\n    \
         type filter hook forward priority filter; policy drop;\n    \
         ct state established,related accept\n    \
         iifname \"docker0\" accept\n    \
         iifname \"br-*\" accept\n    \
         iifname \"podman*\" accept\n    \
         ct status dnat accept\n  }}\n}}\n"
    )
}

/// Sets up swap that isn't a partition.
pub(in crate::exec) fn configure_swap(
    chroot: Chroot,
    swap: &Swap,
    is_btrfs: bool,
) -> Result<(), Failure> {
    match swap.kind {
        Some(SwapKind::File) => {
            let default = Size::from_gib(DEFAULT_SWAP_FILE_GIB);
            let size = swap.size.as_ref().unwrap_or(&default);
            // Left behind by an interrupted install. btrfs doesn't replace it.
            chroot.run("rm", ["--force", "--", SWAP_FILE])?;
            if is_btrfs {
                let size = size.as_str();
                let args = ["filesystem", "mkswapfile", "--size", size, "--", SWAP_FILE];
                return chroot.run("btrfs", args).map(|_| ());
            }
            // The mkswap of Debian 12 and Ubuntu 24.04 can't create the file. "fallocate" could leave
            // holes on some filesystems, and swap can't have any.
            let target = format!("of={SWAP_FILE}");
            let count = format!("count={}", size.bytes().div_ceil(1 << 20));
            chroot.run(
                "dd",
                ["if=/dev/zero", &target, "bs=1M", &count, "conv=fsync"],
            )?;
            chroot.run("chmod", ["0600", "--", SWAP_FILE])?;
            chroot.run("mkswap", ["--", SWAP_FILE]).map(|_| ())
        }
        Some(SwapKind::Zram) => {
            let size = swap.size.as_ref().map_or_else(
                || "min(ram / 2, 4096)".to_owned(),
                |size| (size.bytes() >> 20).to_string(),
            );
            let settings = format!("[zram0]\nzram-size = {size}\n");
            chroot.write("/etc/systemd/zram-generator.conf", "0644", settings)
        }
        Some(SwapKind::None | SwapKind::Partition) | None => Ok(()),
    }
}

/// Returns the line that turns on a swap file, for `/etc/fstab`.
pub(in crate::exec) fn swap_file_entry(swap: Option<&Swap>) -> String {
    let is_file = swap.is_some_and(|swap| swap.kind == Some(SwapKind::File));
    if is_file {
        format!("{SWAP_FILE} none swap defaults 0 0\n")
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn chroot(runner: &Recorder) -> Chroot<'_> {
        Chroot { runner }
    }

    #[test]
    fn files_are_written_from_inside_the_new_system() {
        let runner = Recorder::default();
        chroot(&runner)
            .write("/etc/hostname", "0644", "web-1\n")
            .unwrap();
        let command = runner.find("/etc/hostname");
        assert_eq!(
            command.to_string(),
            format!(
                "arch-chroot {TARGET} install -D --owner root --mode 0644 -- /dev/stdin /etc/hostname"
            )
        );
        assert!(command.has_input("web-1\n"));
    }

    #[test]
    fn nothing_from_pacstrap_keeps_the_disk_in_use() {
        let stop = "gpgconf --homedir /run/tuxsculpt/target/etc/pacman.d/gnupg --kill all";
        let resolved = resolved(&json!({}));
        for runner in [Recorder::default(), Recorder::default().fail("pacstrap")] {
            let _ = bootstrap(chroot(&runner), &resolved, "FSTAB", "");
            runner.find(stop);
        }
    }

    #[test]
    fn the_base_system_locks_root_and_has_its_startup_files() {
        let runner = Recorder::default();
        let resolved = resolved(
            &json!({ "encryption": { "luks": true }, "locale": { "console_keymap": "pt-latin9" } }),
        );
        bootstrap(chroot(&runner), &resolved, "FSTAB", "").unwrap();
        runner.find(&format!("rm --force -- {TARGET}{PACMAN_LOCK}"));
        runner.find(&format!("pacstrap -K {TARGET} base --overwrite *"));
        runner.find("passwd --lock root");
        assert!(runner.find("/etc/fstab").has_input("FSTAB"));
        assert!(
            runner
                .find("/etc/vconsole.conf")
                .has_input("KEYMAP=pt-latin9\n")
        );
        let hooks = runner.find("mkinitcpio.conf.d");
        assert!(hooks.has_input("block sd-encrypt filesystems"));
        assert!(hooks.has_input("autodetect"));
    }

    #[test]
    fn images_start_on_any_computer() {
        let runner = Recorder::default();
        let resolved = resolved(
            &json!({ "disk": { "target": "image", "image": { "path": "x", "size": "8G" } } }),
        );
        bootstrap(chroot(&runner), &resolved, "", "").unwrap();
        assert!(!runner.find("mkinitcpio.conf.d").has_input("autodetect"));
    }

    #[test]
    fn chosen_mirrors_are_used_now_and_later() {
        let mirrors: Vec<HttpsUrl> = serde_json::from_value(json!([
            "https://a.example/arch/",
            "https://b.example/$repo/os/$arch"
        ]))
        .unwrap();
        assert_eq!(
            mirror_list(&mirrors),
            "Server = https://a.example/arch/$repo/os/$arch\nServer = https://b.example/$repo/os/$arch\n"
        );
    }

    #[test]
    fn packages_from_chosen_mirrors_need_a_signature() {
        let config = pacman_config("Server = https://a.example\n");
        let options = config.split("[core]").next().unwrap();
        assert!(
            options.contains("\nSigLevel = Required DatabaseOptional\n"),
            "{config}"
        );
    }

    #[test]
    fn the_character_set_goes_before_the_modifier() {
        for (language, expected) in [
            ("pt_PT", ("pt_PT.UTF-8", "UTF-8")),
            ("de_DE.ISO-8859-1", ("de_DE.ISO-8859-1", "ISO-8859-1")),
            ("sr_RS@latin", ("sr_RS.UTF-8@latin", "UTF-8")),
            ("ca_ES.UTF-8@valencia", ("ca_ES.UTF-8@valencia", "UTF-8")),
        ] {
            let (locale, charset) = full_locale(language);
            assert_eq!((locale.as_str(), charset), expected);
        }
    }

    #[test]
    fn language_and_time_zone_are_set() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(
            json!({ "language": "pt_PT.UTF-8", "timezone": "Europe/Lisbon", "ntp": true }),
        )
        .unwrap();
        configure_locale(chroot(&runner), Init::Systemd, &locale).unwrap();
        assert!(
            runner
                .find("/etc/locale.gen")
                .has_input("pt_PT.UTF-8 UTF-8\n")
        );
        assert!(
            runner
                .find("/etc/locale.conf")
                .has_input("LANG=pt_PT.UTF-8\n")
        );
        runner.find("ln --symbolic --force -- /usr/share/zoneinfo/Europe/Lisbon /etc/localtime");
        runner.find("systemctl enable -- systemd-timesyncd");
    }

    #[test]
    fn the_clock_matches_windows_only_when_asked() {
        let runner = Recorder::default();
        for clock in [None, Some(Clock::Utc)] {
            configure_clock(chroot(&runner), Init::Systemd, clock).unwrap();
        }
        assert_eq!(runner.lines(), [""; 0]);
        configure_clock(chroot(&runner), Init::Systemd, Some(Clock::Local)).unwrap();
        assert!(runner.find("/etc/adjtime").has_input("\nLOCAL\n"));
        assert!(!runner.lines().concat().contains("hwclock"));
        configure_clock(chroot(&runner), Init::Openrc, Some(Clock::Local)).unwrap();
        assert!(
            runner
                .find("/etc/conf.d/hwclock")
                .has_input("clock=\"local\"\n")
        );
    }

    #[test]
    fn a_console_keymap_works_without_keyboard_layouts() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({ "console_keymap": "pt-latin1" })).unwrap();
        configure_locale(chroot(&runner), Init::Systemd, &locale).unwrap();
        let console = runner.find("/etc/vconsole.conf");
        assert!(console.has_input("KEYMAP=pt-latin1\n") && !console.has_input("XKBLAYOUT"));
        assert!(!runner.lines().concat().contains("00-keyboard.conf"));
    }

    #[test]
    fn keyboard_layouts_reach_every_desktop() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(
            json!({ "console_keymap": "pt-latin1", "keyboard_layouts": ["pt", "us"] }),
        )
        .unwrap();
        configure_locale(chroot(&runner), Init::Systemd, &locale).unwrap();
        let console = runner.find("/etc/vconsole.conf");
        assert!(console.has_input("KEYMAP=pt-latin1\nXKBLAYOUT=pt,us\n"));
        assert!(
            runner
                .find("00-keyboard.conf")
                .has_input("\"XkbLayout\" \"pt,us\"")
        );
        assert!(
            runner
                .find("/etc/xdg/kxkbrc")
                .has_input("LayoutList=pt,us\n")
        );
    }

    #[test]
    fn an_unknown_time_zone_is_a_problem() {
        let runner = Recorder::default().fail("test -f");
        let locale = serde_json::from_value(json!({ "timezone": "Europe/Lisboa" })).unwrap();
        assert!(configure_locale(chroot(&runner), Init::Systemd, &locale).is_err());
    }

    #[test]
    fn networkd_gets_an_address_automatically() {
        let runner = Recorder::default();
        let network = serde_json::from_value(
            json!({ "hostname": "web-1", "manager": "systemd-networkd", "dns": ["9.9.9.9"] }),
        )
        .unwrap();
        configure_network(chroot(&runner), Init::Systemd, &network).unwrap();
        assert!(runner.find("/etc/hostname").has_input("web-1\n"));
        let wired = runner.find("20-wired.network");
        assert!(wired.has_input("DHCP=yes\nDNS=9.9.9.9\n"));
        runner.find("systemctl enable -- systemd-resolved");
        // Outside the chroot, which has this computer's own file mounted there.
        runner.find(&format!("ln --symbolic --force --no-dereference -- ../run/systemd/resolve/stub-resolv.conf {TARGET}/etc/resolv.conf"));
    }

    #[test]
    fn the_firewall_lets_ssh_in() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables", "ssh": { "enable": true, "port": 2222, "password_login": false, "root_login": false } })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Arch, false, "").unwrap();
        assert!(
            runner
                .find("/etc/nftables.conf")
                .has_input("tcp dport 2222 accept")
        );
        let ssh = runner.find("sshd_config.d");
        for line in [
            "Port 2222\n",
            "PasswordAuthentication no\n",
            "PermitRootLogin no\n",
        ] {
            assert!(ssh.has_input(line), "{line}");
        }
    }

    #[test]
    fn rules_for_tor_go_after_the_others() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        let distro = DistroName::Debian;
        configure_security(
            chroot(&runner),
            &security,
            distro,
            false,
            "table inet tor {}\n",
        )
        .unwrap();
        assert!(
            runner
                .find("/etc/nftables.conf")
                .has_input("}\n}\ntable inet tor {}\n")
        );
    }

    #[test]
    fn printers_can_answer_through_the_firewall() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Debian, true, "").unwrap();
        let rules = runner.find("/etc/nftables.conf");
        assert!(rules.has_input("ip daddr 224.0.0.251 udp dport 5353 accept\n"));
        assert!(!rules.has_input("tcp dport"));
    }

    /// Fedora's own rules can already have the service, so only this rule may go.
    #[test]
    fn firewalld_only_lets_printers_answer_while_they_are_looked_for() {
        let security: Security =
            serde_json::from_value(json!({ "firewall": "firewalld" })).unwrap();
        for (finds_printers, option) in [(true, "--add-rich-rule"), (false, "--remove-rich-rule")] {
            let runner = Recorder::default();
            let distro = DistroName::Fedora;
            configure_security(chroot(&runner), &security, distro, finds_printers, "").unwrap();
            let rule = r#"rule priority="5353" service name="mdns" accept"#;
            let command = runner.find("firewall-offline-cmd");
            let (_, args, _) = command.parts();
            assert_eq!(args.last(), Some(&format!("{option}={rule}").as_str()));
            assert_eq!(runner.lines().len(), 1);
        }
    }

    #[test]
    fn ufw_lets_in_the_port_of_the_ssh_server() {
        let runner = Recorder::default();
        let security = serde_json::from_value(
            json!({ "firewall": "ufw", "ssh": { "enable": true, "port": 2222 } }),
        );
        configure_security(
            chroot(&runner),
            &security.unwrap(),
            DistroName::Debian,
            false,
            "",
        )
        .unwrap();
        runner.find("ufw allow 2222/tcp comment tuxsculpt");
        assert!(!runner.lines().concat().contains("nftables"));
    }

    #[test]
    fn fedora_installs_its_updates_by_itself() {
        let runner = Recorder::default();
        let security: Security =
            serde_json::from_value(json!({ "automatic_updates": true })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Fedora, false, "").unwrap();
        let settings = runner.find("/etc/dnf/automatic.conf");
        assert!(settings.has_input("[commands]\napply_updates = yes\n"));
        let runner = Recorder::default();
        configure_security(chroot(&runner), &security, DistroName::Debian, false, "").unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn a_console_line_is_added_before_the_old_one_is_removed() {
        let runner = Recorder::default();
        set_inittab_line(chroot(&runner), "ttyS0", "ttyS0::respawn:getty").unwrap();
        runner.find(r#"sed -i -e "$a ttyS0::respawn:getty" -e /^ttyS0:/d /etc/inittab"#);
    }

    #[test]
    fn without_ssh_the_firewall_stays_closed() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Arch, false, "").unwrap();
        assert!(!runner.find("/etc/nftables.conf").has_input("tcp dport"));
        assert!(!runner.lines().concat().contains("sshd_config.d"));
    }

    #[test]
    fn packages_are_options_safe() {
        let runner = Recorder::default();
        install_packages(chroot(&runner), &["linux".to_owned(), "vim".to_owned()]).unwrap();
        let download = runner.find("--downloadonly").to_string();
        assert!(download.ends_with("-- linux vim"), "{download}");
        assert!(runner.find("--downloadonly").can_be_stopped());
        let install = runner.find("pacman --sync --sysupgrade --noconfirm -- linux vim");
        assert!(!install.can_be_stopped());
    }

    #[test]
    fn swap_files_and_compressed_swap() {
        let runner = Recorder::default();
        let swap = |value| serde_json::from_value::<Swap>(value).unwrap();
        configure_swap(
            chroot(&runner),
            &swap(json!({ "type": "file", "size": "2G" })),
            false,
        )
        .unwrap();
        let lines = runner.lines();
        let steps = [
            "rm --force -- /swapfile",
            "dd if=/dev/zero of=/swapfile bs=1M count=2048 conv=fsync",
            "chmod 0600 -- /swapfile",
            "mkswap -- /swapfile",
        ]
        .map(|step| lines.iter().position(|line| line.contains(step)));
        assert!(steps[0].is_some() && steps.is_sorted(), "{lines:?}");
        configure_swap(
            chroot(&runner),
            &swap(json!({ "type": "file", "size": "2G" })),
            true,
        )
        .unwrap();
        let lines = runner.lines();
        let position = |text: &str| lines.iter().rposition(|line| line.contains(text));
        let created = position("btrfs filesystem mkswapfile --size 2G -- /swapfile");
        // An interrupted install may have left one, which btrfs doesn't replace.
        assert!(position("rm --force -- /swapfile") < created, "{lines:?}");
        configure_swap(
            chroot(&runner),
            &swap(json!({ "type": "zram", "size": "2G" })),
            false,
        )
        .unwrap();
        assert!(
            runner
                .find("zram-generator.conf")
                .has_input("zram-size = 2048\n")
        );
    }

    #[test]
    fn fedora_reads_its_firewall_rules_elsewhere() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Fedora, false, "").unwrap();
        runner.find("/etc/sysconfig/nftables.conf");
    }

    #[test]
    fn the_firewall_lets_containers_connect() {
        let rules = firewall_rules(None, false);
        let (input, forward) = rules.split_once("chain forward").unwrap();
        let names = "    iifname \"podman*\" meta l4proto { tcp, udp } th dport 53 accept\n";
        assert!(input.contains(names), "{rules}");
        for rule in [
            "policy drop;\n",
            "ct state established,related accept\n",
            "iifname \"docker0\" accept\n",
            "iifname \"br-*\" accept\n",
            "iifname \"podman*\" accept\n",
            "ct status dnat accept\n",
        ] {
            assert!(forward.contains(rule), "{rule}: {rules}");
        }
    }

    #[test]
    fn gentoo_keeps_the_firewall_rules_that_were_written() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Gentoo, false, "").unwrap();
        runner.find("/var/lib/nftables/rules-save");
        let service = runner.find("/etc/conf.d/nftables");
        assert!(service.has_input("SAVE_ON_STOP=\"no\"\n"));
        // The file replaces the package's, and the service doesn't start without this.
        assert!(service.has_input("NFTABLES_SAVE=\"/var/lib/nftables/rules-save\"\n"));
    }

    #[test]
    fn alpine_reads_its_firewall_rules_elsewhere() {
        let runner = Recorder::default();
        let security = serde_json::from_value(json!({ "firewall": "nftables" })).unwrap();
        configure_security(chroot(&runner), &security, DistroName::Alpine, false, "").unwrap();
        runner.find("/etc/nftables.nft");
    }
}
