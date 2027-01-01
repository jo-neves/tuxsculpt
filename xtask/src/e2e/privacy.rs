//! Installs systems with the privacy options in virtual machines, and checks that nothing gets past
//! Tor. For that, it also reads everything that the machine sent, from its start.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    AGREE, LABEL, PASSWORD, USER, build, contains, folder, is_unmounted, new_disk, prepare,
    secrets, share_login, step,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm, WAITS_FOR_TOR},
    write,
};

const DISK_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MEMORY: &str = "4G";
/// What QEMU's own network card addresses start with. The rest is made up by the system.
const OWN_ADDRESS: &str = "52:54:00";
/// What the addresses of QEMU's router start with. Its packets aren't from the machine.
const ROUTER: [[u8; 2]; 2] = [[0x52, 0x55], [0x52, 0x56]];

/// A system to install and check.
struct System {
    name: &'static str,
    distro: &'static str,
    config: Value,
    /// Commands that have to work, as the user.
    checks: &'static [&'static str],
}

impl System {
    /// Returns whether everything has to go through Tor.
    fn uses_only_tor(&self) -> bool {
        self.config["privacy"]["tor"] == "tor-system"
    }
}

/// What has to hold when everything goes through Tor. Root's traffic is no exception.
const ONLY_TOR: [&str; 7] = [
    "sudo curl --silent --max-time 60 https://check.torproject.org/api/ip | grep '\"IsTor\":true'",
    "! ping -c 1 -W 3 9.9.9.9",
    "! sudo bash -c 'echo x > /dev/udp/9.9.9.9/123'",
    "! curl -6 --silent --max-time 5 https://check.torproject.org",
    "! curl --silent --max-time 5 http://10.0.2.2",
    // Programs open onion sites through Tor's proxy, because resolvers refuse their names.
    "curl --silent --head --max-time 90 --socks5-hostname 127.0.0.1:9050 http://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion | grep HTTP",
    "sudo nft list table inet tor",
];

fn systems() -> [System; 4] {
    [
        System {
            name: "arch-tor",
            distro: "arch",
            config: json!({
                "disk": { "filesystem": "btrfs", "swap": { "type": "partition", "size": "1G" } },
                "network": { "manager": "systemd-networkd" },
                "privacy": {
                    "tor": "tor-system",
                    "randomize_mac": true,
                    "randomize_hostname": true,
                    "amnesic": { "home": "session-user", "swap": "random-key", "volatile_journal": true },
                },
            }),
            checks: &[
                "grep dm- /proc/swaps",
                "sudo cryptsetup status /dev/mapper/swap | grep PLAIN",
                "hostname=$(cat /proc/sys/kernel/hostname); echo $hostname | grep '^desktop-' && getent hosts $hostname",
                "! sudo find /var/log/journal -name '*.journal*' | grep .",
                // A real session, as when they sign in.
                "sudo systemd-run --quiet --wait --pipe --property PAMName=login --uid amnesic \
                 sh -ec 'findmnt /home/amnesic | grep tmpfs; echo x > /home/amnesic/secret; echo x > /tmp/secret; test -e /home/amnesic/.bashrc'",
                "timeout 60 sh -c 'while findmnt /home/amnesic; do sleep 1; done'",
                "sudo sh -c '! test -e /home/amnesic/secret && ! test -e /tmp/secret'",
            ],
        },
        System {
            name: "ubuntu-tor",
            distro: "ubuntu",
            config: json!({
                "network": { "manager": "networkmanager" },
                "privacy": { "tor": "tor-system", "randomize_mac": true, "randomize_hostname": true },
            }),
            checks: &["cat /proc/sys/kernel/hostname | grep '^desktop-'"],
        },
        System {
            name: "alpine-tor",
            distro: "alpine",
            config: json!({
                "init": "openrc",
                "network": { "manager": "networkmanager" },
                "privacy": { "tor": "tor-system", "randomize_mac": true },
            }),
            checks: &[],
        },
        System {
            name: "fedora-tor-apps",
            distro: "fedora",
            config: json!({
                "network": { "manager": "networkmanager" },
                "apps": { "catalog": ["mpv", "neovim"] },
                "privacy": {
                    "tor": "tor-apps",
                    "tor_apps": ["mpv"],
                    "randomize_mac": true,
                    "randomize_hostname": true,
                    "amnesic": { "home": "tmpfs", "swap": "disabled", "volatile_journal": true },
                },
            }),
            checks: &[
                "test \"$(getenforce)\" = Enforcing",
                "curl --silent --max-time 60 https://check.torproject.org/api/ip | grep '\"IsTor\":false'",
                "tuxsculpt-tor curl --silent --max-time 60 https://check.torproject.org/api/ip | grep '\"IsTor\":true'",
                "! tuxsculpt-tor ping -c 1 -W 3 9.9.9.9",
                "! tuxsculpt-tor bash -c 'echo x > /dev/udp/9.9.9.9/123'",
                "command -v mpv | grep /usr/local/bin/mpv && mpv --version",
                "grep tuxsculpt-tor ~/.local/share/applications/mpv.desktop",
                // Left behind by an earlier check, unless the restart forgot it.
                "test ! -e ~/forgotten",
                "findmnt /home | grep overlay && echo x > ~/forgotten && test -s ~/forgotten",
                "cat /proc/sys/kernel/hostname | grep '^desktop-'",
                "! sudo find /var/log/journal -name '*.journal*' | grep .",
                "test -z \"$(cat /proc/swaps | tail -n +2)\"",
                "! sudo journalctl --boot --no-pager | grep 'avc:  denied'",
                "sudo systemctl stop tor && ! tuxsculpt-tor curl --silent --max-time 5 http://1.1.1.1",
                "curl --silent --max-time 20 http://1.1.1.1",
            ],
        },
    ]
}

