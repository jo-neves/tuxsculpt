//! Package managers, apps, programming environments, gaming and config management.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use super::text::{CatalogId, ItemName, SecretRef, UserName};

/// Schema for an optional map that only accepts the keys `K` lists. `schemars` allows any key.
fn keyed_map_schema<K: JsonSchema, V: JsonSchema>(
    generator: &mut schemars::SchemaGenerator,
) -> schemars::Schema {
    schemars::json_schema!({
        "type": ["object", "null"],
        "propertyNames": generator.subschema_for::<K>(),
        "additionalProperties": generator.subschema_for::<V>(),
    })
}

/// Package managers.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageManagement {
    /// Helper for the Arch User Repository.
    pub aur_helper: Option<AurHelper>,
    /// Flatpak.
    pub flatpak: Option<bool>,
    /// Add Flathub, the main Flatpak store.
    pub flathub: Option<bool>,
    /// Snap.
    pub snap: Option<bool>,
    /// Homebrew.
    pub homebrew: Option<bool>,
    /// How many packages to download at once.
    #[schemars(range(min = 1))]
    pub parallel_downloads: Option<std::num::NonZeroU8>,
    /// Unofficial repos to allow, such as `rpmfusion`.
    pub third_party_repos: Option<Vec<CatalogId>>,
}

/// Helper for the Arch User Repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AurHelper {
    /// No helper.
    None,
    /// paru.
    Paru,
    /// yay.
    Yay,
}

/// Programs to install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Apps {
    /// Apps from the catalog, by ID.
    pub catalog: Option<Vec<CatalogId>>,
    /// Packages that aren't in the catalog, by package manager.
    // `schema_with` would otherwise mark the field as required.
    #[serde(default)]
    #[schemars(schema_with = "keyed_map_schema::<PackageManager, Vec<ItemName>>")]
    pub custom: Option<BTreeMap<PackageManager, Vec<ItemName>>>,
    /// Path of a JSON file with more apps.
    pub file: Option<String>,
    /// Git setup for 1 user.
    pub git: Option<Git>,
}

/// A package manager.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum PackageManager {
    /// Arch.
    Pacman,
    /// Arch User Repository.
    Aur,
    /// Debian and Ubuntu.
    Apt,
    /// Fedora.
    Dnf,
    /// Alpine.
    Apk,
    /// Gentoo. Package names need their category, such as `app-editors/nano`.
    Portage,
    /// Flatpak.
    Flatpak,
    /// Snap.
    Snap,
    /// Homebrew.
    Homebrew,
    /// Nix.
    Nix,
}

/// Git setup for 1 user.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Git {
    /// User to set up.
    pub user: Option<UserName>,
    /// Name shown on commits.
    pub name: Option<String>,
    /// Email shown on commits.
    pub email: Option<String>,
    /// Branch name for new repositories.
    pub default_branch: Option<String>,
    /// Editor for commit messages.
    pub editor: Option<String>,
    /// Program that shows long output.
    pub pager: Option<String>,
    /// Git LFS, for large files.
    pub lfs: Option<bool>,
    /// SSH key.
    pub ssh_key: Option<GitSshKey>,
    /// Passphrase for a new SSH key, or `none`. Asked for when left out.
    pub ssh_key_passphrase: Option<SshKeyPassphrase>,
    /// How commits are signed.
    pub signing: Option<GitSigning>,
    /// ID of an existing GPG key. Needed when `signing` is `gpg`.
    pub gpg_key_id: Option<String>,
    /// What stores your sign-in details.
    pub credential_helper: Option<CredentialHelper>,
}

/// Which SSH key Git uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GitSshKey {
    /// Create a new Ed25519 key.
    Generate,
    /// Use a key that's already on the system.
    Existing,
    /// No SSH key.
    None,
}

/// Passphrase for a new SSH key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "Use \"none\", or a secret name like {\"secret\": \"git_ssh_key\"}."
)]
pub enum SshKeyPassphrase {
    /// A passphrase read from a secret.
    Secret(SecretRef),
    /// No passphrase. Anyone who gets the key file can use it.
    Unprotected(NoPassphrase),
}

/// Confirms that a key has no passphrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NoPassphrase {
    /// No passphrase.
    None,
}

