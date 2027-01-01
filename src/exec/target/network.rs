//! Fixed addresses, Wi-Fi networks and VPNs of the new system.

use std::{fmt::Write as _, fs, net::IpAddr};

use super::{
    chroot::Chroot,
    environment::{self, quoted},
};
use crate::{
    config::{
        hardware::{Network, NetworkInterface, NetworkManager, Vpn, VpnKind, Wifi},
        system::{DistroName, Init},
    },
    exec::Failure,
    readiness::{Secrets, proxy},
    text::address,
};

/// Where `NetworkManager` keeps its connections.
const CONNECTIONS: &str = "/etc/NetworkManager/system-connections";
/// Only root can read a file with a password.
const PRIVATE: &str = "0600";
const WRITTEN_BY: &str = "# Written by tuxsculpt.\n";

/// Writes what the network manager has to know besides the computer's name and DNS servers.
pub(super) fn configure(
    chroot: Chroot,
    (distro, init): (DistroName, Init),
    network: &Network,
    secrets: &Secrets,
) -> Result<(), Failure> {
    let wifi = network.wifi.iter().flatten();
    let interfaces = network.interfaces.iter().flatten();
    match network.manager {
        Some(NetworkManager::Networkmanager) => {
            for interface in interfaces {
                let path = format!("{CONNECTIONS}/{}.nmconnection", interface.name);
                chroot.write(&path, PRIVATE, wired_connection(interface))?;
            }
            for (number, wifi) in wifi.enumerate() {
                let path = format!("{CONNECTIONS}/wifi-{}.nmconnection", number + 1);
                chroot.write(
                    &path,
                    PRIVATE,
                    wifi_connection(wifi, password(wifi, secrets)),
                )?;
            }
        }
        Some(NetworkManager::SystemdNetworkd) => {
            for interface in interfaces {
                write_networkd(chroot, interface, network)?;
            }
        }
        Some(NetworkManager::Iwd) => {
            let settings = "[General]\nEnableNetworkConfiguration=true\n\n[Network]\nNameResolvingService=systemd\n";
            chroot.write("/etc/iwd/main.conf", "0644", settings)?;
            for interface in interfaces {
                write_networkd(chroot, interface, network)?;
            }
            for wifi in wifi {
                let (name, settings) = iwd_network(wifi, password(wifi, secrets));
                chroot.write(&format!("/var/lib/iwd/{name}"), PRIVATE, settings)?;
            }
        }
        Some(NetworkManager::Connman) => {
            let settings = connman_settings(network, secrets);
            if !settings.is_empty() {
                chroot.write("/var/lib/connman/tuxsculpt.config", PRIVATE, settings)?;
            }
        }
        // Validation refuses these options without a network manager.
        None => {}
    }
    for vpn in network.vpn.iter().flatten() {
        add_vpn(chroot, vpn, secrets)?;
    }
    let Some(proxy) = &network.proxy else {
        return Ok(());
    };
    configure_proxy(chroot, init, &proxy::variables_for(proxy, secrets))?;
    let certificate = proxy.ca_certificate.as_deref();
    certificate.map_or(Ok(()), |path| trust(chroot, distro, path))
}

/// Gives the proxy to the programs of every user, to services, and to what administrators run with
/// sudo, which leaves most variables out.
fn configure_proxy(
    chroot: Chroot,
    init: Init,
    variables: &[(String, String)],
) -> Result<(), Failure> {
    environment::set(chroot, init, "proxy", variables)?;
    let sudo = variables
        .iter()
        .fold(WRITTEN_BY.to_owned(), |mut text, (name, _)| {
            let _ = writeln!(text, "Defaults env_keep += \"{name}\"");
            text
        });
    chroot.write("/etc/sudoers.d/20-tuxsculpt-proxy", "0440", sudo)?;
    if init != Init::Systemd {
        return Ok(());
    }
    let mut service = format!("{WRITTEN_BY}[Manager]\n");
    for (name, value) in variables {
        // "%" starts a variable of systemd.
        let _ = writeln!(
            service,
            "DefaultEnvironment=\"{name}={}\"",
            quoted(value).replace('%', "%%")
        );
    }
    chroot.write(
        "/etc/systemd/system.conf.d/tuxsculpt-proxy.conf",
        "0644",
        service,
    )
}

