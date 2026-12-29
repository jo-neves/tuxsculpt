//! Programming environments.

use super::Checker;
use crate::{
    catalog::{Availability, Catalog, Source},
    config::software::{DevEnv, DevEnvName},
    diagnostic::Diagnostic,
    resolve::Selection,
};

/// Environments whose managers know a long-term version by this name.
const WITH_LTS: [&str; 2] = ["node", "dotnet"];
const LTS: &str = "lts";
const JAVA: &str = "dev_envs.envs.java";
/// Languages that run on Java, and bring one.
const ON_JAVA: [&str; 3] = [
    "dev_envs.envs.clojure",
    "dev_envs.envs.kotlin",
    "dev_envs.envs.scala",
];

impl Checker<'_> {
    pub(super) fn dev_envs(&mut self) {
        self.home_folders();
        let Some(options) = &self.config.dev_envs else {
            return;
        };
        for (name, env) in options.envs.iter().flatten() {
            self.versions(*name, env);
        }
        self.java();
        self.server_versions();
        if options.language_servers == Some(true) {
            for name in options.envs.iter().flat_map(|envs| envs.keys()) {
                self.language_server(*name);
            }
        }
    }

    /// Checks the version of an environment.
    fn versions(&mut self, name: DevEnvName, env: &DevEnv) {
        let id = id(name);
        let key = format!("dev_envs.envs.{id}");
        if name == DevEnvName::Rust && env.version.is_some() && env.toolchain.is_some() {
            let message = "Rust has a version and a toolchain, which are the same thing.";
            self.report(
                Diagnostic::error("conflict", &format!("{key}.toolchain"), message.to_owned())
                    .fix("Keep one of them."),
            );
        }
        for (field, version) in [("version", &env.version), ("toolchain", &env.toolchain)] {
            let Some(version) = version else {
                continue;
            };
            let path = format!("{key}.{field}");
            if !is_version(version) {
                let message = format!("\"{version}\" isn't a version.");
                self.report(
                    Diagnostic::error("invalid_version", &path, message)
                        .fix("Use a version such as \"3.13\", or \"latest\"."),
                );
                continue;
            }
            if version == LTS && !WITH_LTS.contains(&id.as_str()) {
                let message = "Only Node.js and .NET have a version named \"lts\".";
                self.report(
                    Diagnostic::error("invalid_version", &path, message.to_owned())
                        .fix("Use a version such as \"21\", or \"latest\"."),
                );
                continue;
            }
            let is_toolchain_of_rust = field == "version" || name == DevEnvName::Rust;
            if !is_toolchain_of_rust || !self.uses_version(&key) {
                let message = format!(
                    "It isn't used, because {} decides the version here.",
                    self.distro
                );
                self.report(
                    Diagnostic::warning("version_not_used", &path, message).fix(
                        "Remove it, or set \"dev_envs.version_manager\" to \"mise\" where mise has this language.",
                    ),
                );
            }
        }
    }

    /// Returns where an environment or its extra is installed from.
    fn sources(&self, selection: &Selection) -> Vec<Source> {
        let entry = Catalog::get().entry(&selection.key);
        match entry.map(|entry| self.resolved.availability(selection, entry)) {
            Some(Availability::Available(sources)) => sources,
            _ => Vec::new(),
        }
    }

    fn sources_of(&self, key: &str) -> Vec<Source> {
        let mut selections = self.resolved.selections.iter();
        let selection = selections.find(|selection| selection.key == key);
        selection.map_or_else(Vec::new, |selection| self.sources(selection))
    }

    /// Returns whether what installs an environment asks for a version.
    fn uses_version(&self, key: &str) -> bool {
        self.sources_of(key).iter().any(|source| match source {
            Source::Mise(text) | Source::Recipe(text) => text.contains(Source::VERSION),
            _ => false,
        })
    }

    /// Kotlin and others bring a Java from their own manager, which shouldn't hide the chosen one.
    fn java(&mut self) {
        let of_java = self.sources_of(JAVA);
        if of_java.is_empty() {
            return;
        }
        let manager = |sources: &[Source]| {
            sources.iter().find_map(|source| match source {
                Source::Mise(tool) if is_java(tool) => Some("mise"),
                Source::Recipe(recipe) if is_java(recipe.trim_start_matches("sdkman ")) => {
                    Some("SDKMAN!")
                }
                _ => None,
            })
        };
        let own = manager(&of_java);
        for key in ON_JAVA {
            let other = manager(&self.sources_of(key));
            if other.is_none() || other == own {
                continue;
            }
            let message = "Java would be installed by 2 managers, and hide itself.".to_owned();
            self.report(
                Diagnostic::error("conflict", &format!("{key}.manager"), message)
                    .fix("Use the same \"manager\" for it as for \"java\"."),
            );
        }
    }

    /// Checks that chosen language servers work with the chosen version of their language.
    fn server_versions(&mut self) {
        for selection in &self.resolved.selections {
            let Some(needed) = self.resolved.needed_version(&selection.key) else {
                continue;
            };
            let Some((env, server)) = selection.key.split_once(".tools.") else {
                continue;
            };
            // Otherwise the distro decides the version.
            if !self.uses_version(env) {
                continue;
            }
            let message = format!("\"{server}\" needs version {needed} or newer.");
            self.report(
                Diagnostic::error("conflict", &format!("{env}.version"), message)
                    .fix("Use a newer version, or remove the tool."),
            );
        }
    }

    fn language_server(&mut self, name: DevEnvName) {
        let id = id(name);
        let env = format!("dev_envs.envs.{id}.");
        let mut catalog = Catalog::get().entries();
        let has_any = catalog.any(|(key, entry)| key.starts_with(&env) && entry.language_server);
        let is_chosen = self.resolved.selections.iter().any(|selection| {
            let entry = Catalog::get().entry(&selection.key);
            selection.key.starts_with(&env) && entry.is_some_and(|entry| entry.language_server)
        });
        if has_any && !is_chosen {
            let message =
                format!("There's no language server for \"{id}\" here, so it's left out.");
            self.report(
                Diagnostic::warning("no_language_server", "dev_envs.language_servers", message)
                    .fix("Nothing to change if you don't need it."),
            );
        }
    }

    /// Points out what's left out because it goes into the users' home folders, and there are none.
    fn home_folders(&mut self) {
        let users = self.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        if accounts.is_some_and(|accounts| !accounts.is_empty()) {
            return;
        }
        let selections = &self.resolved.selections;
        let fields: Vec<_> = selections
            .iter()
            .filter(|selection| self.sources(selection).iter().any(Source::is_for_users))
            .map(|selection| selection.field.clone())
            .collect();
        for field in fields {
            let message =
                "It's installed for each user, and the config has none, so it's left out.";
            self.report(
                Diagnostic::warning("needs_user", &field, message.to_owned())
                    .fix("Add a user to \"users.accounts\"."),
            );
        }
    }
}

/// Returns an environment's name in the config.
fn id(name: DevEnvName) -> String {
    format!("{name:?}").to_lowercase()
}

fn is_java(tool: &str) -> bool {
    tool.trim_end_matches(Source::VERSION)
        .trim_end_matches(['@', ' '])
        == "java"
}

/// Returns whether a text can be a version. It's passed to other programs, so it can't be an option
/// or several words.
fn is_version(text: &str) -> bool {
    let is_allowed =
        |character: char| character.is_ascii_alphanumeric() || ".-+_".contains(character);
    text.starts_with(|first: char| first.is_ascii_alphanumeric()) && text.chars().all(is_allowed)
}
