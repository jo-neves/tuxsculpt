//! Sends traffic through Tor: its settings, and the firewall rules that leave no other way out.

use std::fmt::Write as _;

use super::Chroot;
use crate::{
    config::{
        security::{TorBridges, TorLevel, TorTransport},
        system::{DistroName, Init},
    },
    exec::Failure,
    resolve::Resolved,
};

/// Programs in this group can only connect through Tor.
pub(super) const GROUP: &str = "tuxsculpt-tor";

const SETTINGS: &str = "/etc/tor/torrc";
const BROWSER_SETTINGS: &str = "/etc/profile.d/tuxsculpt-tor.sh";
/// Tor Browser would start a Tor of its own, and connect through 2 of them.
const BROWSER_VARIABLES: &str =
    "# Written by tuxsculpt. Tor Browser uses the Tor that's already running.
export TOR_PROVIDER=none
export TOR_SKIP_LAUNCH=1
export TOR_SOCKS_HOST=127.0.0.1
export TOR_SOCKS_PORT=9050
";
/// Tor answers with one of these addresses for a `.onion` name, and knows them again when a program
/// connects.
const ONION_ADDRESSES: &str = "127.192.0.0/10";
/// The bridge that Tor Browser uses, from
/// <https://bridges.torproject.org/moat/circumvention/builtin>.
/// Snowflake 2.5, which Debian 12 has, only knows "front", and newer ones prefer "fronts".
const SNOWFLAKE_BRIDGE: &str = "snowflake 192.0.2.3:80 2B280B23E1107BB62ABFC40DDCC8824814F80A72 fingerprint=2B280B23E1107BB62ABFC40DDCC8824814F80A72 url=https://1098762253.rsc.cdn77.org/ front=app.datapacket.com fronts=app.datapacket.com,cdn.kde.org,www.phpmyadmin.net ice=stun:stun.epygi.com:3478,stun:stun.uls.co.za:3478,stun:stun.voipgate.com:3478,stun:stun.mixvoip.com:3478,stun:stun.telnyx.com:3478 utls-imitate=hellorandomizedalpn";

/// How a distro runs Tor.
struct Daemon {
    /// The user it runs as.
    user: &'static str,
    /// Where it accepts redirected connections.
    connections: u16,
    /// Where it looks up names.
    names: u16,
}

fn daemon(distro: DistroName) -> Daemon {
    let user = match distro {
        DistroName::Debian | DistroName::Ubuntu => "debian-tor",
        DistroName::Fedora => "toranon",
        DistroName::Arch | DistroName::Alpine | DistroName::Gentoo => "tor",
    };
    // SELinux only lets Tor use some ports on Fedora, and AppArmor none below 1024 on Debian.
    let (connections, names) = if distro == DistroName::Fedora {
        (9030, 53)
    } else {
        (9040, 9053)
    };
    Daemon {
        user,
        connections,
        names,
    }
}

fn bridges(resolved: &Resolved) -> Option<&TorBridges> {
    resolved.config.privacy.as_ref()?.tor_bridges.as_ref()
}

/// Returns whether some apps always use Tor.
pub(super) fn has_apps(resolved: &Resolved) -> bool {
    let privacy = resolved.config.privacy.as_ref();
    let apps = privacy.and_then(|privacy| privacy.tor_apps.as_ref());
    resolved.tor_level() == TorLevel::TorApps && apps.is_some_and(|apps| !apps.is_empty())
}

/// Returns the firewall rules that send traffic through Tor. They go after the other rules, and a
/// packet that any chain blocks is blocked.
pub(in crate::exec::target) fn firewall_rules(resolved: &Resolved) -> String {
    let daemon = daemon(resolved.target.distro);
    let chains = match resolved.tor_level() {
        TorLevel::None | TorLevel::TorAvailable => return String::new(),
        TorLevel::TorApps => app_chains(&daemon, has_apps(resolved)),
        TorLevel::TorSystem => {
            let transport = bridges(resolved).and_then(|bridges| bridges.transport);
            system_chains(&daemon, transport == Some(TorTransport::Snowflake))
        }
    };
    let mut rules = "\ntable inet tor {\n".to_owned();
    for (name, lines) in chains {
        let _ = writeln!(rules, "  chain {name} {{");
        for line in lines {
            let _ = writeln!(rules, "    {line}");
        }
        rules.push_str("  }\n");
    }
    rules.push_str("}\n");
    rules
}