/// Makes the system trust the certificate of an organization, whose proxy reads what's encrypted.
fn trust(chroot: Chroot, distro: DistroName, path: &str) -> Result<(), Failure> {
    let text = fs::read(path).map_err(|error| {
        let message = format!("Couldn't read the certificate {path}: {error}.");
        Failure::problem("file_not_found", message)
    })?;
    chroot.write(certificate(distro), "0644", text)?;
    update_trust(chroot, distro)
}

/// Returns where the certificate of the proxy is, among the ones that an administrator added.
pub(in crate::exec) fn certificate(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Arch => "/etc/ca-certificates/trust-source/anchors/tuxsculpt-proxy.crt",
        DistroName::Fedora => "/etc/pki/ca-trust/source/anchors/tuxsculpt-proxy.crt",
        DistroName::Debian | DistroName::Ubuntu | DistroName::Alpine | DistroName::Gentoo => {
            "/usr/local/share/ca-certificates/tuxsculpt-proxy.crt"
        }
    }
}

/// Collects the trusted certificates again, after one came or went. Programs only read the result.
pub(in crate::exec) fn update_trust(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    match distro {
        DistroName::Arch => chroot.run("trust", ["extract-compat"]),
        DistroName::Fedora => chroot.run("update-ca-trust", [""; 0]),
        DistroName::Debian | DistroName::Ubuntu | DistroName::Alpine | DistroName::Gentoo => {
            chroot.run("update-ca-certificates", [""; 0])
        }
    }
    .map(|_| ())
}

fn password<'s>(wifi: &Wifi, secrets: &'s Secrets) -> Option<&'s str> {
    secrets.get(wifi.passphrase.as_ref()?)
}

fn dns_servers(network: &Network) -> Vec<&str> {
    let servers = network.dns.iter().flatten();
    servers
        .map(crate::config::text::IpAddress::as_str)
        .collect()
}

/// Returns whether an interface also gets an address by itself. Fixed addresses replace that, unless
/// the config says otherwise.
fn uses_dhcp(interface: &NetworkInterface) -> bool {
    let has_addresses = interface
        .addresses
        .as_ref()
        .is_some_and(|list| !list.is_empty());
    interface.dhcp.unwrap_or(!has_addresses)
}

/// Returns the connection of a wired port. `NetworkManager` connects it by itself.
fn wired_connection(interface: &NetworkInterface) -> String {
    let name = &interface.name;
    let mut text = format!("[connection]\nid={name}\ntype=ethernet\ninterface-name={name}\n");
    let gateway: Option<IpAddr> = interface
        .gateway
        .as_ref()
        .and_then(|it| it.as_str().parse().ok());
    for (section, is_v6) in [("ipv4", false), ("ipv6", true)] {
        let addresses = interface.addresses.iter().flatten();
        let own: Vec<_> = addresses
            .filter(|text| address(text).is_some_and(|(address, _)| address.is_ipv6() == is_v6))
            .collect();
        let method = match (uses_dhcp(interface), own.is_empty()) {
            (true, _) => "auto",
            (false, false) => "manual",
            // IPv6 always has an address for the local network.
            (false, true) => {
                if is_v6 {
                    "link-local"
                } else {
                    "disabled"
                }
            }
        };
        let _ = write!(text, "\n[{section}]\nmethod={method}\n");
        for (number, address) in own.iter().enumerate() {
            let _ = writeln!(text, "address{}={address}", number + 1);
        }
        if let Some(gateway) = gateway.filter(|gateway| gateway.is_ipv6() == is_v6) {
            let _ = writeln!(text, "gateway={gateway}");
        }
    }
    text
}

