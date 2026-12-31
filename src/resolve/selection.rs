//! Finds the catalog entries a config chooses.
//!
//! Entries are named after config options, so most are found by walking the config as JSON: the
//! value `"pipewire"` at `audio.server` chooses `audio.server.pipewire`.

use serde_json::Value;

use super::{DEFAULT_NETWORK, GraphicsDriver, apple};
use crate::{
    catalog::{Availability, Catalog, FONTS, MONOSPACE, Route, Target, entries_for},
    config::{
        Config,
        hardware::AudioServer,
        software::{CredentialHelper, DevEnv, DevEnvManager, PackageManager, VersionManager},
        system::{DistroName, Firmware, Init, InputFramework},
    },
    detect::Hardware,
};

/// Lists that only accept catalog IDs. Below `dev_envs.envs`, see [`DEV_ENV_LISTS`].
const ID_LISTS: [&str; 4] = [
    "apps.catalog",
    FONTS,
    "printing.drivers",
    "system_libs.extra",
];
/// Lists of catalog IDs inside each programming environment.
const DEV_ENV_LISTS: [&str; 4] = ["components", "frameworks", "package_managers", "tools"];
const DEV_ENVS: &str = "dev_envs.envs.";
/// Language servers that only work with this version of their language, or a newer one.
const NEEDS_VERSION: [(&str, u32); 2] = [
    ("dev_envs.envs.dotnet.tools.csharp-ls", 10),
    ("dev_envs.envs.java.tools.jdtls", 21),
];
/// Sections with their own rules, handled separately.
const NOT_WALKED: [&str; 4] = [
    "apple",
    "graphics.gpus",
    "kernel",
    "locale.input_method.engines",
];

/// A catalog entry chosen by a config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The entry's path, such as `apps.catalog.firefox`. It may not exist.
    pub key: String,
    /// The config field that chose it, such as `apps.catalog[0]`.
    pub field: String,
    /// The entry that needs it, when the config didn't choose it itself.
    pub added_by: Option<String>,
}

pub(super) fn select(
    config: &Config,
    target: &Target,
    graphics: &[GraphicsDriver],
    hardware: Option<&Hardware>,
) -> Vec<Selection> {
    let distro = target.distro;
    // Asahi's installer brings the kernel, the firmware and the bootloader of these.
    let has_asahi = apple::is_apple_silicon(hardware);
    let mut selector = Selector {
        found: Vec::new(),
        skips_boot: has_asahi,
    };
    if !has_asahi {
        selector.kernel(config, distro);
    }
    if !super::is_image(config) && !has_asahi {
        selector.computer(config, distro, hardware);
    }
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let json = serde_json::to_value(config).expect("a config converts to JSON");
    selector.walk(&json, "", "");
    if has_asahi {
        selector.apple_silicon(config);
    } else {
        selector.apple(config);
    }
    selector.unlocking(config, distro);
    selector.default_network(config, distro);
    selector.input_engines(config);
    selector.git_tools(config);
    selector.version_managers(config);
    selector.language_servers(config, target);
    selector.nix(config);
    for driver in graphics {
        let name = serde_json::to_value(driver.driver).expect("a driver converts to JSON");
        if let Some(name) = name.as_str() {
            selector.add_known(&format!("graphics.gpus.driver.{name}"), &driver.field);
        }
    }
    selector.requirements();
    selector.found
}

struct Selector {
    found: Vec<Selection>,
    skips_boot: bool,
}

impl Selector {
    fn add(&mut self, key: &str, field: &str) {
        if self.found.iter().any(|selection| selection.key == key) {
            return;
        }
        self.found.push(Selection {
            key: key.to_owned(),
            field: field.to_owned(),
            added_by: None,
        });
    }

    fn add_known(&mut self, key: &str, field: &str) {
        if Catalog::get().entry(key).is_some() {
            self.add(key, field);
        }
    }

    /// Adds what unlocks swap and data partitions, which `cryptsetup` only recommends on Debian and
    /// Ubuntu. Without systemd, its own scripts do that.
    fn unlocking(&mut self, config: &Config, distro: DistroName) {
        const ENCRYPTED: [&str; 2] = ["encryption.luks", "privacy.amnesic.swap.random-key"];
        if !distro.uses_apt() || config.init != Some(Init::Systemd) {
            return;
        }
        let encrypted = self
            .found
            .iter()
            .find(|found| ENCRYPTED.contains(&found.key.as_str()));
        if let Some(field) = encrypted.map(|found| found.field.clone()) {
            self.add("encryption.at_start", &field);
        }
    }

