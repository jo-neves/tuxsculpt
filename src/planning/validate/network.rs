//! How the new system connects.

use std::collections::BTreeSet;

use super::Checker;
use crate::{
    config::hardware::{Network, NetworkInterface, NetworkManager, Proxy, VpnKind},
    diagnostic::Diagnostic,
    resolve::DEFAULT_NETWORK,
    text::address,
};

const MANAGER: &str = "network.manager";
/// The longest name that Linux gives a network interface.
const MAX_INTERFACE_NAME: usize = 15;
/// The longest name of a Wi-Fi network, in bytes.
const MAX_SSID: usize = 32;

/// Returns whether Linux accepts a name for a network interface, and it's safe in a file name.
fn is_interface_name(name: &str) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_-.=+@".contains(&byte);
    let starts_well = name.starts_with(|first: char| first.is_ascii_alphanumeric());
    starts_well && name.len() <= MAX_INTERFACE_NAME && name.bytes().all(is_allowed)
}

impl Checker<'_> {
    pub(super) fn network(&mut self) {
        let network = self.config.network.as_ref();
        self.network_manager(network);
        let Some(network) = network else {
            return;
        };
        let mut names = BTreeSet::new();
        for (index, interface) in network.interfaces.iter().flatten().enumerate() {
            let path = format!("network.interfaces[{index}]");
            self.interface(interface, &path);
            if !names.insert(&interface.name) {
                let message = format!("{} is set up twice.", interface.name);
                self.report(
                    Diagnostic::error("duplicate_name", &format!("{path}.name"), message)
                        .fix("Put all of its addresses in one of them."),
                );
            }
        }
        for (index, wifi) in network.wifi.iter().flatten().enumerate() {
            if wifi.ssid.is_empty() || wifi.ssid.len() > MAX_SSID {
                self.report(
                    Diagnostic::error(
                        "invalid_name",
                        &format!("network.wifi[{index}].ssid"),
                        "No Wi-Fi network can have this name.".to_owned(),
                    )
                    .fix(format!(
                        "Use the name your router shows, with up to {MAX_SSID} characters."
                    )),
                );
            }
        }
        self.vpns(network);
        if let Some(proxy) = &network.proxy {
            self.proxy(proxy);
        }
    }

    /// Checks that something connects the new system, because that's hard to fix without a network.
    fn network_manager(&mut self, network: Option<&Network>) {
        let manager = network.and_then(|network| network.manager);
        let has_wifi = network.is_some_and(|network| network.wifi.iter().flatten().count() > 0);
        let has_interfaces =
            network.is_some_and(|network| network.interfaces.iter().flatten().count() > 0);
        let Some(manager) = manager else {
            if has_wifi || has_interfaces {
                self.report(
                    Diagnostic::error(
                        "needs_network_manager",
                        MANAGER,
                        "Wi-Fi networks and fixed addresses need a network manager.".to_owned(),
                    )
                    .fix("Set it to \"networkmanager\"."),
                );
            } else if !self.resolved.has(DEFAULT_NETWORK) {
                self.report(
                    Diagnostic::warning(
                        "no_network_manager",
                        MANAGER,
                        "Nothing connects the system to a network.".to_owned(),
                    )
                    .fix("Set it to \"networkmanager\", unless you set up the network yourself."),
                );
            }
            return;
        };
        let conflict = match manager {
            NetworkManager::SystemdNetworkd if has_wifi => {
                Some(("network.wifi", "systemd-networkd can't connect to Wi-Fi."))
            }
            NetworkManager::Connman if has_interfaces => Some((
                "network.interfaces",
                "ConnMan can't set an address for a specific network interface.",
            )),
            _ => None,
        };
        if let Some((path, message)) = conflict {
            self.report(
                Diagnostic::error("conflict", path, message.to_owned())
                    .fix("Set \"network.manager\" to \"networkmanager\"."),
            );
        }
    }

    fn interface(&mut self, interface: &NetworkInterface, path: &str) {
        if !is_interface_name(&interface.name) {
            self.report(
                Diagnostic::error(
                    "invalid_name",
                    &format!("{path}.name"),
                    format!(
                        "\"{}\" can't be the name of a network interface.",
                        interface.name
                    ),
                )
                .fix("Use a name like \"enp5s0\". Run \"ip link\" to list them."),
            );
        }
        let addresses: Vec<_> = interface.addresses.iter().flatten().collect();
        for (index, text) in addresses.iter().enumerate() {
            if address(text).is_none() {
                self.report(
                    Diagnostic::error(
                        "invalid_address",
                        &format!("{path}.addresses[{index}]"),
                        format!("\"{text}\" isn't an address with a prefix length."),
                    )
                    .fix("Use an address like \"192.168.1.10/24\"."),
                );
            }
        }
        if interface.dhcp == Some(false) && addresses.is_empty() {
            self.report(
                Diagnostic::error(
                    "missing_field",
                    &format!("{path}.addresses"),
                    format!("{} doesn't get an address from anything.", interface.name),
                )
                .fix("Add an address, or remove \"dhcp\"."),
            );
        }
        let gateway = interface.gateway.as_ref();
        let is_v6 = |text: &str| text.contains(':');
        let has_same_kind = gateway.is_none_or(|gateway| {
            addresses
                .iter()
                .any(|address| is_v6(address) == is_v6(gateway.as_str()))
        });
        if !has_same_kind {
            self.report(
                Diagnostic::error(
                    "missing_field",
                    &format!("{path}.addresses"),
                    "The gateway needs a fixed address of the same kind, IPv4 or IPv6.".to_owned(),
                )
                .fix("Add one, or remove \"gateway\"."),
            );
        }
    }

    fn vpns(&mut self, network: &Network) {
        let mut names = BTreeSet::new();
        for (index, vpn) in network.vpn.iter().flatten().enumerate() {
            let path = format!("network.vpn[{index}].name");
            // WireGuard's tool uses it as the name of the interface.
            if !is_interface_name(&vpn.name) {
                self.report(
                    Diagnostic::error(
                        "invalid_name",
                        &path,
                        format!("\"{}\" can't be the name of a VPN.", vpn.name),
                    )
                    .fix(format!(
                        "Use up to {MAX_INTERFACE_NAME} letters and digits, like \"work\"."
                    )),
                );
            } else if !names.insert((vpn.kind == VpnKind::Wireguard, &vpn.name)) {
                self.report(
                    Diagnostic::error(
                        "duplicate_name",
                        &path,
                        format!("2 VPNs are called \"{}\".", vpn.name),
                    )
                    .fix("Give each one its own name."),
                );
            }
        }
    }

    fn proxy(&mut self, proxy: &Proxy) {
        const PATH: &str = "network.proxy";
        let has_server = proxy.http.is_some() || proxy.https.is_some() || proxy.socks.is_some();
        self.require(
            has_server || proxy.credentials.is_none(),
            PATH,
            "The proxy has a password, but no address.",
            "Set \"http\", \"https\" or \"socks\".",
        );
        let servers = [&proxy.http, &proxy.https, &proxy.socks];
        let resolves_here = servers
            .into_iter()
            .flatten()
            .any(|server| server.as_str().starts_with("socks5://"));
        if resolves_here && self.distro.uses_apt() {
            self.report(
                Diagnostic::error(
                    "conflict",
                    PATH,
                    format!(
                        "{} can't download packages through a \"socks5://\" proxy.",
                        self.distro
                    ),
                )
                .fix("Write it as \"socks5h://\", so that the proxy also looks up names."),
            );
        }
        if proxy.credentials.is_some() && has_server {
            self.report(
                Diagnostic::warning(
                    "proxy_password_readable",
                    "network.proxy.credentials",
                    "Every user of the new system can read the proxy's password, because their programs need it.".to_owned(),
                )
                .fix("Use a password that's only for the proxy."),
            );
        }
        if proxy.ca_certificate.is_some() {
            self.report(
                Diagnostic::warning(
                    "trusts_certificate",
                    "network.proxy.ca_certificate",
                    "Whoever has the key of this certificate can read and change what the new system sends and gets.".to_owned(),
                )
                .fix("Only keep it if it's from your organization."),
            );
        }
    }
}
