//! Privacy.

use super::*;

#[test]
fn tor_for_all_traffic_excludes_what_cannot_use_it() {
    for (changes, path) in [
        (
            json!({ "gaming": { "launchers": ["steam"] } }),
            "gaming.launchers[0]",
        ),
        (
            json!({ "apps": { "catalog": ["steam"] } }),
            "apps.catalog[0]",
        ),
        (
            json!({ "apps": { "catalog": ["docker"] } }),
            "apps.catalog[0]",
        ),
        (
            json!({ "package_management": { "snap": true } }),
            "package_management.snap",
        ),
        (
            json!({ "security": { "firewall": "ufw" } }),
            "security.firewall",
        ),
    ] {
        let mut changes = changes;
        changes["privacy"] = json!({ "tor": "tor-system" });
        assert_error("ubuntu", &changes, "conflicts_with_tor", path);
    }
}

#[test]
fn apps_through_tor_need_that_level() {
    assert_error(
        "arch",
        &json!({ "apps": { "catalog": ["signal"] }, "privacy": { "tor": "tor-available", "tor_apps": ["signal"] } }),
        "needs_tor_apps",
        "privacy.tor_apps",
    );
}

#[test]
fn tor_for_chosen_apps_needs_nftables() {
    for firewall in ["ufw", "firewalld", "none"] {
        for level in ["tor-apps", "tor-system"] {
            let changes =
                json!({ "security": { "firewall": firewall }, "privacy": { "tor": level } });
            assert_error("arch", &changes, "conflicts_with_tor", "security.firewall");
        }
    }
    let changes =
        json!({ "security": { "firewall": "ufw" }, "privacy": { "tor": "tor-available" } });
    assert_fine("arch", &changes);
}

#[test]
fn printers_on_the_network_are_out_of_reach_when_all_traffic_uses_tor() {
    let changes = json!({ "printing": { "cups": true, "discovery": true }, "privacy": { "tor": "tor-system" } });
    assert_error(
        "debian",
        &changes,
        "conflicts_with_tor",
        "printing.discovery",
    );
}

#[test]
fn only_installed_apps_can_use_tor() {
    let changes = json!({ "privacy": { "tor": "tor-apps", "tor_apps": ["mpv"] } });
    assert_error("arch", &changes, "not_installed", "privacy.tor_apps[0]");
    let changes = json!({ "apps": { "catalog": ["mpv"] }, "privacy": { "tor": "tor-apps", "tor_apps": ["mpv"] } });
    assert_fine("arch", &changes);
    for app in ["docker", "steam"] {
        let changes = json!({ "apps": { "catalog": [app] }, "privacy": { "tor": "tor-apps", "tor_apps": [app] } });
        assert_error(
            "arch",
            &changes,
            "conflicts_with_tor",
            "privacy.tor_apps[0]",
        );
    }
}

#[test]
fn apps_with_an_account_know_who_uses_them() {
    let changes =
        json!({ "apps": { "catalog": ["mpv", "signal"] }, "privacy": { "tor": "tor-system" } });
    assert_warning("debian", &changes, "identifies_you", "apps.catalog[1]");
    for app in ["deepseek", "gemini", "netflix"] {
        let changes =
            json!({ "apps": { "catalog": ["firefox", app] }, "privacy": { "tor": "tor-system" } });
        assert_warning("debian", &changes, "identifies_you", "apps.catalog[1]");
    }
    let changes = json!({ "apps": { "catalog": ["chrome", "signal"] }, "privacy": { "tor": "tor-apps", "tor_apps": ["signal"] } });
    let found = check("debian", &changes);
    assert_has(
        &found,
        Severity::Warning,
        "identifies_you",
        "privacy.tor_apps[0]",
    );
    assert_eq!(found.len(), 1, "{found:#?}");
}

#[test]
fn the_clock_cannot_be_set_through_tor() {
    let changes = json!({ "locale": { "ntp": true }, "privacy": { "tor": "tor-system" } });
    assert_warning("debian", &changes, "clock_not_set", "locale.ntp");
}

#[test]
fn bridge_lines_are_for_the_chosen_transport() {
    let bridges = |transport: &str, line: &str| json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "transport": transport, "lines": [line] } } });
    let path = "privacy.tor_bridges.lines[0]";
    assert_fine(
        "debian",
        &bridges("obfs4", "obfs4 192.0.2.1:443 ABCD cert=x"),
    );
    for line in [
        "192.0.2.1:443 ABCD",
        "obfs4",
        "snowflake 192.0.2.3:80 ABCD",
        "obfs4 192.0.2.1:443\nSocksPort 0.0.0.0:9050",
    ] {
        assert_error(
            "debian",
            &bridges("obfs4", line),
            "invalid_bridge_line",
            path,
        );
    }
    let empty = json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "transport": "obfs4", "lines": [] } } });
    assert_error(
        "debian",
        &empty,
        "missing_field",
        "privacy.tor_bridges.lines",
    );
}