    /// Adds what connects the system when no network manager does, on the distros that have it.
    fn default_network(&mut self, config: &Config, distro: DistroName) {
        let network = config.network.as_ref();
        let has_manager = network.is_some_and(|network| network.manager.is_some());
        if !has_manager && is_available(DEFAULT_NETWORK, distro) {
            self.add(DEFAULT_NETWORK, "network.manager");
        }
    }

    /// Visits a value at `path`, which is the same for every item in a list, and at `field`, which
    /// includes list positions.
    fn walk(&mut self, value: &Value, path: &str, field: &str) {
        if NOT_WALKED.contains(&path) || self.skips_boot && path == "boot" {
            return;
        }
        match value {
            Value::Object(fields) => {
                // A map key, such as `node` in `dev_envs.envs`.
                self.add_known(path, field);
                for (name, value) in fields {
                    self.walk(value, &join(path, name), &join(field, name));
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    self.walk(item, path, &format!("{field}[{index}]"));
                }
            }
            Value::Bool(true) => self.add_known(path, field),
            Value::String(text) if path == MONOSPACE => {
                self.add(&join(entries_for(path), text), field);
            }
            Value::String(text) if is_id_list(path) => self.add(&join(path, text), field),
            Value::String(text) => {
                // Partitions use the same filesystems as the main disk.
                let path = path.replace("disk.partitions.", "disk.");
                self.add_known(&join(&path, text), field);
            }
            Value::Null | Value::Bool(false) | Value::Number(_) => {}
        }
    }

    fn kernel(&mut self, config: &Config, distro: DistroName) {
        let Some(kernel) = &config.kernel else {
            return;
        };
        if kernel.is_from_source() {
            self.add("kernel.build.source", "kernel.build");
            if kernel.fallback_kernel == Some(false) {
                return;
            }
            let lts = "kernel.official.lts";
            let key = if is_available(lts, distro) {
                lts
            } else {
                "kernel.official.default"
            };
            self.add(key, "kernel.fallback_kernel");
            return;
        }
        let source = kernel.source.as_ref().map_or("official", |id| id.as_str());
        let variant = kernel.variant.as_ref().map_or("default", |id| id.as_str());
        let field = if kernel.variant.is_some() {
            "kernel.variant"
        } else {
            "kernel.source"
        };
        self.add(&format!("kernel.{source}.{variant}"), field);
    }

    /// Adds what the computer itself needs.
    fn computer(&mut self, config: &Config, distro: DistroName, hardware: Option<&Hardware>) {
        let options = config.hardware.as_ref();
        let virtual_machine = hardware.and_then(|hardware| hardware.virtual_machine.as_deref());
        if let Some(name) = virtual_machine {
            let key = format!("hardware.guest_tools.{name}");
            let is_wanted = options.is_none_or(|options| options.guest_tools != Some(false));
            if is_wanted && is_available(&key, distro) {
                self.add(&key, "hardware.guest_tools");
            }
            return;
        }
        self.add("hardware.firmware", "hardware");
        if apple::is_t2(config) || hardware.is_some_and(Hardware::is_mac) {
            self.add("apple.firmware", "hardware");
        }
        if options.is_some_and(|options| options.microcode == Some(false)) {
            return;
        }
        let vendor = hardware.and_then(|hardware| hardware.cpu.vendor.as_deref());
        for (id, name) in [("GenuineIntel", "intel"), ("AuthenticAMD", "amd")] {
            // An unknown processor gets both. Each one ignores the other's processors.
            if hardware.is_none() || vendor == Some(id) {
                self.add(&format!("hardware.microcode.{name}"), "hardware.microcode");
            }
        }
    }

    /// Adds what the smallest system of Asahi's installer leaves out.
    fn apple_silicon(&mut self, config: &Config) {
        if config.graphics.is_some() {
            self.add("apple.silicon.graphics", "graphics");
        }
        let audio = config.audio.as_ref().and_then(|audio| audio.server);
        if audio == Some(AudioServer::Pipewire) {
            self.add("apple.silicon.sound", "audio.server");
        }
    }