type Chain = (&'static str, Vec<String>);

/// Tor can't carry anything else, so this tells programs right away instead of letting them wait.
const REJECT: &str = "reject with icmpx admin-prohibited";
/// Without this, the last packets of a connection that the firewall already forgot would leave as
/// they are.
const DROP_INVALID: &str = "ct state invalid drop";
const REDIRECT_HOOK: &str = "type nat hook output priority -100; policy accept;";
const TO_LOCALHOST: [&str; 2] = ["ip daddr 127.0.0.0/8 accept", "ip6 daddr ::1 accept"];

/// Returns the rules that redirect name lookups and `.onion` addresses to Tor, which come first
/// because a local resolver would ask its own server.
fn redirect_names(daemon: &Daemon) -> Vec<String> {
    vec![
        REDIRECT_HOOK.to_owned(),
        format!("meta skuid \"{}\" accept", daemon.user),
        format!("ip protocol udp udp dport 53 redirect to :{}", daemon.names),
        format!(
            "ip daddr {ONION_ADDRESSES} ip protocol tcp redirect to :{}",
            daemon.connections
        ),
    ]
}

/// Returns the rules that redirect everything that Tor can carry.
fn redirect_connections(daemon: &Daemon) -> [String; 2] {
    [
        TO_LOCALHOST[0].to_owned(),
        format!("ip protocol tcp redirect to :{}", daemon.connections),
    ]
}

/// Only lets Tor out. IPv6 is blocked, because Tor only redirects to an IPv4 address here, and
/// programs then use IPv4.
fn system_chains(daemon: &Daemon, needs_udp: bool) -> Vec<Chain> {
    let mut redirect = redirect_names(daemon);
    redirect.extend(redirect_connections(daemon));
    let protocols = if needs_udp { "{ tcp, udp }" } else { "tcp" };
    let user = daemon.user;
    let out_of_tor = format!("meta skuid \"{user}\" meta l4proto {protocols} accept");
    let output = [
        "type filter hook output priority filter; policy drop;",
        DROP_INVALID,
        "ct state established,related accept",
        TO_LOCALHOST[0],
        TO_LOCALHOST[1],
        &out_of_tor,
        // Asks the router for an address.
        "udp sport 68 udp dport 67 accept",
        REJECT,
    ];
    let forward = "type filter hook forward priority filter; policy drop;";
    vec![
        ("to_tor", redirect),
        ("output", output.map(str::to_owned).to_vec()),
        ("forward", vec![forward.to_owned()]),
    ]
}

/// Sends every name lookup through Tor, and all connections of the programs in [`GROUP`]. The
/// packets that belong to no program have no group, so the rules only match those that do.
fn app_chains(daemon: &Daemon, has_apps: bool) -> Vec<Chain> {
    let in_group = |chain: &str| format!("meta skgid \"{GROUP}\" jump {chain}");
    let mut redirect = redirect_names(daemon);
    let mut output = vec![
        "type filter hook output priority filter; policy accept;".to_owned(),
        DROP_INVALID.to_owned(),
        format!("meta skuid \"{}\" accept", daemon.user),
        "ip6 daddr != ::1 meta l4proto { tcp, udp } th dport 53 reject".to_owned(),
        // Tor only answers over UDP. Resolvers try TCP when that fails, such as before Tor is ready.
        "ip daddr != 127.0.0.0/8 tcp dport 53 reject".to_owned(),
    ];
    if !has_apps {
        return vec![("to_tor", redirect), ("output", output)];
    }
    redirect.push(in_group("apps"));
    output.push(in_group("only_tor"));
    let only_tor = [TO_LOCALHOST[0], TO_LOCALHOST[1], REJECT];
    // A chain has to be there before another one names it.
    vec![
        ("apps", redirect_connections(daemon).to_vec()),
        ("only_tor", only_tor.map(str::to_owned).to_vec()),
        ("to_tor", redirect),
        ("output", output),
    ]
}

/// Sets up Tor. The firewall's rules are part of the firewall's own file.
pub(super) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let level = resolved.tor_level();
    if level == TorLevel::None {
        return Ok(());
    }
    chroot.write(SETTINGS, "0644", settings(resolved))?;
    if level.filters_traffic() {
        require_firewall(chroot, resolved.target.distro, resolved.init)?;
    }
    if level == TorLevel::TorSystem {
        chroot.write(BROWSER_SETTINGS, "0644", BROWSER_VARIABLES)?;
    }
    Ok(())
}