/// Returns a Wi-Fi connection. The name is written as bytes, so no character in it needs escaping.
fn wifi_connection(wifi: &Wifi, password: Option<&str>) -> String {
    let ssid: String = wifi.ssid.bytes().fold(String::new(), |mut list, byte| {
        let _ = write!(list, "{byte};");
        list
    });
    let id = escape_value(&wifi.ssid);
    let mut text =
        format!("[connection]\nid={id}\ntype=wifi\n\n[wifi]\nmode=infrastructure\nssid={ssid}\n");
    if wifi.hidden == Some(true) {
        text += "hidden=true\n";
    }
    if let Some(password) = password {
        // It covers WPA2 and WPA3.
        let _ = write!(
            text,
            "\n[wifi-security]\nkey-mgmt=wpa-psk\npsk={}\n",
            escape_value(password)
        );
    }
    text + "\n[ipv4]\nmethod=auto\n\n[ipv6]\nmethod=auto\n"
}

/// Escapes a value for the files of `NetworkManager` and iwd, which skip spaces at its start.
fn escape_value(text: &str) -> String {
    let text = text.replace('\\', "\\\\");
    let rest = text.trim_start_matches(' ');
    "\\s".repeat(text.len() - rest.len()) + rest
}

fn write_networkd(
    chroot: Chroot,
    interface: &NetworkInterface,
    network: &Network,
) -> Result<(), Failure> {
    // Before the settings for every wired port, because the first file that fits wins.
    let path = format!("/etc/systemd/network/10-{}.network", interface.name);
    chroot.write(&path, "0644", networkd_settings(interface, network))
}

fn networkd_settings(interface: &NetworkInterface, network: &Network) -> String {
    let uses_dhcp = uses_dhcp(interface);
    let answer = if uses_dhcp { "yes" } else { "no" };
    // Routers can also announce addresses without DHCP.
    let mut text = format!(
        "[Match]\nName={}\n\n[Network]\nDHCP={answer}\nIPv6AcceptRA={answer}\n",
        interface.name
    );
    for address in interface.addresses.iter().flatten() {
        let _ = writeln!(text, "Address={address}");
    }
    if let Some(gateway) = &interface.gateway {
        let _ = writeln!(text, "Gateway={}", gateway.as_str());
    }
    for server in dns_servers(network) {
        let _ = writeln!(text, "DNS={server}");
    }
    text
}

/// Returns the file name and contents that iwd keeps about a network.
fn iwd_network(wifi: &Wifi, password: Option<&str>) -> (String, String) {
    let is_plain = |character: char| character.is_ascii_alphanumeric() || " -_".contains(character);
    let name = if wifi.ssid.chars().all(is_plain) {
        wifi.ssid.clone()
    } else {
        wifi.ssid.bytes().fold("=".to_owned(), |mut name, byte| {
            let _ = write!(name, "{byte:02x}");
            name
        })
    };
    let mut text = String::new();
    if let Some(password) = password {
        let _ = write!(
            text,
            "[Security]\nPassphrase={}\n\n",
            escape_value(password)
        );
    }
    text += "[Settings]\nAutoConnect=true\n";
    if wifi.hidden == Some(true) {
        text += "Hidden=true\n";
    }
    let kind = if password.is_some() { "psk" } else { "open" };
    (format!("{name}.{kind}"), text)
}

fn connman_settings(network: &Network, secrets: &Secrets) -> String {
    let servers = dns_servers(network);
    let servers = if servers.is_empty() {
        String::new()
    } else {
        format!("Nameservers={}\n", servers.join(","))
    };
    let mut text = String::new();
    if !servers.is_empty() {
        let _ = write!(text, "[service_wired]\nType=ethernet\n{servers}\n");
    }
    for (number, wifi) in network.wifi.iter().flatten().enumerate() {
        let ssid: String = wifi.ssid.bytes().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        });
        let _ = write!(
            text,
            "[service_wifi{}]\nType=wifi\nSSID={ssid}\n",
            number + 1
        );
        match password(wifi, secrets) {
            Some(password) => {
                let _ = writeln!(text, "Security=psk\nPassphrase={}", escape_value(password));
            }
            None => text += "Security=none\n",
        }
        if wifi.hidden == Some(true) {
            text += "Hidden=true\n";
        }
        text += &servers;
        text.push('\n');
    }
    text
}

