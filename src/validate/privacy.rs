//! Tor, random names and addresses, and what's forgotten between sessions.

use super::Checker;
use crate::{
    catalog::Catalog,
    config::{
        security::{
            Amnesic, AmnesicHome, AmnesicSwap, Firewall, Privacy, SESSION_USER, TorBridges,
            TorLevel, TorTransport,
        },
        storage::SwapKind,
    },
    diagnostic::Diagnostic,
};

/// Apps whose own network goes around the rules for programs.
const DOCKER: [&str; 2] = ["docker", "docker-desktop"];
/// Apps that people sign in to, so the service behind them knows who they are.
const WITH_ACCOUNT: [&str; 19] = [
    "1password",
    "bitwarden",
    "chatgpt",
    "chrome",
    "claude-code",
    "codex",
    "deepseek",
    "discord",
    "gemini",
    "grok-cli",
    "netflix",
    "notion",
    "plex",
    "signal",
    "slack",
    "spotify",
    "teams",
    "telegram",
    "whatsapp",
];
const APPS: &str = "apps.catalog.";
const LAUNCHERS: &str = "gaming.launchers.";
const NO_GAMES: &str = "Games need connections that Tor doesn't support.";

impl Checker<'_> {
    pub(super) fn privacy(&mut self) {
        let Some(privacy) = &self.config.privacy else {
            return;
        };
        self.tor_apps(privacy);
        if let Some(bridges) = &privacy.tor_bridges {
            self.tor_bridges(bridges);
        }
        if self.resolved.tor_level().filters_traffic() {
            self.tor_firewall();
        }
        if self.resolved.tor_level() == TorLevel::TorSystem {
            self.tor_conflicts();
        }
        self.random_names(privacy);
        if let Some(amnesic) = &privacy.amnesic {
            self.amnesic(amnesic);
        }
    }

    /// Checks the apps that always use Tor.
    fn tor_apps(&mut self, privacy: &Privacy) {
        let apps = privacy.tor_apps.as_deref().unwrap_or_default();
        if !apps.is_empty() && self.resolved.tor_level() != TorLevel::TorApps {
            self.report(
                Diagnostic::error(
                    "needs_tor_apps",
                    "privacy.tor_apps",
                    "This list is only used when \"tor\" is \"tor-apps\".".to_owned(),
                )
                .fix("Set \"tor\" to \"tor-apps\", or remove \"tor_apps\"."),
            );
        }
        for (index, app) in apps.iter().enumerate() {
            let app = app.as_str();
            let key = format!("{APPS}{app}");
            let path = format!("privacy.tor_apps[{index}]");
            if Catalog::get().entry(&key).is_none() {
                self.unknown_id(&key, &path);
                continue;
            }
            if !self.resolved.has(&key) {
                let message = format!("\"{app}\" isn't one of the apps to install.");
                self.report(
                    Diagnostic::error("not_installed", &path, message)
                        .fix("Add it to \"apps.catalog\", or remove it here."),
                );
            }
            if DOCKER.contains(&app) {
                self.report(
                    Diagnostic::error(
                        "conflicts_with_tor",
                        &path,
                        "Docker's own network goes around Tor.".to_owned(),
                    )
                    .fix("Remove it here."),
                );
            }
            let entry = Catalog::get().entry(&key);
            let is_launcher = entry.is_some_and(|entry| {
                let mut required = entry.requires.iter();
                required.any(|required| required.starts_with(LAUNCHERS))
            });
            if is_launcher {
                self.report(
                    Diagnostic::error("conflicts_with_tor", &path, NO_GAMES.to_owned())
                        .fix("Remove it here."),
                );
            }
            self.account(app, &path);
        }
    }

    /// Warns about an app that knows its user, whichever way it connects.
    fn account(&mut self, app: &str, path: &str) {
        if !WITH_ACCOUNT.contains(&app) {
            return;
        }
        let message =
            format!("\"{app}\" uses your account, so it knows who you are, even through Tor.");
        self.report(
            Diagnostic::warning("identifies_you", path, message)
                .fix("Don't use it for anything that shouldn't be linked to you."),
        );
    }

    fn tor_bridges(&mut self, bridges: &TorBridges) {
        if self.resolved.tor_level() == TorLevel::None {
            self.report(
                Diagnostic::error(
                    "needs_tor",
                    "privacy.tor_bridges",
                    "Bridges are only used with Tor.".to_owned(),
                )
                .fix("Set \"tor\" to \"tor-available\" or higher, or remove \"tor_bridges\"."),
            );
        }
        let lines = bridges.lines.as_deref().unwrap_or_default();
        let Some(transport) = bridges.transport else {
            self.require(
                false,
                "privacy.tor_bridges.transport",
                "The config doesn't say which kind of bridge to use.",
                "Set it to \"obfs4\" or \"snowflake\".",
            );
            return;
        };
        self.require(
            transport != TorTransport::Obfs4 || !lines.is_empty(),
            "privacy.tor_bridges.lines",
            "obfs4 needs bridge lines.",
            "Get them from https://bridges.torproject.org, or use \"snowflake\".",
        );
        let name = transport.name();
        for (index, line) in lines.iter().enumerate() {
            if is_bridge_line(line, name) {
                continue;
            }
            // Bridge lines are private, so the message doesn't show it.
            self.report(
                Diagnostic::error(
                    "invalid_bridge_line",
                    &format!("privacy.tor_bridges.lines[{index}]"),
                    format!("This isn't a bridge line for {name}."),
                )
                .fix(format!(
                    "Copy the whole line. It starts with \"{name}\", and an address follows."
                )),
            );
        }
        if transport == TorTransport::Snowflake
            && self.resolved.tor_level().filters_traffic()
            && self.resolved.uses_systemd_resolved()
        {
            self.report(
                Diagnostic::error(
                    "conflicts_with_tor",
                    "privacy.tor_bridges.transport",
                    "Snowflake has to look up names before Tor works, and systemd-resolved would ask Tor for them."
                        .to_owned(),
                )
                .fix("Use \"obfs4\". Or set \"network.manager\" to \"networkmanager\" on a distro other than Ubuntu."),
            );
        }
    }

    /// Checks that the firewall can send traffic through Tor.
    fn tor_firewall(&mut self) {
        let security = self.config.security.as_ref();
        let firewall = security.and_then(|security| security.firewall);
        if firewall.is_none_or(|firewall| firewall == Firewall::Nftables) {
            return;
        }
        self.report(
            Diagnostic::error(
                "conflicts_with_tor",
                "security.firewall",
                "Sending traffic through Tor needs nftables.".to_owned(),
            )
            .fix("Set it to \"nftables\", or \"privacy.tor\" to \"tor-available\"."),
        );
    }

    /// Reports what can't work, or would go around Tor, when all traffic goes through it.
    fn tor_conflicts(&mut self) {
        let mut conflicts = Vec::new();
        let selections = self.resolved.selections.iter();
        // Also the ones that an app stands for, such as Steam.
        let launchers = selections
            .clone()
            .filter(|selection| selection.key.starts_with(LAUNCHERS));
        conflicts.extend(launchers.map(|selection| (selection.field.clone(), NO_GAMES)));
        let apps: Vec<_> = selections
            .filter_map(|selection| Some((selection.key.strip_prefix(APPS)?, &selection.field)))
            .collect();
        for (_, field) in apps.iter().filter(|(app, _)| DOCKER.contains(app)) {
            conflicts.push(((*field).clone(), "Docker's own network goes around Tor."));
        }
        let packages = self.config.package_management.as_ref();
        if packages.is_some_and(|packages| packages.snap == Some(true)) {
            conflicts.push((
                "package_management.snap".to_owned(),
                "Snap doesn't work when all traffic goes through Tor.",
            ));
        }
        let printing = self.config.printing.as_ref();
        if printing.is_some_and(|printing| printing.discovery == Some(true)) {
            conflicts.push((
                "printing.discovery".to_owned(),
                "Printers on your network can't be reached when all traffic goes through Tor.",
            ));
        }
        for (path, message) in conflicts {
            self.report(
                Diagnostic::error("conflicts_with_tor", &path, message.to_owned())
                    .fix("Remove it, or set \"privacy.tor\" to \"tor-apps\"."),
            );
        }
        for (app, field) in apps {
            self.account(app, field);
        }
        let locale = self.config.locale.as_ref();
        if locale.is_some_and(|locale| locale.ntp == Some(true)) {
            self.report(
                Diagnostic::warning(
                    "clock_not_set",
                    "locale.ntp",
                    "The clock can't be set over the internet when all traffic goes through Tor."
                        .to_owned(),
                )
                .fix("Check the clock yourself. Tor can't connect when it's hours off."),
            );
        }
    }

    /// Checks that nothing else sets the computer's name and hardware address.
    fn random_names(&mut self, privacy: &Privacy) {
        let network = self.config.network.as_ref();
        let has_hostname = network.is_some_and(|network| network.hostname.is_some());
        if privacy.randomize_hostname == Some(true) && has_hostname {
            self.report(
                Diagnostic::error(
                    "conflicting_hostname",
                    "network.hostname",
                    "The computer can't have both this name and a random one.".to_owned(),
                )
                .fix("Remove it, or set \"privacy.randomize_hostname\" to false."),
            );
        }
        let manager = network.and_then(|network| network.manager);
        self.require(
            privacy.randomize_mac != Some(true) || manager.is_some(),
            "network.manager",
            "A random hardware address needs a network manager to set it.",
            "Set it to \"networkmanager\", or \"privacy.randomize_mac\" to false.",
        );
    }

    fn amnesic(&mut self, amnesic: &Amnesic) {
        let disk = self.config.disk.as_ref();
        let swap = disk.and_then(|disk| disk.swap.as_ref());
        let swap = swap.and_then(|swap| swap.kind);
        let is_on_disk = matches!(swap, Some(SwapKind::Partition | SwapKind::File));
        let encryption = self.config.encryption.as_ref();
        let conflict = match amnesic.swap {
            Some(AmnesicSwap::Disabled) if is_on_disk => Some((
                "The config also sets up swap on the disk.",
                "Remove \"disk.swap\", or set this to \"random-key\".",
            )),
            Some(AmnesicSwap::RandomKey) if swap != Some(SwapKind::Partition) => Some((
                "Only a swap partition can get a new key on each start.",
                "Set \"disk.swap.type\" to \"partition\", or this to \"disabled\".",
            )),
            Some(AmnesicSwap::RandomKey)
                if encryption
                    .is_some_and(|encryption| encryption.encrypted_swap == Some(false)) =>
            {
                Some((
                    "The config also leaves swap open.",
                    "Remove \"encryption.encrypted_swap\", or this.",
                ))
            }
            Some(AmnesicSwap::RandomKey)
                if encryption.is_some_and(|encryption| encryption.hibernation == Some(true)) =>
            {
                Some((
                    "Hibernation needs what's in swap after a restart.",
                    "Set \"encryption.hibernation\" to false, or remove this.",
                ))
            }
            _ => None,
        };
        if let Some((message, fix)) = conflict {
            self.report(
                Diagnostic::error(
                    "conflicting_swap",
                    "privacy.amnesic.swap",
                    message.to_owned(),
                )
                .fix(fix),
            );
        }
        if let Some(home) = amnesic.home {
            // A swap file is on the encrypted disk, whatever is chosen for the partition.
            let is_encrypted = encryption.is_some_and(|encryption| {
                encryption.luks == Some(true)
                    && (swap == Some(SwapKind::File) || encryption.encrypted_swap != Some(false))
            });
            let is_open = is_on_disk && !is_encrypted && amnesic.swap.is_none();
            self.amnesic_home(home, is_open);
        }
    }

    /// Checks what forgets files. `has_open_swap` is whether anyone with the disk can read its swap.
    fn amnesic_home(&mut self, home: AmnesicHome, has_open_swap: bool) {
        const PATH: &str = "privacy.amnesic.home";
        if has_open_swap {
            self.report(
                Diagnostic::warning(
                    "swap_remembers",
                    PATH,
                    "Parts of the files that should be forgotten can stay in swap.".to_owned(),
                )
                .fix("Remove \"disk.swap\", or set \"privacy.amnesic.swap\" to \"random-key\"."),
            );
        }
        if home != AmnesicHome::SessionUser {
            return;
        }
        self.report(
            Diagnostic::warning(
                "no_password",
                PATH,
                format!("The user \"{SESSION_USER}\" has no password, so anyone at the computer can sign in as them."),
            )
            .fix("Nothing to change if you're fine with this. They can't run commands as root or sign in over SSH."),
        );
        let users = self.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        let taken = accounts
            .into_iter()
            .flatten()
            .position(|account| account.name.as_str() == SESSION_USER);
        if let Some(index) = taken {
            self.report(
                Diagnostic::error(
                    "duplicate_user",
                    &format!("users.accounts[{index}].name"),
                    format!("\"{SESSION_USER}\" is the user whose files are deleted at sign-out."),
                )
                .fix("Use another name, or remove \"privacy.amnesic.home\"."),
            );
        }
    }
}

/// Returns whether `line` is what Tor expects after `Bridge`, and can't add settings of its own. A
/// backslash at the end would continue on the next line.
fn is_bridge_line(line: &str, transport: &str) -> bool {
    let mut words = line.split(' ');
    words.next() == Some(transport)
        && words.next().is_some_and(|address| address.contains(':'))
        && line.chars().all(|character| {
            (character.is_ascii_graphic() || character == ' ') && character != '\\'
        })
}