#[test]
fn bridges_need_tor_and_a_transport() {
    let changes = json!({ "privacy": { "tor_bridges": { "transport": "snowflake" } } });
    assert_error("debian", &changes, "needs_tor", "privacy.tor_bridges");
    let changes =
        json!({ "privacy": { "tor": "tor-available", "tor_bridges": { "lines": ["obfs4 x y"] } } });
    assert_error(
        "debian",
        &changes,
        "missing_field",
        "privacy.tor_bridges.transport",
    );
}

/// systemd-resolved would ask Tor for the addresses that Snowflake needs before Tor can connect.
#[test]
fn snowflake_needs_its_own_way_to_look_up_names() {
    let snowflake = |manager: &str, level: &str| {
        json!({
            "network": { "manager": manager },
            "privacy": { "tor": level, "tor_bridges": { "transport": "snowflake" } },
        })
    };
    let path = "privacy.tor_bridges.transport";
    let (networkd, other) = ("systemd-networkd", "networkmanager");
    assert_error(
        "debian",
        &snowflake(networkd, "tor-system"),
        "conflicts_with_tor",
        path,
    );
    assert_error(
        "ubuntu",
        &snowflake(other, "tor-apps"),
        "conflicts_with_tor",
        path,
    );
    assert_fine("ubuntu", &snowflake(other, "tor-available"));
    assert_fine("debian", &snowflake(other, "tor-system"));
}

#[test]
fn a_random_name_replaces_the_chosen_one() {
    let changes =
        json!({ "network": { "hostname": "pc" }, "privacy": { "randomize_hostname": true } });
    assert_error("arch", &changes, "conflicting_hostname", "network.hostname");
}

#[test]
fn a_random_hardware_address_needs_a_network_manager() {
    let changes = json!({ "network": { "manager": null }, "privacy": { "randomize_mac": true } });
    assert_error("arch", &changes, "missing_field", "network.manager");
    let changes = json!({ "network": { "manager": "systemd-networkd" }, "privacy": { "randomize_mac": true } });
    assert_fine("arch", &changes);
}

#[test]
fn gentoo_with_systemd_brings_what_sets_a_random_hardware_address() {
    let changes = |init: &str| {
        json!({
            "gentoo": { "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] },
            "init": init,
            "privacy": { "randomize_mac": true },
        })
    };
    assert_fine("gentoo", &changes("systemd"));
    assert_error(
        "gentoo",
        &changes("openrc"),
        "missing_field",
        "network.manager",
    );
}

#[test]
fn forgetting_swap_fits_the_swap_there_is() {
    let config = |forgets: &str, swap: &str, encryption: Value| json!({ "disk": { "swap": { "type": swap } }, "encryption": encryption, "privacy": { "amnesic": { "swap": forgets } } });
    let path = "privacy.amnesic.swap";
    for swap in ["partition", "file"] {
        assert_error(
            "arch",
            &config("disabled", swap, json!({})),
            "conflicting_swap",
            path,
        );
    }
    for swap in ["none", "file", "zram"] {
        assert_error(
            "arch",
            &config("random-key", swap, json!({})),
            "conflicting_swap",
            path,
        );
    }
    assert_fine("arch", &config("disabled", "zram", json!({})));
    assert_fine("arch", &config("random-key", "partition", json!({})));
    let open = json!({ "encrypted_swap": false });
    assert_error(
        "arch",
        &config("random-key", "partition", open),
        "conflicting_swap",
        path,
    );
    let hibernates = json!({ "hibernation": true });
    assert_error(
        "arch",
        &config("random-key", "partition", hibernates),
        "conflicting_swap",
        path,
    );
}

#[test]
fn swap_can_keep_what_home_folders_forget() {
    let changes = json!({ "disk": { "swap": { "type": "file" } }, "privacy": { "amnesic": { "home": "tmpfs" } } });
    assert_warning("arch", &changes, "swap_remembers", "privacy.amnesic.home");
    let encrypted = |swap: &str, encrypted_swap: bool| {
        let changes = json!({
            "disk": { "swap": { "type": swap } },
            "encryption": { "luks": true, "encrypted_swap": encrypted_swap },
            "privacy": { "amnesic": { "home": "tmpfs" } },
        });
        let found = check("arch", &changes);
        found.iter().any(|problem| problem.code == "swap_remembers")
    };
    assert!(encrypted("partition", false));
    assert!(!encrypted("partition", true));
    assert!(!encrypted("file", false));
}

#[test]
fn the_session_user_has_no_password() {
    let changes = json!({ "privacy": { "amnesic": { "home": "session-user" } } });
    assert_warning("arch", &changes, "no_password", "privacy.amnesic.home");
    let changes = json!({ "users": { "accounts": [{ "name": "amnesic" }] }, "privacy": { "amnesic": { "home": "session-user" } } });
    assert_error("arch", &changes, "duplicate_user", "users.accounts[0].name");
}