/// Returns Tor's settings.
fn settings(resolved: &Resolved) -> String {
    let distro = resolved.target.distro;
    let mut settings = "# Written by tuxsculpt.\n".to_owned();
    // The packages of the others set these outside this file.
    if matches!(
        distro,
        DistroName::Arch | DistroName::Alpine | DistroName::Gentoo
    ) {
        settings.push_str("User tor\nDataDirectory /var/lib/tor\nLog notice syslog\n");
    }
    if resolved.tor_level().filters_traffic() {
        let daemon = daemon(distro);
        let _ = write!(
            settings,
            "TransPort 127.0.0.1:{}\nDNSPort 127.0.0.1:{}\nVirtualAddrNetworkIPv4 {ONION_ADDRESSES}\nAutomapHostsOnResolve 1\n",
            daemon.connections, daemon.names
        );
    }
    let Some(bridges) = bridges(resolved) else {
        return settings;
    };
    // Validation refuses bridges without it.
    let Some(transport) = bridges.transport else {
        return settings;
    };
    let _ = writeln!(
        settings,
        "UseBridges 1\nClientTransportPlugin {} exec {}",
        transport.name(),
        bridge_program(transport, distro)
    );
    match bridges.lines.as_deref() {
        Some(lines) if !lines.is_empty() => {
            for line in lines {
                let _ = writeln!(settings, "Bridge {line}");
            }
        }
        // Validation refuses obfs4 without lines.
        _ => {
            let _ = writeln!(settings, "Bridge {SNOWFLAKE_BRIDGE}");
        }
    }
    settings
}

/// Returns the program that disguises the connection.
fn bridge_program(transport: TorTransport, distro: DistroName) -> &'static str {
    match (transport, distro) {
        (TorTransport::Obfs4, DistroName::Alpine) => "/usr/bin/lyrebird",
        (TorTransport::Obfs4, _) => "/usr/bin/obfs4proxy",
        (TorTransport::Snowflake, DistroName::Arch) => "/usr/bin/snowflake-pt-client",
        (TorTransport::Snowflake, _) => "/usr/bin/snowflake-client",
    }
}