    /// Adds the drivers of a Mac. The ones with a T2 chip have other fans and speakers.
    fn apple(&mut self, config: &Config) {
        let is_t2 = apple::is_t2(config);
        let audio = config.audio.as_ref().and_then(|audio| audio.server);
        if is_t2 && !matches!(audio, None | Some(AudioServer::None)) {
            self.add("apple.t2.sound", "audio.server");
        }
        let Some(options) = &config.apple else {
            return;
        };
        let fans = if is_t2 {
            "apple.t2.fan_control"
        } else {
            "apple.fan_control"
        };
        for (option, key, field) in [
            (
                options.broadcom_wifi,
                "apple.broadcom_wifi",
                "apple.broadcom_wifi",
            ),
            (options.fan_control, fans, "apple.fan_control"),
            (
                options.facetime_camera,
                "apple.facetime_camera",
                "apple.facetime_camera",
            ),
            (
                options.wifi_firmware,
                "apple.wifi_firmware",
                "apple.wifi_firmware",
            ),
        ] {
            if option == Some(true) {
                self.add(key, field);
            }
        }
    }

    fn input_engines(&mut self, config: &Config) {
        let Some(input_method) = config
            .locale
            .as_ref()
            .and_then(|locale| locale.input_method.as_ref())
        else {
            return;
        };
        // Without a framework, validation asks for one.
        let Some(framework) = input_method.framework else {
            return;
        };
        let framework = match framework {
            InputFramework::Fcitx5 => "fcitx5",
            InputFramework::Ibus => "ibus",
        };
        for (index, engine) in input_method.engines.iter().flatten().enumerate() {
            self.add(
                &format!(
                    "locale.input_method.engines.{framework}.{}",
                    engine.as_str()
                ),
                &format!("locale.input_method.engines[{index}]"),
            );
        }
    }

    fn git_tools(&mut self, config: &Config) {
        let Some(git) = config.apps.as_ref().and_then(|apps| apps.git.as_ref()) else {
            return;
        };
        self.add("apps.catalog.git", "apps.git");
        if git.lfs == Some(true) {
            self.add("apps.catalog.git-lfs", "apps.git.lfs");
        }
        if git.pager.as_deref() == Some("delta") {
            self.add("apps.catalog.delta", "apps.git.pager");
        }
        match git.credential_helper {
            Some(CredentialHelper::Gh) => {
                self.add("apps.catalog.gh", "apps.git.credential_helper");
            }
            Some(CredentialHelper::Glab) => {
                self.add("apps.catalog.glab", "apps.git.credential_helper");
            }
            Some(CredentialHelper::None | CredentialHelper::Libsecret) | None => {}
        }
    }

    /// Adds mise when an environment asks for it, even if the others don't use it.
    fn version_managers(&mut self, config: &Config) {
        for (name, env) in dev_envs(config) {
            // The tools of a language can come from mise even when the language doesn't.
            let has_mise = || {
                let env = format!("{DEV_ENVS}{name}");
                let tools = format!("{env}.");
                let mut entries = Catalog::get().entries();
                entries.any(|(key, entry)| {
                    (key == env || key.starts_with(&tools)) && entry.uses_mise()
                })
            };
            if env.manager == Some(DevEnvManager::Mise) && has_mise() {
                self.add(
                    "dev_envs.version_manager.mise",
                    &format!("{DEV_ENVS}{name}.manager"),
                );
            }
        }
    }

    /// Adds what gives editors code completion for each environment, where there's something.
    fn language_servers(&mut self, config: &Config, target: &Target) {
        const FIELD: &str = "dev_envs.language_servers";
        let options = config.dev_envs.as_ref();
        if options.is_none_or(|options| options.language_servers != Some(true)) {
            return;
        }
        for (name, _) in dev_envs(config) {
            let route = route_of(config, &name);
            let env = format!("{DEV_ENVS}{name}.");
            let servers = Catalog::get().entries().filter(|(key, entry)| {
                let is_available = matches!(
                    entry.availability_by(target, route),
                    Availability::Available(_)
                );
                key.starts_with(&env)
                    && entry.language_server
                    && is_available
                    && needed_version(config, key).is_none()
            });
            for (key, _) in servers {
                self.add(key, FIELD);
            }
        }
    }

