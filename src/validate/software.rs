//! Catalog entries, packages, users and privacy.

use super::Checker;
use crate::{
    catalog::{Availability, Catalog, Entry, RepoOwner, Source},
    config::{
        desktop::{DesktopEnvironment, Theme},
        security::{Account, Firewall, TorLevel, TorTransport},
        software::{AurHelper, GitSigning, PackageManager},
        system::DistroName,
        text::UserName,
    },
    diagnostic::Diagnostic,
    resolve::Selection,
    text::closest,
};

const NEOVIM_DISTRIBUTIONS: &str = "Neovim distributions";
const ROOT: &str = "root";
/// Users and groups that the distros create themselves. A new user can't have the name of either,
/// because each user also gets a group.
const SYSTEM_ACCOUNTS: [&str; 75] = [
    "_apt",
    "abuild",
    "adm",
    "audio",
    "avahi",
    "backup",
    "bin",
    "cdrom",
    "cron",
    "crontab",
    "daemon",
    "dbus",
    "dialout",
    "dip",
    "disk",
    "fax",
    "floppy",
    "ftp",
    "games",
    "guest",
    "halt",
    "http",
    "input",
    "irc",
    "kmem",
    "kvm",
    "list",
    "locate",
    "lock",
    "log",
    "lp",
    "mail",
    "man",
    "mem",
    "messagebus",
    "netdev",
    "network",
    "news",
    "nobody",
    "nogroup",
    "ntp",
    "operator",
    "optical",
    "ping",
    "plugdev",
    "polkitd",
    "power",
    "proc",
    "proxy",
    "render",
    "rfkill",
    "rpc",
    "sasl",
    "scanner",
    "sgx",
    "shadow",
    "shutdown",
    "src",
    "sshd",
    "staff",
    "storage",
    "sudo",
    "sync",
    "sys",
    "tape",
    "tss",
    "tty",
    "users",
    "utmp",
    "uucp",
    "uuidd",
    "video",
    "voice",
    "wheel",
    "www-data",
];
/// What the names of systemd's own users start with.
const SYSTEMD_PREFIX: &str = "systemd-";

fn is_system_account(name: &str) -> bool {
    SYSTEM_ACCOUNTS.contains(&name) || name.starts_with(SYSTEMD_PREFIX)
}