/// Keeps the computer offline when the rules can't be loaded.
fn require_firewall(chroot: Chroot, distro: DistroName, init: Init) -> Result<(), Failure> {
    let is_gentoo = distro == DistroName::Gentoo;
    if init != Init::Systemd {
        let settings = "# Written by tuxsculpt.\nrc_need=\"nftables\"\n";
        let services = if is_gentoo {
            ["dhcpcd", "NetworkManager"]
        } else {
            ["networking", "networkmanager"]
        };
        for service in services {
            chroot.write(&format!("/etc/conf.d/{service}"), "0644", settings)?;
        }
        return Ok(());
    }
    let loader = if is_gentoo {
        "nftables-load"
    } else {
        "nftables"
    };
    let network = format!("[Unit]\nRequires={loader}.service\nAfter={loader}.service\n");
    // Restarting it, as an update does, would remove the rules for a moment. Loading them again
    // replaces the old ones at once.
    let firewall = "[Service]\nExecStop=\n";
    for (service, settings) in [
        ("NetworkManager", network.as_str()),
        ("systemd-networkd", network.as_str()),
        (loader, firewall),
    ] {
        let path = format!("/etc/systemd/system/{service}.service.d/tuxsculpt-tor.conf");
        chroot.write(
            &path,
            "0644",
            format!("# Written by tuxsculpt.\n{settings}"),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn system(distro: &str, changes: &Value) -> Resolved {
        let mut config =
            json!({ "distro": { "name": distro }, "privacy": { "tor": "tor-system" } });
        json_patch::merge(&mut config, changes);
        resolved(&config)
    }

    fn run(distro: &str, changes: &Value) -> Recorder {
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &system(distro, changes)).unwrap();
        runner
    }

    /// Returns the lines of a chain.
    fn chain<'a>(rules: &'a str, name: &str) -> Vec<&'a str> {
        let (_, start) = rules.split_once(&format!("chain {name} {{\n")).unwrap();
        let (chain, _) = start.split_once("  }\n").unwrap();
        chain.lines().map(str::trim).collect()
    }

    #[test]
    fn without_routing_the_firewall_has_no_rules_for_tor() {
        for level in ["none", "tor-available"] {
            let resolved = system("debian", &json!({ "privacy": { "tor": level } }));
            assert_eq!(firewall_rules(&resolved), "");
        }
    }

    #[test]
    fn all_traffic_goes_through_tor_or_nowhere() {
        let rules = firewall_rules(&system("debian", &json!({})));
        assert_eq!(
            chain(&rules, "to_tor"),
            [
                "type nat hook output priority -100; policy accept;",
                "meta skuid \"debian-tor\" accept",
                "ip protocol udp udp dport 53 redirect to :9053",
                "ip daddr 127.192.0.0/10 ip protocol tcp redirect to :9040",
                "ip daddr 127.0.0.0/8 accept",
                "ip protocol tcp redirect to :9040",
            ]
        );
        assert_eq!(
            chain(&rules, "output"),
            [
                "type filter hook output priority filter; policy drop;",
                "ct state invalid drop",
                "ct state established,related accept",
                "ip daddr 127.0.0.0/8 accept",
                "ip6 daddr ::1 accept",
                "meta skuid \"debian-tor\" meta l4proto tcp accept",
                "udp sport 68 udp dport 67 accept",
                "reject with icmpx admin-prohibited",
            ]
        );
        // Virtual machines and containers would go around it.
        assert_eq!(
            chain(&rules, "forward"),
            ["type filter hook forward priority filter; policy drop;"]
        );
    }

    #[test]
    fn only_snowflake_lets_tor_use_udp() {
        let bridge = |transport: &str| {
            json!({
                "network": { "manager": "networkmanager" },
                "privacy": { "tor_bridges": { "transport": transport, "lines": ["x"] } },
            })
        };
        let rule = "meta skuid \"tor\" meta l4proto { tcp, udp } accept";
        let rules = |transport| firewall_rules(&system("arch", &bridge(transport)));
        assert!(rules("snowflake").contains(rule));
        assert!(!rules("obfs4").contains(rule));
    }

    #[test]
    fn only_chosen_apps_have_to_use_tor() {
        let apps = |apps: &[&str]| {
            let privacy = json!({ "tor": "tor-apps", "tor_apps": apps });
            firewall_rules(&system("debian", &json!({ "privacy": privacy })))
        };
        let rules = apps(&["mpv"]);
        assert!(chain(&rules, "to_tor").contains(&"meta skgid \"tuxsculpt-tor\" jump apps"));
        assert_eq!(
            chain(&rules, "apps"),
            [
                "ip daddr 127.0.0.0/8 accept",
                "ip protocol tcp redirect to :9040",
            ]
        );
        let output = chain(&rules, "output");
        assert!(output[0].ends_with("policy accept;"));
        assert!(output.contains(&"meta skgid \"tuxsculpt-tor\" jump only_tor"));
        assert_eq!(
            chain(&rules, "only_tor").last(),
            Some(&"reject with icmpx admin-prohibited")
        );
        // Names are looked up through Tor for everyone, and a missing group would break the rules.
        let rules = apps(&[]);
        assert!(!rules.contains(GROUP));
        assert!(rules.contains("udp dport 53 redirect to :9053"));
        assert!(rules.contains("ip6 daddr != ::1 meta l4proto { tcp, udp } th dport 53 reject"));
        assert!(rules.contains("ip daddr != 127.0.0.0/8 tcp dport 53 reject"));
    }

    /// `SELinux` only lets Tor use these.
    #[test]
    fn fedora_uses_ports_that_tor_may_have() {
        let rules = firewall_rules(&system("fedora", &json!({})));
        assert!(rules.contains("udp dport 53 redirect to :53\n"));
        assert!(rules.contains("ip protocol tcp redirect to :9030\n"));
        assert!(rules.contains("meta skuid \"toranon\""));
        let runner = run("fedora", &json!({}));
        let settings = runner.find("/etc/tor/torrc");
        assert!(settings.has_input("TransPort 127.0.0.1:9030\nDNSPort 127.0.0.1:53\n"));
    }

    #[test]
    fn tor_runs_as_its_own_user() {
        for (distro, sets_user) in [
            ("arch", true),
            ("alpine", true),
            ("gentoo", true),
            ("debian", false),
            ("ubuntu", false),
            ("fedora", false),
        ] {
            let settings = run(distro, &json!({ "privacy": { "tor": "tor-available" } }));
            let settings = settings.find("/etc/tor/torrc");
            assert_eq!(
                settings.has_input("User tor\nDataDirectory /var/lib/tor\n"),
                sets_user,
                "{distro}"
            );
            assert!(!settings.has_input("TransPort"));
        }
    }

    #[test]
    fn bridges_use_the_program_of_the_distro() {
        for (distro, transport, program) in [
            ("debian", "obfs4", "/usr/bin/obfs4proxy"),
            ("alpine", "obfs4", "/usr/bin/lyrebird"),
            ("debian", "snowflake", "/usr/bin/snowflake-client"),
            ("arch", "snowflake", "/usr/bin/snowflake-pt-client"),
        ] {
            let line = format!("{transport} 192.0.2.1:443 AB");
            let bridges = json!({ "transport": transport, "lines": [line] });
            let runner = run(distro, &json!({ "privacy": { "tor_bridges": bridges } }));
            assert!(runner.find("/etc/tor/torrc").has_input(&format!(
                "UseBridges 1\nClientTransportPlugin {transport} exec {program}\nBridge {line}\n"
            )));
        }
    }

    /// Tor passes the settings of a bridge as a user name and a password of 255 bytes each.
    #[test]
    fn snowflake_has_a_bridge_of_its_own() {
        let bridges = json!({ "privacy": { "tor_bridges": { "transport": "snowflake" } } });
        let runner = run("debian", &bridges);
        assert!(
            runner
                .find("/etc/tor/torrc")
                .has_input("\nBridge snowflake 192.0.2.3:80 ")
        );
        let settings: usize = SNOWFLAKE_BRIDGE
            .split(' ')
            .skip(3)
            .map(|setting| setting.len() + 1)
            .sum();
        assert!(settings <= 510, "{settings}");
    }

    #[test]
    fn there_is_no_network_without_the_rules() {
        let runner = run("debian", &json!({}));
        for service in ["NetworkManager", "systemd-networkd"] {
            let path = format!("/etc/systemd/system/{service}.service.d/tuxsculpt-tor.conf");
            let settings = runner.find(&path);
            assert!(settings.has_input("Requires=nftables.service\nAfter=nftables.service\n"));
        }
        // An update restarts the firewall, which would leave a moment without rules.
        let firewall = runner.find("/etc/systemd/system/nftables.service.d/tuxsculpt-tor.conf");
        assert!(firewall.has_input("[Service]\nExecStop=\n"));

        let runner = run("alpine", &json!({}));
        for service in ["networking", "networkmanager"] {
            let settings = runner.find(&format!("/etc/conf.d/{service}"));
            assert!(settings.has_input("rc_need=\"nftables\"\n"));
        }
        assert!(!runner.lines().concat().contains("/etc/systemd"));

        let runner = run("debian", &json!({ "privacy": { "tor": "tor-available" } }));
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn gentoo_s_network_waits_for_its_own_firewall_service() {
        let runner = run("gentoo", &json!({}));
        for service in ["dhcpcd", "NetworkManager"] {
            let settings = runner.find(&format!("/etc/conf.d/{service}"));
            assert!(settings.has_input("rc_need=\"nftables\"\n"));
        }
        let runner = run("gentoo", &json!({ "init": "systemd" }));
        for service in ["NetworkManager", "systemd-networkd"] {
            let path = format!("/etc/systemd/system/{service}.service.d/tuxsculpt-tor.conf");
            let settings = runner.find(&path);
            assert!(settings.has_input("Requires=nftables-load.service\n"));
        }
        let firewall = "/etc/systemd/system/nftables-load.service.d/tuxsculpt-tor.conf";
        assert!(runner.find(firewall).has_input("[Service]\nExecStop=\n"));
    }

    #[test]
    fn tor_browser_uses_the_tor_that_runs() {
        let path = "/etc/profile.d/tuxsculpt-tor.sh";
        let runner = run("debian", &json!({}));
        let settings = runner.find(path);
        for line in ["export TOR_SKIP_LAUNCH=1\n", "export TOR_SOCKS_PORT=9050\n"] {
            assert!(settings.has_input(line), "{line}");
        }
        let runner = run("debian", &json!({ "privacy": { "tor": "tor-apps" } }));
        assert!(!runner.lines().concat().contains(path));
    }
}