    /// Adds Nix when the config lists packages for it. The planner adds the other managers, which
    /// aren't in the catalog.
    fn nix(&mut self, config: &Config) {
        let custom = config.apps.as_ref().and_then(|apps| apps.custom.as_ref());
        if custom.is_some_and(|custom| custom.contains_key(&PackageManager::Nix)) {
            self.add("config_management.nix.install", "apps.custom.nix");
        }
    }

    /// Adds what the chosen entries need, and what those need.
    fn requirements(&mut self) {
        let mut next = 0;
        while let Some(selection) = self.found.get(next).cloned() {
            next += 1;
            let Some(entry) = Catalog::get().entry(&selection.key) else {
                continue;
            };
            for required in &entry.requires {
                if self.found.iter().any(|found| &found.key == required) {
                    continue;
                }
                self.found.push(Selection {
                    key: required.clone(),
                    field: selection.field.clone(),
                    added_by: Some(selection.key.clone()),
                });
            }
        }
    }
}

/// Returns every programming environment in a config, with its name in the catalog.
fn dev_envs(config: &Config) -> impl Iterator<Item = (String, &DevEnv)> {
    let envs = config.dev_envs.iter().flat_map(|envs| &envs.envs);
    envs.flatten()
        .map(|(name, env)| (format!("{name:?}").to_lowercase(), env))
}

/// Returns the environment that a catalog entry belongs to, such as the one of
/// `dev_envs.envs.python.tools.ruff`.
pub(super) fn dev_env<'a>(config: &'a Config, key: &str) -> Option<&'a DevEnv> {
    let name = key.strip_prefix(DEV_ENVS)?.split('.').next()?;
    let mut envs = dev_envs(config);
    envs.find_map(|(env, options)| (env == name).then_some(options))
}

/// Returns the version that a language server needs, when the config asks for an older one.
pub(super) fn needed_version(config: &Config, key: &str) -> Option<u32> {
    let (_, needed) = NEEDS_VERSION.iter().find(|(server, _)| *server == key)?;
    let version = dev_env(config, key)?.version.as_ref()?;
    // "latest" and "lts" are new enough.
    let major: u32 = version.split('.').next()?.parse().ok()?;
    (major < *needed).then_some(*needed)
}

/// Returns what manages the language of a selection. Extras follow their environment.
pub(super) fn route(config: &Config, selection: &Selection) -> Route {
    // Something else needs it, and works with any version.
    if selection.added_by.is_some() {
        return Route::Distro;
    }
    selection
        .key
        .strip_prefix(DEV_ENVS)
        .and_then(|rest| rest.split('.').next())
        .map_or(Route::Distro, |name| route_of(config, name))
}

/// Returns what manages the environment `name`.
fn route_of(config: &Config, name: &str) -> Route {
    let own = dev_env(config, &format!("{DEV_ENVS}{name}")).and_then(|env| env.manager);
    let options = config.dev_envs.as_ref();
    match (own, options.and_then(|options| options.version_manager)) {
        (Some(DevEnvManager::Mise), _) | (None, Some(VersionManager::Mise)) => Route::Mise,
        // Without a choice, each language works the way its own guides say.
        (Some(DevEnvManager::Native), _) | (None, Some(VersionManager::Native) | None) => {
            Route::Native
        }
        (Some(DevEnvManager::Distro), _) | (None, Some(VersionManager::None)) => Route::Distro,
    }
}

fn is_available(key: &str, distro: DistroName) -> bool {
    let entry = Catalog::get().entry(key);
    entry.is_some_and(|entry| {
        matches!(
            entry.availability(&any_target(distro)),
            Availability::Available(_)
        )
    })
}

/// Returns a system with `distro` whose details don't matter yet.
fn any_target(distro: DistroName) -> Target {
    Target {
        distro,
        release: String::new(),
        nvidia_branch: String::new(),
        // Only decides which packages a bootloader needs.
        firmware: Firmware::Uefi,
        // Only decides which build of a package to install.
        x86_level: None,
        // Checked with the rest of the config.
        is_apple_silicon: false,
        // Checked with the rest of the config.
        init: Init::Systemd,
        is_musl: false,
    }
}

fn is_id_list(path: &str) -> bool {
    if let Some((_, list)) = path
        .strip_prefix(DEV_ENVS)
        .and_then(|rest| rest.split_once('.'))
    {
        return DEV_ENV_LISTS.contains(&list);
    }
    ID_LISTS.contains(&path)
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        return name.to_owned();
    }
    format!("{parent}.{name}")
}
