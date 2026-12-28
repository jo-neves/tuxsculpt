//! Users, security and privacy.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use super::text::{
    CatalogId, FullName, PasswordHash, SecretRef, SshPublicKey, UserName, deserialize_ssh_keys,
};

/// User accounts.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Users {
    /// What administrators use to run commands as root.
    pub privilege_tool: Option<PrivilegeTool>,
    /// Accounts to create.
    pub accounts: Option<Vec<Account>>,
}

/// What administrators use to run commands as root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PrivilegeTool {
    /// sudo.
    Sudo,
    /// doas.
    Doas,
}

/// A user account.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// User name.
    pub name: UserName,
    /// Full name.
    pub full_name: Option<FullName>,
    /// Allow this user to run commands as root.
    pub admin: Option<bool>,
    /// Extra groups.
    pub groups: Option<Vec<UserName>>,
    /// Terminal shell.
    pub login_shell: Option<LoginShell>,
    /// Password read from a secret.
    pub password: Option<SecretRef>,
    /// Hashed password.
    pub password_hash: Option<PasswordHash>,
    /// Public SSH keys that can sign in.
    #[serde(default, deserialize_with = "deserialize_ssh_keys")]
    pub ssh_keys: Option<Vec<SshPublicKey>>,
}

/// A terminal shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LoginShell {
    /// Bash.
    Bash,
    /// Zsh.
    Zsh,
    /// Fish.
    Fish,
    /// Nushell.
    Nushell,
}

/// Security.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Security {
    /// Firewall.
    pub firewall: Option<Firewall>,
    /// Limits what each program can access.
    pub access_control: Option<AccessControl>,
    /// Block addresses after repeated failed sign-ins.
    pub fail2ban: Option<bool>,
    /// SSH server.
    pub ssh: Option<SshServer>,
    /// Install updates automatically.
    pub automatic_updates: Option<bool>,
    /// Block unknown USB devices.
    pub usbguard: Option<bool>,
    /// Stricter kernel settings.
    pub hardened_sysctls: Option<bool>,
}

/// A firewall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Firewall {
    /// No firewall.
    None,
    /// ufw.
    Ufw,
    /// firewalld.
    Firewalld,
    /// nftables.
    Nftables,
}

/// Limits what each program can access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AccessControl {
    /// None.
    None,
    /// `AppArmor`.
    Apparmor,
    /// `SELinux`.
    Selinux,
}

/// SSH server.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SshServer {
    /// Run the SSH server.
    pub enable: Option<bool>,
    /// Port to listen on.
    #[schemars(range(min = 1))]
    pub port: Option<std::num::NonZeroU16>,
    /// Allow signing in with a password.
    pub password_login: Option<bool>,
    /// Allow signing in as root.
    pub root_login: Option<bool>,
}

/// Privacy. An installed system with Tor isn't equivalent to Tails.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Privacy {
    /// How much traffic goes through Tor.
    pub tor: Option<TorLevel>,
    /// Apps that always use Tor, for `tor-apps`.
    pub tor_apps: Option<Vec<CatalogId>>,
    /// Connect to Tor through a bridge, for censored networks.
    pub tor_bridges: Option<TorBridges>,
    /// Use a random hardware address on each network.
    pub randomize_mac: Option<bool>,
    /// Use a random computer name.
    pub randomize_hostname: Option<bool>,
    /// Forget data between sessions.
    pub amnesic: Option<Amnesic>,
}

/// The user that [`AmnesicHome::SessionUser`] adds.
pub const SESSION_USER: &str = "amnesic";

/// How much traffic goes through Tor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TorLevel {
    /// Don't use Tor.
    None,
    /// Install Tor and Tor Browser. You choose when to use them.
    TorAvailable,
    /// Also send the apps you choose through Tor.
    TorApps,
    /// Send all traffic through Tor and block everything else.
    TorSystem,
}

impl TorLevel {
    /// Returns whether the firewall sends traffic through Tor.
    #[must_use]
    pub fn filters_traffic(self) -> bool {
        matches!(self, Self::TorApps | Self::TorSystem)
    }
}

/// Tor bridges.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TorBridges {
    /// How the connection is disguised.
    pub transport: Option<TorTransport>,
    /// Bridge lines. Needed for obfs4.
    pub lines: Option<Vec<String>>,
}

/// How a Tor connection is disguised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TorTransport {
    /// obfs4.
    Obfs4,
    /// Snowflake.
    Snowflake,
}

impl TorTransport {
    /// Returns the name that starts its bridge lines.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Obfs4 => "obfs4",
            Self::Snowflake => "snowflake",
        }
    }
}

/// Forget data between sessions.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Amnesic {
    /// What happens to files in home folders.
    pub home: Option<AmnesicHome>,
    /// What happens to swap.
    pub swap: Option<AmnesicSwap>,
    /// Keep system logs in memory only.
    pub volatile_journal: Option<bool>,
}

/// What happens to files in home folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AmnesicHome {
    /// Keep changes in `/home` in memory, so they're lost on restart.
    Tmpfs,
    /// Add a separate user whose files are deleted at sign-out.
    SessionUser,
}

/// What happens to swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AmnesicSwap {
    /// No swap.
    Disabled,
    /// Encrypt swap with a new random key on each start.
    RandomKey,
}