/// How commits are signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GitSigning {
    /// Don't sign commits.
    None,
    /// Sign with your SSH key.
    Ssh,
    /// Sign with a GPG key.
    Gpg,
}

/// What stores your Git sign-in details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialHelper {
    /// Nothing.
    None,
    /// GitHub CLI.
    Gh,
    /// GitLab CLI.
    Glab,
    /// The desktop's password store.
    Libsecret,
}

/// Programming environments.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DevEnvs {
    /// What installs and switches versions.
    pub version_manager: Option<VersionManager>,
    /// Install language servers for your editor.
    pub language_servers: Option<bool>,
    /// The environments to install.
    // `schema_with` would otherwise mark the field as required.
    #[serde(default)]
    #[schemars(schema_with = "keyed_map_schema::<DevEnvName, DevEnv>")]
    pub envs: Option<BTreeMap<DevEnvName, DevEnv>>,
}

/// What installs and switches versions of programming tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum VersionManager {
    /// mise: 1 tool for most languages.
    Mise,
    /// Each language's own tool, such as rustup or uv.
    Native,
    /// Distro packages only.
    None,
}

/// A programming environment.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum DevEnvName {
    /// Node.js.
    Node,
    /// Bun.
    Bun,
    /// Deno.
    Deno,
    /// PHP.
    Php,
    /// Python.
    Python,
    /// Rust.
    Rust,
    /// Go.
    Go,
    /// Java.
    Java,
    /// Kotlin.
    Kotlin,
    /// Scala.
    Scala,
    /// Clojure.
    Clojure,
    /// Elixir, with Erlang/OTP.
    Elixir,
    /// .NET.
    Dotnet,
    /// `OCaml`.
    Ocaml,
    /// Zig.
    Zig,
    /// C and C++.
    Cpp,
    /// Lua.
    Lua,
    /// Ruby.
    Ruby,
    /// Haskell.
    Haskell,
}

/// Settings for 1 programming environment.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DevEnv {
    /// Version, such as `3.13`, `lts` or `latest`.
    pub version: Option<String>,
    /// Rust toolchain, such as `stable`.
    pub toolchain: Option<String>,
    /// What installs this environment, if not the `version_manager` above.
    pub manager: Option<DevEnvManager>,
    /// Package managers, such as `pnpm`.
    pub package_managers: Option<Vec<CatalogId>>,
    /// Extra tools, such as `ruff`.
    pub tools: Option<Vec<CatalogId>>,
    /// Rust components, such as `clippy`.
    pub components: Option<Vec<CatalogId>>,
    /// Frameworks, such as `laravel`.
    pub frameworks: Option<Vec<CatalogId>>,
}

/// What installs 1 programming environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DevEnvManager {
    /// mise.
    Mise,
    /// The language's own tool.
    Native,
    /// Distro package.
    Distro,
}

/// Gaming.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gaming {
    /// Game launchers.
    pub launchers: Option<Vec<GameLauncher>>,
    /// Wine, for Windows programs.
    pub wine: Option<bool>,
    /// Proton-GE, a community build of Steam's Windows support.
    pub proton_ge: Option<bool>,
    /// `GameMode`, which tunes the system while you play.
    pub gamemode: Option<bool>,
    /// `MangoHud`, which shows frame rate and temperatures.
    pub mangohud: Option<bool>,
    /// Device rules for game controllers.
    pub controller_rules: Option<bool>,
}

/// A game launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum GameLauncher {
    /// Steam.
    Steam,
    /// Lutris.
    Lutris,
    /// Heroic Games Launcher.
    Heroic,
}

/// Tools that manage the system after the install.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigManagement {
    /// Ansible.
    pub ansible: Option<Ansible>,
    /// Nix.
    pub nix: Option<Nix>,
}

/// Ansible.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ansible {
    /// Install Ansible.
    pub install: Option<bool>,
    /// Create a starter playbook from this config.
    pub scaffold: Option<bool>,
}

/// Nix.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Nix {
    /// Install the Nix package manager.
    pub install: Option<bool>,
    /// Add Home Manager and a starter `home.nix`.
    pub home_manager: Option<bool>,
}
