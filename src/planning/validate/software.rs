//! Catalog entries, packages and users.

use super::Checker;
use crate::{
    catalog::{Availability, Catalog, Entry, FONTS, MONOSPACE, RepoOwner, Source},
    config::{
        desktop::{DesktopEnvironment, Theme},
        security::Account,
        software::{AurHelper, GitSigning, GitSshKey, PackageManagement, PackageManager},
        system::DistroName,
        text::UserName,
    },
    diagnostic::Diagnostic,
    resolve::Selection,
    text::closest,
};

const NEOVIM_DISTRIBUTIONS: &str = "Neovim distributions";
const KIND: &str = "apps.catalog.kind";
/// What kind can run its clusters with.
const CONTAINER_ENGINES: [&str; 3] = [
    "apps.catalog.docker",
    "apps.catalog.docker-desktop",
    "apps.catalog.podman",
];
const BROWSERS: &str = "Browsers";
const ROOT: &str = "root";
/// Users and groups that the distros create themselves. A new user can't have the name of either,
/// because each user also gets a group.
const SYSTEM_ACCOUNTS: [&str; 76] = [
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
    "portage",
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
            } else {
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
        self.browser();
        self.container_engine();
        self.monospaced_font();
    }

    pub(super) fn unknown_id(&mut self, key: &str, field: &str) {
        let (parent, id) = key.rsplit_once('.').unwrap_or(("", key));
        let entries = Catalog::get().children(parent);
        let known: Vec<_> = entries
            .filter(|(_, entry)| field != MONOSPACE || entry.monospace.is_some())
            .map(|(id, _)| id)
            .collect();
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
        let mut names = selection.key.split('.');
        // A kernel's source says more than its variant, which is often "default".
        let name = match (names.next(), names.next()) {
            (Some("kernel"), Some(source)) if source != "official" => source,
            _ => selection.key.rsplit('.').next().unwrap_or_default(),
        };
        match self.resolved.availability(selection, entry) {
            Availability::Unavailable(reason) => {
                let distros: Vec<_> = entry.distros().iter().map(ToString::to_string).collect();
                let message = reason
                    .unwrap_or_else(|| format!("\"{name}\" isn't available on {}.", self.distro));
                let instead = if entry.has_version_manager() {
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

    /// Points out the repos whose packages can't be checked.
    fn unsigned_repos(&mut self, packages: &PackageManagement) {
        for id in packages.third_party_repos.iter().flatten() {
            let repo = Catalog::get().repo(id.as_str());
            let Some(repo) = repo.filter(|repo| repo.unsigned && repo.has_sources(self.distro))
            else {
                continue;
            };
            self.report(
                Diagnostic::warning(
                    "unsigned_repo",
                    "package_management.third_party_repos",
                    format!(
                        "The packages of {} aren't signed, so your computer can't check that nobody changed them.",
                        repo.name
                    ),
                )
                .fix("Nothing to change if you trust the server they come from."),
            );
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

    /// Letters of other fonts have different widths, which breaks text in terminals.
    fn monospaced_font(&mut self) {
        let fonts = self.resolved.config.fonts.as_ref();
        let Some(id) = fonts.and_then(|fonts| fonts.monospace.as_ref()) else {
            return;
        };
        let families = || Catalog::get().children(FONTS);
        // Unknown fonts are reported with the other choices.
        let is_proportional =
            families().any(|(name, font)| name == id.as_str() && font.monospace.is_none());
        if !is_proportional {
            return;
        }
        let monospaced: Vec<_> = families()
            .filter(|(_, font)| font.monospace.is_some())
            .map(|(name, _)| name)
            .collect();
        let message = format!("\"{}\" isn't a monospaced font.", id.as_str());
        let fix = format!("Use one of: {}.", monospaced.join(", "));
        self.report(Diagnostic::error("not_monospaced", MONOSPACE, message).fix(fix));
    }

    /// Points out apps that open in the browser when the config has none.
    fn browser(&mut self) {
        let mut chosen = self.resolved.selections.iter();
        let has_browser = chosen.any(|selection| {
            let entry = Catalog::get().entry(&selection.key);
            entry.is_some_and(|entry| entry.category.as_deref() == Some(BROWSERS))
        });
        if has_browser {
            return;
        }
        for app in self.resolved.web_apps() {
            let key = format!("apps.catalog.{}", app.id);
            let mut chosen = self.resolved.selections.iter();
            let Some(selection) = chosen.find(|selection| selection.key == key) else {
                continue;
            };
            let message = format!("{} opens in a browser, and the config has none.", app.name);
            self.report(
                Diagnostic::warning("needs_browser", &selection.field, message).fix(
                    "Add one to \"apps.catalog\", like \"firefox\". Nothing to change if the system gets one another way.",
                ),
            );
        }
    }

    /// Points out kind when the config has nothing that runs its containers.
    fn container_engine(&mut self) {
        let chosen = &self.resolved.selections;
        let has_engine = chosen
            .iter()
            .any(|selection| CONTAINER_ENGINES.contains(&selection.key.as_str()));
        let Some(kind) = chosen.iter().find(|selection| selection.key == KIND) else {
            return;
        };
        if has_engine {
            return;
        }
        let message =
            "kind runs clusters in containers, and the config has nothing that runs them.";
        self.report(
            Diagnostic::warning("needs_container_engine", &kind.field, message.to_owned())
                .fix("Add \"docker\" or \"podman\" to \"apps.catalog\"."),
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

    /// Returns whether the config turns a package manager on, or installs something with it.
    pub(super) fn uses(&self, manager: PackageManager) -> bool {
        let options = self.config.package_management.as_ref();
        let is_on = options.is_some_and(|options| match manager {
            PackageManager::Snap => options.snap == Some(true),
            PackageManager::Homebrew => options.homebrew == Some(true),
            _ => false,
        });
        let apps = self.config.apps.as_ref();
        let custom = apps.and_then(|apps| apps.custom.as_ref());
        is_on || custom.is_some_and(|custom| custom.contains_key(&manager))
    }

    /// Checks that someone can own Homebrew, which refuses to run as root.
    fn homebrew(&mut self) {
        const PATH: &str = "package_management.homebrew";
        if !self.uses(PackageManager::Homebrew) {
            return;
        }
        if self.resolved.target.is_musl {
            self.report(
                Diagnostic::error(
                    "needs_glibc",
                    PATH,
                    "Homebrew doesn't work with musl.".to_owned(),
                )
                .fix("Use the distro's packages instead."),
            );
        }
        let users = self.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        let mut accounts = accounts.into_iter().flatten();
        let has_admin = accounts.any(|account| account.admin == Some(true));
        self.require(
            has_admin,
            PATH,
            "Homebrew needs a user who is an administrator.",
            "Set \"admin\" to true for a user in \"users.accounts\".",
        );
    }

    pub(super) fn packages(&mut self) {
        self.homebrew();
        if let Some(packages) = &self.config.package_management {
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
            self.unsigned_repos(packages);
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
            let has_key = matches!(git.ssh_key, Some(GitSshKey::Generate | GitSshKey::Existing));
            self.require(
                git.signing != Some(GitSigning::Ssh) || has_key,
                "apps.git.ssh_key",
                "Signing with SSH needs a key.",
                "Set \"ssh_key\" to \"generate\" or \"existing\".",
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
}

/// Returns the name and distros of a package manager that only some distros have.
fn native_manager(manager: PackageManager) -> Option<(&'static str, &'static [DistroName])> {
    match manager {
        PackageManager::Pacman => Some(("pacman", &[DistroName::Arch])),
        PackageManager::Aur => Some(("aur", &[DistroName::Arch])),
        PackageManager::Apt => Some(("apt", &[DistroName::Debian, DistroName::Ubuntu])),
        PackageManager::Dnf => Some(("dnf", &[DistroName::Fedora])),
        PackageManager::Apk => Some(("apk", &[DistroName::Alpine])),
        PackageManager::Portage => Some(("portage", &[DistroName::Gentoo])),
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
