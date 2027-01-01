//! The `tuxsculpt` config: its Rust types and the JSON Schema generated from them.
//!
//! A config can be one layer on top of a preset or another file, so every field of a section is
//! optional, and a missing field means "not set here". Parsing never fills in defaults. Only items
//! in a list have required fields, because a layer replaces a whole list.
//!
//! Merge layers as JSON, then parse the result: `null` in a layer unsets a field, and [`Config`]
//! doesn't keep that. Whether the merged config is complete is checked after merging, not here.

mod check;
pub mod desktop;
pub mod hardware;
pub mod layers;
pub(crate) mod options;
pub mod security;
pub mod software;
pub mod storage;
pub mod system;
pub mod text;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use self::text::{HttpsUrl, PresetOrPath, Sha256};

/// A Linux system described as data. Every section is optional. A complete install needs `distro`
/// and `disk`, which can come from a preset or another config file.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "tuxsculpt config")]
pub struct Config {
    /// The JSON Schema for this file, used by editors.
    #[serde(rename = "$schema")]
    pub schema: Option<String>,
    /// A preset, file or web address to start from. This config's values win.
    pub extends: Option<Extends>,
    /// The base distro.
    pub distro: Option<system::Distro>,
    /// The kernel.
    #[serde(default, deserialize_with = "check::deserialize_checked")]
    pub kernel: Option<system::Kernel>,
    /// The init system.
    pub init: Option<system::Init>,
    /// Options for Gentoo.
    pub gentoo: Option<system::Gentoo>,
    /// Core system libraries.
    pub system_libs: Option<system::SystemLibs>,
    /// Where and how to install.
    pub disk: Option<storage::Disk>,
    /// Disk encryption.
    pub encryption: Option<storage::Encryption>,
    /// Bootloader and startup.
    pub boot: Option<system::Boot>,
    /// Options for Apple computers.
    pub apple: Option<hardware::Apple>,
    /// Installing next to Windows or macOS.
    pub dual_boot: Option<storage::DualBoot>,
    /// Language, time and keyboard.
    pub locale: Option<system::Locale>,
    /// Graphics drivers.
    pub graphics: Option<hardware::Graphics>,
    /// Devices and power.
    pub hardware: Option<hardware::Hardware>,
    /// Sound.
    pub audio: Option<hardware::Audio>,
    /// Network.
    pub network: Option<hardware::Network>,
    /// Printing and scanning.
    pub printing: Option<hardware::Printing>,
    /// User accounts.
    pub users: Option<security::Users>,
    /// Desktops and window managers.
    pub desktop: Option<desktop::Desktop>,
    /// Built-in shell setup.
    pub shell: Option<desktop::Shell>,
    /// Fonts.
    pub fonts: Option<desktop::Fonts>,
    /// Themes.
    pub themes: Option<desktop::Themes>,
    /// Your own dotfiles.
    pub dotfiles: Option<desktop::Dotfiles>,
    /// Package managers.
    pub package_management: Option<software::PackageManagement>,
    /// Programs to install.
    pub apps: Option<software::Apps>,
    /// Programming environments.
    pub dev_envs: Option<software::DevEnvs>,
    /// Security.
    pub security: Option<security::Security>,
    /// Gaming.
    pub gaming: Option<software::Gaming>,
    /// Tools that manage the system after the install.
    pub config_management: Option<software::ConfigManagement>,
    /// Privacy and Tor.
    pub privacy: Option<security::Privacy>,
    /// System services.
    pub services: Option<system::Services>,
    /// System snapshots.
    pub snapshots: Option<system::Snapshots>,
    /// Your own scripts and files.
    pub post_install: Option<system::PostInstall>,
}

impl Config {
    /// Returns the config without password hashes, which could be used to guess the passwords.
    #[must_use]
    pub fn without_password_hashes(&self) -> Self {
        let mut config = self.clone();
        let users = config.users.as_mut();
        let accounts = users.and_then(|users| users.accounts.as_mut());
        for account in accounts.into_iter().flatten() {
            account.password_hash = None;
        }
        config
    }
}

/// The config to start from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "Use a preset name, a file path, or an HTTPS address with its hash, like {\"url\": \"https://…\", \"sha256\": \"…\"}."
)]
pub enum Extends {
    /// A built-in preset or a local file.
    Local(PresetOrPath),
    /// A file on the web.
    Remote(RemoteConfig),
}

/// A config file on the web. The hash makes sure it's the file you reviewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteConfig {
    /// Where to download the file.
    pub url: HttpsUrl,
    /// The file's SHA-256 hash.
    pub sha256: Sha256,
}

/// Returns the JSON Schema for [`Config`]. Its `$id` is the file at this version's release tag.
#[must_use]
pub fn schema() -> serde_json::Value {
    let mut schema = schemars::schema_for!(Config);
    schema.insert(
        "$id".to_owned(),
        concat!(
            "https://raw.githubusercontent.com/jo-neves/tuxsculpt/v",
            env!("CARGO_PKG_VERSION"),
            "/schema/tuxsculpt.schema.json"
        )
        .into(),
    );
    schema.to_value()
}