/// Returns the config of a system, with what every one needs.
fn config_for(system: &System) -> Value {
    let is_alpine = system.distro == "alpine";
    let mut config = json!({
        "distro": { "name": system.distro },
        "disk": {
            "target": format!("/dev/disk/by-id/virtio-{}", system.name),
            "filesystem": "ext4",
        },
        "boot": {
            "loader": "grub",
            "timeout_seconds": 1,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "locale": { "language": "en_US", "timezone": "UTC" },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
            // Alpine's own shell doesn't tell the console when it's ready.
            "login_shell": is_alpine.then_some("bash"),
        }] },
        "apps": { "catalog": ["neovim"], "custom": {} },
    });
    // `curl` isn't on every distro from the start.
    let manager = match system.distro {
        "alpine" => "apk",
        "arch" => "pacman",
        "fedora" => "dnf",
        _ => "apt",
    };
    config["apps"]["custom"][manager] = json!(["curl"]);
    merge(&mut config, &system.config);
    config
}

/// Adds the values in `changes` to `config`, and replaces the ones that both have.
fn merge(config: &mut Value, changes: &Value) {
    let (Value::Object(own), Value::Object(added)) = (&mut *config, changes) else {
        *config = changes.clone();
        return;
    };
    for (name, value) in added {
        merge(own.entry(name.as_str()).or_insert(Value::Null), value);
    }
}

/// Returns the systems in `names`, or all of them. Refuses a misspelled name, which would otherwise
/// check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<System>, String> {
    let systems = systems();
    let is_known = |name: &&str| systems.iter().any(|system| system.name == *name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no system named \"{name}\"."));
    }
    Ok(systems
        .into_iter()
        .filter(|system| names.is_empty() || names.contains(&system.name))
        .collect())
}

fn disk(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.img"))
}

/// Returns the name of the live system that installs a system, whose boot entries it keeps.
fn live_name(system: &System) -> String {
    format!("live-{}", system.name)
}