impl Checker<'_> {
    /// Checks that everything chosen from the catalog exists and can be installed.
    pub(super) fn catalog_choices(&mut self) {
        for selection in &self.resolved.selections {
            let Some(entry) = Catalog::get().entry(&selection.key) else {
                self.unknown_id(&selection.key, &selection.field);
                continue;
            };
            if let Some(needed) = entry.needs_newer_processor(&self.resolved.target) {
                self.report(
                    Diagnostic::error(
                        "cpu_too_old",
                        &selection.field,
                        format!(
                            "This processor is too old for it. It needs x86-64-v{needed} or newer."
                        ),
                    )
                    .fix("Choose something else."),
                );
            } else if !self.resolved.uses_version_manager(selection) {
                self.availability(selection, entry);
            }
            if let Some(warning) = &entry.warning {
                self.report(
                    Diagnostic::warning("note", &selection.field, warning.clone())
                        .fix("Nothing to change if you're fine with this."),
                );
            }
        }
        self.neovim_distributions();
    }

    fn unknown_id(&mut self, key: &str, field: &str) {
        let (parent, id) = key.rsplit_once('.').unwrap_or(("", key));
        let known: Vec<_> = Catalog::get().children(parent).map(|(id, _)| id).collect();
        // The kernel's own source may be the unknown part.
        let field = if field == "kernel.variant" && known.is_empty() {
            "kernel.source"
        } else {
            field
        };
        let fix = match closest(id, known.iter().copied()) {
            Some(closest) => format!("Did you mean \"{closest}\"?"),
            None if known.is_empty() => {
                format!(
                    "Run \"tuxsculpt explain {}\" for what you can use.",
                    plain(field)
                )
            }
            None => format!("Use one of: {}.", known.join(", ")),
        };
        self.report(
            Diagnostic::error(
                "unknown_id",
                field,
                format!("\"{id}\" isn't in the catalog."),
            )
            .fix(fix),
        );
    }

    fn availability(&mut self, selection: &Selection, entry: &Entry) {
        let name = selection.key.rsplit('.').next().unwrap_or_default();
        match entry.availability(&self.resolved.target) {
            Availability::Unavailable(reason) => {
                let distros: Vec<_> = entry.distros().iter().map(ToString::to_string).collect();
                let message = reason
                    .unwrap_or_else(|| format!("\"{name}\" isn't available on {}.", self.distro));
                // Version managers install languages on every distro.
                let instead = if selection.key.starts_with("dev_envs.envs.") {
                    "Set \"dev_envs.version_manager\" to \"mise\""
                } else {
                    "Choose something else"
                };
                self.report(
                    Diagnostic::error("unavailable", &selection.field, message).fix(format!(
                        "{instead}, or use a distro that has it: {}.",
                        distros.join(", ")
                    )),
                );
            }
            Availability::Available(sources) => {
                for source in sources {
                    let Source::Repo { repo, .. } = source else {
                        continue;
                    };
                    self.repo(&repo, name, &selection.field);
                }
            }
        }
    }

    /// Reports a community repo the config doesn't allow, once for each choice.
    fn repo(&mut self, id: &str, name: &str, field: &str) {
        let Some(repo) = Catalog::get().repo(id) else {
            return;
        };
        let is_reported = self.found.iter().any(|problem| {
            problem.code == "repo_not_allowed" && problem.path.as_deref() == Some(field)
        });
        if repo.owner != RepoOwner::Community || self.resolved.allows_repo(id) || is_reported {
            return;
        }
        self.report(
            Diagnostic::error(
                "repo_not_allowed",
                field,
                format!("\"{name}\" comes from {}, an unofficial repo.", repo.name),
            )
            .fix(format!(
                "If you trust it, add \"{id}\" to \"package_management.third_party_repos\"."
            )),
        );
    }

    /// Neovim distributions all use `~/.config/nvim`.
    fn neovim_distributions(&mut self) {
        let chosen: Vec<_> = self
            .resolved
            .selections
            .iter()
            .filter(|selection| {
                Catalog::get()
                    .entry(&selection.key)
                    .is_some_and(|entry| entry.category.as_deref() == Some(NEOVIM_DISTRIBUTIONS))
            })
            .collect();
        let Some(first) = chosen.first() else {
            return;
        };
        for other in &chosen[1..] {
            self.report(
                Diagnostic::error(
                    "conflict",
                    &other.field,
                    "Only 1 Neovim distribution can be installed, because they use the same folder.".to_owned(),
                )
                .fix("Keep one of them."),
            );
        }
        let dotfiles_have_nvim = self
            .config
            .dotfiles
            .as_ref()
            .and_then(|dotfiles| dotfiles.packages.as_ref())
            .is_some_and(|packages| packages.iter().any(|package| package.as_str() == "nvim"));
        if dotfiles_have_nvim {
            self.report(
                Diagnostic::error(
                    "conflict",
                    &first.field,
                    "Your dotfiles already set up Neovim.".to_owned(),
                )
                .fix("Remove it, or remove \"nvim\" from \"dotfiles.packages\"."),
            );
        }
    }

    /// Explains which desktops keep their own look.
    pub(super) fn theme(&mut self) {
        let desktop = self.config.desktop.as_ref();
        let environments = desktop.and_then(|desktop| desktop.environments.as_ref());
        let Some(themes) = &self.config.themes else {
            return;
        };
        if let Some(theme @ (Theme::MintY | Theme::Yaru)) = themes.theme {
            let others = environments.into_iter().flatten().any(|environment| {
                !matches!(
                    environment,
                    DesktopEnvironment::Gnome
                        | DesktopEnvironment::Cinnamon
                        | DesktopEnvironment::Mate
                        | DesktopEnvironment::Budgie
                )
            });
            if others {
                let name = if theme == Theme::Yaru {
                    "Yaru"
                } else {
                    "Mint-Y"
                };
                let message = format!("{name} only changes GNOME, Cinnamon, MATE and Budgie.");
                self.report(
                    Diagnostic::warning("theme_not_for_desktop", "themes.theme", message)
                        .fix("Choose another theme, or keep it if you're fine with this."),
                );
            }
            return;
        }
        let names: Vec<_> = environments
            .into_iter()
            .flatten()
            .filter_map(|environment| match environment {
                DesktopEnvironment::Cosmic => Some("COSMIC"),
                DesktopEnvironment::Lxqt => Some("LXQt"),
                DesktopEnvironment::I3 => Some("i3"),
                DesktopEnvironment::Bspwm => Some("bspwm"),
                _ => None,
            })
            .collect();
        if names.is_empty() {
            return;
        }
        self.report(
            Diagnostic::warning(
                "theme_only_for_apps",
                "themes.theme",
                format!(
                    "The theme changes apps, but not the panels and wallpaper of {}.",
                    names.join(" and ")
                ),
            )
            .fix("Nothing to change if you're fine with this. You can set them after you sign in."),
        );
    }

    pub(super) fn packages(&mut self) {
        if let Some(packages) = &self.config.package_management {
            if packages.snap == Some(true) && self.distro == DistroName::Alpine {
                self.report(
                    Diagnostic::error(
                        "unavailable",
                        "package_management.snap",
                        "Snap needs systemd, which Alpine doesn't have.".to_owned(),
                    )
                    .fix("Use \"flatpak\" instead."),
                );
            }
            let has_helper = packages
                .aur_helper
                .is_some_and(|helper| helper != AurHelper::None);
            if has_helper && self.distro != DistroName::Arch {
                self.report(
                    Diagnostic::error(
                        "unavailable",
                        "package_management.aur_helper",
                        "The Arch User Repository only works on Arch.".to_owned(),
                    )
                    .fix("Remove \"aur_helper\"."),
                );
            }
            for (index, id) in packages.third_party_repos.iter().flatten().enumerate() {
                if Catalog::get().repo(id.as_str()).is_none() {
                    let known: Vec<_> = Catalog::get()
                        .repos()
                        .filter(|(_, repo)| repo.owner == RepoOwner::Community)
                        .map(|(id, _)| id)
                        .collect();
                    self.report(
                        Diagnostic::error(
                            "unknown_id",
                            &format!("package_management.third_party_repos[{index}]"),
                            format!("\"{}\" isn't a repo tuxsculpt knows.", id.as_str()),
                        )
                        .fix(format!("Use one of: {}.", known.join(", "))),
                    );
                }
            }
        }
        let custom = self
            .config
            .apps
            .as_ref()
            .and_then(|apps| apps.custom.as_ref());
        for manager in custom.into_iter().flatten().map(|(manager, _)| *manager) {
            let Some((name, distros)) = native_manager(manager) else {
                continue;
            };
            if !distros.contains(&self.distro) {
                self.report(
                    Diagnostic::error(
                        "wrong_package_manager",
                        &format!("apps.custom.{name}"),
                        format!("{} doesn't use {name}.", self.distro),
                    )
                    .fix("List these packages under the distro's own package manager, or \"flatpak\"."),
                );
            }
        }
    }

    pub(super) fn users(&mut self) {
        let accounts = self
            .config
            .users
            .as_ref()
            .and_then(|users| users.accounts.as_deref())
            .unwrap_or_default();
        let has_cloud_init = self
            .config
            .services
            .as_ref()
            .is_some_and(|services| services.cloud_init == Some(true));
        if accounts.is_empty() && !has_cloud_init {
            self.report(
                Diagnostic::warning(
                    "no_users",
                    "users.accounts",
                    "Nobody can sign in, because the config has no users.".to_owned(),
                )
                .fix("Add a user with \"admin\" set to true."),
            );
        }
        self.user_names(accounts);
        let exists = |name: &UserName| {
            name.as_str() == ROOT || accounts.iter().any(|user| user.name == *name)
        };

        let files = self
            .config
            .post_install
            .as_ref()
            .and_then(|post_install| post_install.files.as_deref())
            .unwrap_or_default();
        for (index, file) in files.iter().enumerate() {
            if file.owner.is_some() {
                let path = format!("post_install.files[{index}].owner");
                let can_own = |name: &UserName| exists(name) || is_system_account(name.as_str());
                self.named_user(file.owner.as_ref(), &path, can_own);
            }
        }
        if let Some(dotfiles) = &self.config.dotfiles {
            self.require(
                dotfiles.repo.is_some(),
                "dotfiles.repo",
                "Dotfiles need a repository.",
                "Set \"repo\" to its address.",
            );
            self.named_user(dotfiles.user.as_ref(), "dotfiles.user", exists);
        }
        if let Some(git) = self.config.apps.as_ref().and_then(|apps| apps.git.as_ref()) {
            self.named_user(git.user.as_ref(), "apps.git.user", exists);
            self.require(
                git.signing != Some(GitSigning::Gpg) || git.gpg_key_id.is_some(),
                "apps.git.gpg_key_id",
                "Signing with GPG needs the ID of your key.",
                "Set \"gpg_key_id\", or \"signing\" to \"ssh\".",
            );
        }
        let input_method = self
            .config
            .locale
            .as_ref()
            .and_then(|locale| locale.input_method.as_ref());
        self.require(
            input_method.is_none_or(|input| input.framework.is_some() || input.engines.is_none()),
            "locale.input_method.framework",
            "Input engines need a framework.",
            "Set \"framework\" to \"fcitx5\" or \"ibus\".",
        );
    }

    /// Checks that each account gets a name that isn't taken.
    fn user_names(&mut self, accounts: &[Account]) {
        for (index, account) in accounts.iter().enumerate() {
            let path = format!("users.accounts[{index}].name");
            let name = account.name.as_str();
            if name == ROOT {
                self.report(
                    Diagnostic::error(
                        "root_account",
                        &path,
                        "Every system already has a \"root\" user.".to_owned(),
                    )
                    .fix("Use another name, and set \"admin\" to true to run commands as root."),
                );
            }
            if is_system_account(name) {
                self.report(
                    Diagnostic::error(
                        "system_account",
                        &path,
                        format!("The system uses the name \"{name}\" itself."),
                    )
                    .fix("Use another name."),
                );
            }
            let is_repeated = accounts[..index]
                .iter()
                .any(|other| other.name == account.name);
            if is_repeated {
                self.report(
                    Diagnostic::error(
                        "duplicate_user",
                        &path,
                        format!("2 users are named \"{name}\"."),
                    )
                    .fix("Give each user their own name."),
                );
            }
        }
    }

    fn named_user(
        &mut self,
        user: Option<&UserName>,
        path: &str,
        exists: impl Fn(&UserName) -> bool,
    ) {
        let Some(user) = user else {
            self.require(
                false,
                path,
                "The config doesn't say which user this is for.",
                "Set \"user\" to a name from \"users.accounts\".",
            );
            return;
        };
        if !exists(user) {
            self.report(
                Diagnostic::error(
                    "unknown_user",
                    path,
                    format!("There's no user named \"{}\".", user.as_str()),
                )
                .fix("Add it to \"users.accounts\", or use a name that's already there."),
            );
        }
    }

    pub(super) fn privacy(&mut self) {
        let Some(privacy) = &self.config.privacy else {
            return;
        };
        let level = self.tor_level();
        let apps = privacy.tor_apps.as_deref().unwrap_or_default();
        if !apps.is_empty() && level != TorLevel::TorApps {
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
            let key = format!("apps.catalog.{}", app.as_str());
            if Catalog::get().entry(&key).is_none() {
                self.unknown_id(&key, &format!("privacy.tor_apps[{index}]"));
            }
        }
        if let Some(bridges) = &privacy.tor_bridges {
            self.require(
                bridges.transport != Some(TorTransport::Obfs4) || bridges.lines.is_some(),
                "privacy.tor_bridges.lines",
                "obfs4 needs bridge lines.",
                "Get them from https://bridges.torproject.org, or use \"snowflake\".",
            );
        }
        if level == TorLevel::TorSystem {
            self.tor_conflicts();
        }
    }

    /// Reports what can't work, or would go around Tor, when all traffic goes through it.
    fn tor_conflicts(&mut self) {
        const DOCKER: [&str; 2] = ["apps.catalog.docker", "apps.catalog.docker-desktop"];
        let mut conflicts = Vec::new();
        for (index, _) in self.launchers().iter().enumerate() {
            conflicts.push((
                format!("gaming.launchers[{index}]"),
                "Games need connections that Tor doesn't support.",
            ));
        }
        for selection in &self.resolved.selections {
            if DOCKER.contains(&selection.key.as_str()) {
                conflicts.push((
                    selection.field.clone(),
                    "Docker's own network goes around Tor.",
                ));
            }
        }
        let has_snap = self
            .config
            .package_management
            .as_ref()
            .is_some_and(|packages| packages.snap == Some(true));
        if has_snap {
            conflicts.push((
                "package_management.snap".to_owned(),
                "Snap doesn't work when all traffic goes through Tor.",
            ));
        }
        let firewall = self
            .config
            .security
            .as_ref()
            .and_then(|security| security.firewall);
        if firewall.is_some_and(|firewall| firewall != Firewall::Nftables) {
            conflicts.push((
                "security.firewall".to_owned(),
                "Sending all traffic through Tor needs nftables.",
            ));
        }
        for (path, message) in conflicts {
            let fix = if path == "security.firewall" {
                "Set it to \"nftables\", or \"privacy.tor\" to \"tor-apps\"."
            } else {
                "Remove it, or set \"privacy.tor\" to \"tor-apps\"."
            };
            self.report(
                Diagnostic::error("conflicts_with_tor", &path, message.to_owned()).fix(fix),
            );
        }
    }
}

/// Returns the name and distros of a package manager that only some distros have.
fn native_manager(manager: PackageManager) -> Option<(&'static str, &'static [DistroName])> {
    match manager {
        PackageManager::Pacman => Some(("pacman", &[DistroName::Arch])),
        PackageManager::Aur => Some(("aur", &[DistroName::Arch])),
        PackageManager::Apt => Some(("apt", &[DistroName::Debian, DistroName::Ubuntu])),
        PackageManager::Dnf => Some(("dnf", &[DistroName::Fedora])),
        PackageManager::Apk => Some(("apk", &[DistroName::Alpine])),
        PackageManager::Flatpak
        | PackageManager::Snap
        | PackageManager::Homebrew
        | PackageManager::Nix => None,
    }
}

/// Removes list positions from a field path.
fn plain(field: &str) -> String {
    field
        .split('.')
        .map(|name| name.split('[').next().unwrap_or(name))
        .collect::<Vec<_>>()
        .join(".")
}