/// Adds the config file of a VPN. It doesn't connect by itself, because a server that can't be
/// reached would leave the computer without a network.
fn add_vpn(chroot: Chroot, vpn: &Vpn, secrets: &Secrets) -> Result<(), Failure> {
    let Some(settings) = secrets.get(&vpn.config) else {
        return Ok(());
    };
    let folder = match vpn.kind {
        VpnKind::Wireguard => "/etc/wireguard",
        VpnKind::Openvpn => "/etc/openvpn/client",
    };
    let path = format!("{folder}/{}.conf", vpn.name);
    chroot.write(&path, PRIVATE, format!("{}\n", settings.trim_end()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::Recorder;

    fn configured(network: Value) -> Recorder {
        let runner = Recorder::default();
        let network: Network = serde_json::from_value(network).unwrap();
        let mut secrets = Secrets::default();
        secrets.add("home", " pass\\word".to_owned());
        secrets.add("work", "[Interface]\nPrivateKey = abc".to_owned());
        configure(
            Chroot { runner: &runner },
            (DistroName::Debian, Init::Systemd),
            &network,
            &secrets,
        )
        .unwrap();
        runner
    }

    fn input(runner: &Recorder, path: &str) -> String {
        let command = runner.find(path);
        assert!(command.to_string().ends_with(path), "{command}");
        String::from_utf8(command.parts().2.to_vec()).unwrap()
    }

    fn mode(runner: &Recorder, path: &str) -> String {
        let command = runner.find(path).to_string();
        let (_, after) = command.split_once("--mode ").unwrap();
        after[..4].to_owned()
    }

    #[test]
    fn a_fixed_address_replaces_the_automatic_one() {
        let interface = json!({
            "name": "enp5s0", "addresses": ["192.168.1.10/24"], "gateway": "192.168.1.1",
        });
        let runner = configured(json!({ "manager": "networkmanager", "interfaces": [interface] }));
        let text = input(
            &runner,
            "/etc/NetworkManager/system-connections/enp5s0.nmconnection",
        );
        assert!(text.contains("interface-name=enp5s0\n"), "{text}");
        let v4 = "[ipv4]\nmethod=manual\naddress1=192.168.1.10/24\ngateway=192.168.1.1\n";
        assert!(text.contains(v4), "{text}");
        assert!(text.contains("[ipv6]\nmethod=link-local\n"), "{text}");

        let network =
            json!({ "manager": "systemd-networkd", "interfaces": [interface], "dns": ["9.9.9.9"] });
        let text = input(
            &configured(network),
            "/etc/systemd/network/10-enp5s0.network",
        );
        assert_eq!(
            text,
            "[Match]\nName=enp5s0\n\n[Network]\nDHCP=no\nIPv6AcceptRA=no\nAddress=192.168.1.10/24\nGateway=192.168.1.1\nDNS=9.9.9.9\n"
        );
    }

    #[test]
    fn an_address_can_be_added_to_the_automatic_one() {
        let interface = json!({ "name": "eth0", "dhcp": true, "addresses": ["fd00::2/64"] });
        let runner = configured(json!({ "manager": "networkmanager", "interfaces": [interface] }));
        let text = input(
            &runner,
            "/etc/NetworkManager/system-connections/eth0.nmconnection",
        );
        assert!(text.contains("[ipv4]\nmethod=auto\n\n"), "{text}");
        assert!(
            text.contains("[ipv6]\nmethod=auto\naddress1=fd00::2/64\n"),
            "{text}"
        );
    }

    #[test]
    fn networkmanager_knows_the_wifi_and_only_root_can_read_it() {
        let wifi = json!([{ "ssid": "A;é", "passphrase": { "secret": "home" }, "hidden": true }, { "ssid": "Cafe" }]);
        let runner = configured(json!({ "manager": "networkmanager", "wifi": wifi }));
        let path = "/etc/NetworkManager/system-connections/wifi-1.nmconnection";
        let text = input(&runner, path);
        assert_eq!(mode(&runner, path), "0600");
        assert!(
            text.contains("\nssid=65;59;195;169;\nhidden=true\n"),
            "{text}"
        );
        assert!(text.contains("\npsk=\\spass\\\\word\n"), "{text}");
        let open = input(
            &runner,
            "/etc/NetworkManager/system-connections/wifi-2.nmconnection",
        );
        assert!(!open.contains("wifi-security"), "{open}");
    }

    #[test]
    fn iwd_finds_a_network_by_its_file_name() {
        let wifi =
            json!([{ "ssid": "My Home", "passphrase": { "secret": "home" } }, { "ssid": "é!" }]);
        let runner = configured(json!({ "manager": "iwd", "wifi": wifi }));
        let network = runner.find("/var/lib/iwd/My Home.psk");
        assert!(network.has_input("Passphrase=\\spass\\\\word\n"));
        runner.find("/var/lib/iwd/=c3a921.open");
        assert!(
            runner
                .find("/etc/iwd/main.conf")
                .has_input("EnableNetworkConfiguration=true")
        );
    }

    #[test]
    fn connman_gets_its_networks_from_1_file() {
        let wifi = json!([{ "ssid": "Hi", "passphrase": { "secret": "home" } }]);
        let runner = configured(json!({ "manager": "connman", "wifi": wifi, "dns": ["9.9.9.9"] }));
        let text = input(&runner, "/var/lib/connman/tuxsculpt.config");
        assert!(
            text.contains("[service_wifi1]\nType=wifi\nSSID=4869\nSecurity=psk\n"),
            "{text}"
        );
        assert!(
            text.contains("[service_wired]\nType=ethernet\nNameservers=9.9.9.9\n"),
            "{text}"
        );
    }

    #[test]
    fn a_vpn_gets_its_file_and_does_not_start_by_itself() {
        let vpn = json!([
            { "name": "work", "type": "wireguard", "config": { "secret": "work" } },
            { "name": "lab", "type": "openvpn", "config": { "secret": "work" } },
        ]);
        let runner = configured(json!({ "manager": "networkmanager", "vpn": vpn }));
        let path = "/etc/wireguard/work.conf";
        assert_eq!(input(&runner, path), "[Interface]\nPrivateKey = abc\n");
        assert_eq!(mode(&runner, path), "0600");
        runner.find("/etc/openvpn/client/lab.conf");
        assert!(!runner.lines().iter().any(|line| line.contains("systemctl")));
    }

    #[test]
    fn a_proxy_reaches_users_services_and_sudo() {
        let proxy = json!({ "https": "http://proxy:8080", "credentials": { "secret": "home" } });
        let runner = configured(json!({ "proxy": proxy }));
        let shell = input(&runner, "/etc/profile.d/tuxsculpt-proxy.sh");
        assert!(
            shell.contains("export https_proxy='http://%20pass%5Cword@proxy:8080'\n"),
            "{shell}"
        );
        let service = input(&runner, "/etc/systemd/system.conf.d/tuxsculpt-proxy.conf");
        assert!(
            service.contains("\"https_proxy=http://%%20pass%%5Cword@proxy:8080\"\n"),
            "{service}"
        );
        let sudo = "/etc/sudoers.d/20-tuxsculpt-proxy";
        assert!(!input(&runner, sudo).contains("word"));
        assert_eq!(mode(&runner, sudo), "0440");
    }

    #[test]
    fn an_organizations_certificate_is_trusted_the_way_the_distro_does_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ca.crt");
        fs::write(&path, "CERTIFICATE").unwrap();
        for (distro, folder, command) in [
            (
                DistroName::Arch,
                "/etc/ca-certificates/trust-source/anchors",
                "trust extract-compat",
            ),
            (
                DistroName::Fedora,
                "/etc/pki/ca-trust/source/anchors",
                "update-ca-trust",
            ),
            (
                DistroName::Debian,
                "/usr/local/share/ca-certificates",
                "update-ca-certificates",
            ),
        ] {
            let runner = Recorder::default();
            trust(Chroot { runner: &runner }, distro, path.to_str().unwrap()).unwrap();
            assert_eq!(
                input(&runner, &format!("{folder}/tuxsculpt-proxy.crt")),
                "CERTIFICATE"
            );
            runner.find(command);
        }
    }
}