/// Installs the systems in `names`, or all of them, and checks them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared)
        .map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    share_login(&shared)?;
    for system in &systems {
        let name = system.name;
        let text = format!("{:#}\n", config_for(system));
        write(&shared.join(format!("{name}.json")), &text)?;
        new_disk(&disk(&root, name), DISK_BYTES)?;
        let setup = Setup {
            name: &live_name(system),
            firmware: Firmware::Uefi,
            same_computer_as: None,
            iso: Some(iso),
            network_start: None,
            shared: Some((&shared, LABEL)),
            usb_stick: None,
            usb_disk: None,
            has_sata: false,
            disks: &[disk(&root, name)],
            has_graphics: false,
            saves_traffic: false,
            tpm2: None,
            memory: MEMORY,
        };
        step(&format!("Installing: {name}"));
        let mut live = Vm::start(&root, &setup)?;
        live.log_in("root", None)?;
        prepare(&mut live)?;
        // The debug build takes much of the live system's space in memory, and tools need some too.
        live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
        let result = live.run(&format!(
            "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
            secrets()
        ));
        // The folder is a read-only copy, so this goes to the console's log instead.
        if result.is_err()
            && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
        {
            step(&log);
        }
        result?;
        is_unmounted(&mut live)?;
        live.power_off()?;
    }
    check(names)
}

/// Starts the systems that the last run installed, and checks them.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    let root = folder();
    for system in chosen(names)? {
        starts(&root, &system)?;
    }
    Ok("Every system keeps its privacy.".to_owned())
}

/// Starts an installed system, signs in and checks it.
fn starts(root: &Path, system: &System) -> Result<(), String> {
    step(&format!("Checking the installed system: {}", system.name));
    let name = format!("start-{}", system.name);
    let setup = Setup {
        name: &name,
        firmware: Firmware::Uefi,
        same_computer_as: Some(&live_name(system)),
        iso: None,
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        disks: &[disk(root, system.name)],
        has_graphics: false,
        saves_traffic: true,
        tpm2: None,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let result = works(&mut vm, system);
    let reasons = "sudo journalctl --boot --no-pager --priority warning | tail -n 60; \
                   sudo tail -n 60 /var/log/messages; sudo nft list ruleset; ip address; true";
    if result.is_err()
        && let Ok(log) = vm.run(reasons)
    {
        step(&log);
    }
    result?;
    vm.power_off()?;
    if !system.uses_only_tor() {
        return Ok(());
    }
    let traffic = std::fs::read(root.join(format!("{name}.pcap")))
        .map_err(|error| format!("Couldn't read what the machine sent: {error}."))?;
    let leaks = leaks(&traffic)?;
    if leaks.is_empty() {
        return Ok(());
    }
    Err(format!("These packets got past Tor:\n{}", leaks.join("\n")))
}

fn works(vm: &mut Vm, system: &System) -> Result<(), String> {
    if system.distro == "alpine" {
        vm.run("for level in sysinit boot default; do rc-status $level; done > services.txt; cat services.txt; ! grep -E 'stopped|crashed|inactive' services.txt")?;
    } else {
        let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
        contains(&state, "running")?;
    }
    vm.run(WAITS_FOR_TOR)?;
    vm.run(LOOKS_UP_NAMES)?;
    vm.run(&format!(
        "! grep '^{OWN_ADDRESS}' /sys/class/net/e*/address"
    ))?;
    if system.uses_only_tor() {
        for check in ONLY_TOR {
            vm.run(check)?;
        }
    }
    for check in system.checks {
        vm.run(check)?;
    }
    if !system.uses_only_tor() {
        return Ok(());
    }
    // Nothing falls back to a direct connection.
    vm.run("sudo sh -c 'systemctl stop tor 2> /dev/null || rc-service tor stop'")?;
    vm.run("! sudo curl --silent --max-time 8 http://1.1.1.1")?;
    Ok(())
}

/// Lists the packets in a capture that don't belong to Tor or to joining the network. Tor itself
/// only uses TCP here, so a direct TCP connection isn't found, except to look up a name.
fn leaks(capture: &[u8]) -> Result<Vec<String>, String> {
    const HEADER: usize = 24;
    const RECORD: usize = 16;
    let mut rest = capture.get(HEADER..).ok_or("The capture is empty.")?;
    let mut found = Vec::new();
    let mut packets = 0;
    while let Some((record, after)) = rest.split_at_checked(RECORD) {
        let length = u32::from_le_bytes([record[8], record[9], record[10], record[11]]);
        // The last packet is cut off when the machine turns off in the middle of it.
        let Some((packet, after)) = after.split_at_checked(length as usize) else {
            break;
        };
        rest = after;
        packets += 1;
        found.extend(leak(packet));
    }
    if packets == 0 {
        return Err("The capture is empty.".to_owned());
    }
    Ok(found)
}

/// Describes a packet from the machine that shouldn't have been sent.
fn leak(packet: &[u8]) -> Option<String> {
    const DHCP_SERVER: u16 = 67;
    const DHCPV6_SERVER: u16 = 547;
    let sender = packet.get(6..8)?;
    if ROUTER.iter().any(|router| router == sender) {
        return None;
    }
    let port = |start: usize| {
        let bytes = packet.get(start + 2..start + 4)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    };
    match packet.get(12..14)? {
        // IPv4: the protocol, and where it's going.
        [0x08, 0x00] => {
            let start = 14 + usize::from(packet.get(14)? & 0x0f) * 4;
            let protocol = *packet.get(23)?;
            let is_expected = match protocol {
                // Joining groups on the local network says nothing about the traffic.
                2 => true,
                6 => port(start) != Some(53),
                17 => port(start) == Some(DHCP_SERVER),
                _ => false,
            };
            let to = packet.get(30..34)?;
            (!is_expected).then(|| format!("protocol {protocol} to {to:?}, port {:?}", port(start)))
        }
        // IPv6: only what finds the router and other computers.
        [0x86, 0xdd] => {
            let protocol = *packet.get(20)?;
            let is_expected = match protocol {
                0 => true,
                17 => port(54) == Some(DHCPV6_SERVER),
                58 => (133..=136).contains(packet.get(54)?),
                _ => false,
            };
            let to = packet.get(38..54)?;
            (!is_expected).then(|| format!("IPv6 protocol {protocol} to {to:02x?}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns an IPv4 packet from the machine.
    fn packet(protocol: u8, port: u16) -> Vec<u8> {
        let mut packet = vec![0; 42];
        packet[6..12].copy_from_slice(&[0x02, 1, 2, 3, 4, 5]);
        packet[12..14].copy_from_slice(&[0x08, 0x00]);
        packet[14] = 0x45;
        packet[23] = protocol;
        packet[30..34].copy_from_slice(&[9, 9, 9, 9]);
        packet[36..38].copy_from_slice(&port.to_be_bytes());
        packet
    }

    #[test]
    fn only_tor_and_joining_the_network_are_expected() {
        for (protocol, port, is_leak) in [
            (6, 443, false),
            (6, 53, true),
            (17, 67, false),
            (17, 53, true),
            (17, 123, true),
            (1, 0, true),
        ] {
            let found = leak(&packet(protocol, port));
            assert_eq!(found.is_some(), is_leak, "{protocol} {port}");
        }
        let mut answer = packet(17, 53);
        answer[6..8].copy_from_slice(&ROUTER[0]);
        assert_eq!(leak(&answer), None);
    }

    #[test]
    fn every_packet_in_a_capture_is_read() {
        let mut capture = vec![0; 24];
        for packet in [packet(6, 443), packet(17, 53), packet(1, 0)] {
            let mut record = [0; 16];
            record[8] = u8::try_from(packet.len()).unwrap();
            capture.extend(record);
            capture.extend(packet);
        }
        assert_eq!(leaks(&capture).unwrap().len(), 2);
        assert!(leaks(&[0; 24]).is_err());
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for system in systems() {
            let parsed: Result<tuxsculpt::config::Config, _> =
                serde_json::from_value(config_for(&system));
            assert!(parsed.is_ok(), "{}: {parsed:?}", system.name);
            // The virtual disks cut longer names off.
            assert!(system.name.len() <= 20, "{}", system.name);
        }
    }

    #[test]
    fn a_misspelled_name_is_refused() {
        assert!(chosen(&["arch-tor"]).is_ok());
        assert!(chosen(&["arch-tro"]).is_err());
    }
}
