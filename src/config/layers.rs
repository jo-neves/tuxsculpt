//! Builds one config from files, presets, web addresses and command-line values.
//!
//! Layers are merged as JSON (RFC 7396): a later layer wins, replaces whole lists, and unsets a
//! field with `null`. What a file extends is merged right before the file itself.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Config, Extends, text::CatalogId};
use crate::diagnostic::Diagnostic;

const PRESETS: [(&str, &str); 18] = [
    (
        "alpine-server",
        include_str!("../../presets/alpine-server.json"),
    ),
    (
        "build-your-own",
        include_str!("../../presets/build-your-own.json"),
    ),
    (
        "cachyos-like",
        include_str!("../../presets/cachyos-like.json"),
    ),
    (
        "debian-server",
        include_str!("../../presets/debian-server.json"),
    ),
    (
        "debian-xfce",
        include_str!("../../presets/debian-xfce.json"),
    ),
    (
        "dev-workstation",
        include_str!("../../presets/dev-workstation.json"),
    ),
    (
        "endeavouros-like",
        include_str!("../../presets/endeavouros-like.json"),
    ),
    ("fedora-kde", include_str!("../../presets/fedora-kde.json")),
    (
        "fedora-workstation",
        include_str!("../../presets/fedora-workstation.json"),
    ),
    ("gaming", include_str!("../../presets/gaming.json")),
    (
        "kubuntu-like",
        include_str!("../../presets/kubuntu-like.json"),
    ),
    (
        "linuxmint-cinnamon-like",
        include_str!("../../presets/linuxmint-cinnamon-like.json"),
    ),
    ("lmde-like", include_str!("../../presets/lmde-like.json")),
    (
        "manjaro-kde-like",
        include_str!("../../presets/manjaro-kde-like.json"),
    ),
    (
        "omarchy-like",
        include_str!("../../presets/omarchy-like.json"),
    ),
    ("popos-like", include_str!("../../presets/popos-like.json")),
    (
        "privacy-tor",
        include_str!("../../presets/privacy-tor.json"),
    ),
    (
        "ubuntu-desktop",
        include_str!("../../presets/ubuntu-desktop.json"),
    ),
];

/// Fields that hold the path of a file on this computer. `*` stands for every item in a list.
const LOCAL_PATHS: [&[&str]; 7] = [
    &["apps", "file"],
    &["disk", "image", "path"],
    &["kernel", "config", "fragments", "*"],
    &["kernel", "patches", "*"],
    &["network", "proxy", "ca_certificate"],
    &["post_install", "files", "*", "source"],
    &["post_install", "scripts", "*"],
];
/// Holds either a fixed word or a path, so it's only a path when it looks like one.
const KERNEL_CONFIG_BASE: &[&str] = &["kernel", "config", "base"];

/// Where configs come from besides local files.
pub trait Inputs {
    /// Reads all of standard input.
    ///
    /// # Errors
    ///
    /// Returns the reason it can't be read.
    fn read_stdin(&self) -> Result<String, String>;

    /// Downloads a file over HTTPS.
    ///
    /// # Errors
    ///
    /// Returns the reason it can't be downloaded.
    fn download(&self, url: &str) -> Result<Vec<u8>, String>;
}

/// Returns the names of the built-in presets.
pub fn preset_names() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|(name, _)| *name)
}

/// Returns a built-in preset as JSON text.
#[must_use]
pub fn preset(name: &str) -> Option<&'static str> {
    PRESETS
        .iter()
        .find(|(preset, _)| *preset == name)
        .map(|(_, text)| *text)
}

/// Loads `sources` in order, then applies the `field=value` pairs in `set`.
///
/// A source is a file path, a preset name, `-` for standard input, or
/// `https://…#sha256=<hash>`.
///
/// # Errors
///
/// Returns the first problem found. Whether the config is complete isn't checked here.
pub fn load(sources: &[String], set: &[String], inputs: &dyn Inputs) -> Result<Config, Diagnostic> {
    let mut merged = json!({});
    for source in sources {
        let source = Source::from_argument(source)?;
        merge_source(&mut merged, &source, inputs, &mut Vec::new())?;
    }
    for pair in set {
        json_patch::merge(&mut merged, &set_layer(pair)?);
    }
    add_app_file(&mut merged)?;
    if let Some(fields) = merged.as_object_mut() {
        // They only matter while loading.
        fields.remove("$schema");
        fields.remove("extends");
    }
    parse(&merged)
}

/// Reads one config as it's written, for editing. What it extends isn't merged in.
///
/// # Errors
///
/// Returns why it can't be read or isn't a config.
pub(crate) fn read_document(source: &str, inputs: &dyn Inputs) -> Result<Value, Diagnostic> {
    let source = Source::from_argument(source)?;
    if let Source::Preset(name) = &source {
        return Ok(json!({ "extends": name }));
    }
    let label = source.label();
    let text = source.read(inputs)?;
    let layer: Value = serde_json::from_str(&text).map_err(|error| {
        Diagnostic::general("invalid_json", format!("This isn't valid JSON: {error}."))
            .in_file(&label)
    })?;
    parse_layer(&layer).map_err(|error| error.in_file(&label))?;
    Ok(layer)
}

/// Rewrites the relative paths in `layer`, as written in `file`, so they work from anywhere.
pub(crate) fn rebase(layer: &mut Value, file: &str) {
    let source = Source::File(file.to_owned());
    // Only a file from the web can't have local paths.
    let _ = resolve_local_paths(layer, &source);
    if let Some(Value::String(base)) = layer.get_mut("extends")
        && looks_like_a_path(base)
    {
        *base = relative_to(&folder_of(file), base);
    }
}

/// Where one layer comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Stdin,
    File(String),
    Preset(String),
    Remote { url: String, sha256: String },
}

impl Source {
    /// Reads a `-c` argument.
    fn from_argument(argument: &str) -> Result<Self, Diagnostic> {
        if argument == "-" {
            return Ok(Self::Stdin);
        }
        if argument.contains("://") {
            let pinned = argument
                .split_once("#sha256=")
                .filter(|(url, hash)| url.starts_with("https://") && is_sha256(hash));
            let Some((url, sha256)) = pinned else {
                return Err(Diagnostic::general(
                    "unpinned_url",
                    "A config from the web needs HTTPS and its SHA-256 hash.".to_owned(),
                )
                .fix("Add the hash to the address, like \"https://example.com/my.json#sha256=<hash>\"."));
            };
            return Ok(Self::Remote {
                url: url.to_owned(),
                sha256: sha256.to_owned(),
            });
        }
        if preset(argument).is_some() && !Path::new(argument).exists() {
            return Ok(Self::Preset(argument.to_owned()));
        }
        Ok(Self::File(argument.to_owned()))
    }

    /// Reads the `extends` field of the layer loaded from `self`.
    fn extended(&self, extends: Extends) -> Result<Self, Diagnostic> {
        let name = match extends {
            Extends::Remote(remote) => {
                return Ok(Self::Remote {
                    url: remote.url.into(),
                    sha256: remote.sha256.into(),
                });
            }
            Extends::Local(name) => String::from(name),
        };
        if preset(&name).is_some() {
            return Ok(Self::Preset(name));
        }
        if !looks_like_a_path(&name) {
            return Err(unknown_preset(&name).in_file(&self.label()));
        }
        match self {
            Self::Remote { .. } => Err(remote_local_path("extends").in_file(&self.label())),
            Self::File(file) => Ok(Self::File(relative_to(&folder_of(file), &name))),
            Self::Stdin | Self::Preset(_) => Ok(Self::File(name)),
        }
    }

    fn read(&self, inputs: &dyn Inputs) -> Result<String, Diagnostic> {
        match self {
            Self::Preset(name) => preset(name)
                .map(str::to_owned)
                .ok_or_else(|| unknown_preset(name)),
            Self::Stdin => inputs.read_stdin().map_err(|reason| {
                Diagnostic::general(
                    "unreadable_file",
                    format!("Couldn't read the config from standard input: {reason}."),
                )
            }),
            Self::File(path) => std::fs::read_to_string(path).map_err(|error| {
                Diagnostic::general("unreadable_file", format!("Couldn't read {path}: {error}."))
                    .fix("Check the file's path and permissions.")
            }),
            Self::Remote { url, sha256 } => {
                let bytes = inputs.download(url).map_err(|reason| {
                    Diagnostic::general(
                        "download_failed",
                        format!("Couldn't download {url}: {reason}."),
                    )
                    .fix("Check the address and your connection, then try again.")
                })?;
                if crate::text::hex(&Sha256::digest(&bytes)) != *sha256 {
                    return Err(Diagnostic::general(
                        "hash_mismatch",
                        format!("{url} doesn't match its SHA-256 hash, so it wasn't used."),
                    )
                    .fix("The file changed. Review it, then update the hash."));
                }
                String::from_utf8(bytes).map_err(|_| {
                    Diagnostic::general("invalid_json", format!("{url} isn't a text file."))
                })
            }
        }
    }

    /// Returns the same source for every path that leads to the same file, to find loops.
    fn identity(&self) -> Self {
        let Self::File(path) = self else {
            return self.clone();
        };
        // Reading a file that doesn't exist explains the problem later.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        Self::File(path.display().to_string())
    }

    /// Returns what to call this source in messages.
    fn label(&self) -> String {
        match self {
            Self::Stdin => "standard input".to_owned(),
            Self::File(path) => path.clone(),
            Self::Preset(name) => format!("preset {name}"),
            Self::Remote { url, .. } => url.clone(),
        }
    }
}

/// Merges a source into `merged`, after everything it extends. `chain` holds the sources that led
/// here.
fn merge_source(
    merged: &mut Value,
    source: &Source,
    inputs: &dyn Inputs,
    chain: &mut Vec<Source>,
) -> Result<(), Diagnostic> {
    let label = source.label();
    tracing::debug!(config = label, "Reading a config");
    let identity = source.identity();
    if chain.contains(&identity) {
        return Err(Diagnostic::error(
            "extends_loop",
            "extends",
            "This config extends itself, directly or through another file.".to_owned(),
        )
        .fix("Remove one of the \"extends\" fields.")
        .in_file(&label));
    }
    chain.push(identity);

    let text = source.read(inputs)?;
    let mut layer: Value = serde_json::from_str(&text).map_err(|error| {
        Diagnostic::general("invalid_json", format!("This isn't valid JSON: {error}."))
            .in_file(&label)
    })?;
    // Checked here as well as after merging, to say which file a problem is in.
    let config = parse_layer(&layer).map_err(|error| error.in_file(&label))?;
    resolve_local_paths(&mut layer, source)?;

    if let Some(extends) = config.extends {
        merge_source(merged, &source.extended(extends)?, inputs, chain)?;
    }
    json_patch::merge(merged, &layer);
    Ok(())
}

/// Turns JSON into a config.
fn parse(json: &Value) -> Result<Config, Diagnostic> {
    serde_path_to_error::deserialize(json).map_err(|error| {
        let path = error.path().to_string();
        let message = sentence(&error.into_inner().to_string());
        if path == "." {
            return Diagnostic::general("invalid_value", message);
        }
        Diagnostic::error("invalid_value", &path, message)
    })
}

/// Checks 1 layer. An entry of a map can be `null` there, to remove the one of an earlier layer.
fn parse_layer(layer: &Value) -> Result<Config, Diagnostic> {
    let mut checked = layer.clone();
    // An empty entry takes its place, so that a misspelled name is still a problem.
    for (map, empty) in [("/dev_envs/envs", json!({})), ("/apps/custom", json!([]))] {
        let entries = checked.pointer_mut(map).and_then(Value::as_object_mut);
        for entry in entries.into_iter().flat_map(|entries| entries.values_mut()) {
            if entry.is_null() {
                *entry = empty.clone();
            }
        }
    }
    parse(&checked)
}

/// Reads a `field=value` pair. The value is JSON, or plain text when it isn't valid JSON.
fn set_layer(pair: &str) -> Result<Value, Diagnostic> {
    let usable = pair
        .split_once('=')
        .filter(|(path, _)| path.split('.').all(|name| !name.is_empty()));
    let Some((path, value)) = usable else {
        // The text may hold a secret, so it isn't repeated here.
        return Err(Diagnostic::general(
            "invalid_set",
            "A \"--set\" value isn't in the form \"field=value\".".to_owned(),
        )
        .fix("Write the field's full path, like \"--set kernel.variant=lts\"."));
    };
    if path == "extends" {
        return Err(Diagnostic::error(
            "invalid_set",
            "extends",
            "\"--set\" can't change what a config extends.".to_owned(),
        )
        .fix("Add the other config with \"-c\", before the ones that change it."));
    }
    let nested = |value: Value| {
        path.rsplit('.')
            .fold(value, |inner, name| json!({ name: inner }))
    };
    let as_text = nested(Value::String(value.to_owned()));
    let Ok(parsed) = serde_json::from_str::<Value>(value) else {
        return parse_layer(&as_text).map(|_| as_text);
    };
    let as_json = nested(parsed);
    match parse_layer(&as_json) {
        Ok(_) => Ok(as_json),
        // `distro.release=13` reads as a number, but the field holds text.
        Err(_) if parse_layer(&as_text).is_ok() => Ok(as_text),
        Err(error) => Err(error),
    }
}

/// Moves the IDs in the file at `apps.file` into `apps.catalog`.
fn add_app_file(config: &mut Value) -> Result<(), Diagnostic> {
    let Some(apps) = config.get_mut("apps").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let Some(Value::String(path)) = apps.remove("file") else {
        return Ok(());
    };
    let invalid = |message: String| Diagnostic::error("invalid_app_file", "apps.file", message);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| invalid(format!("Couldn't read {path}: {error}.")))?;
    let ids: Vec<CatalogId> = serde_json::from_str(&text).map_err(|_| {
        invalid(format!("{path} isn't a list of catalog IDs."))
            .fix("Use a JSON list, like [\"gimp\", \"vlc\"].")
    })?;
    let listed = apps.entry("catalog").or_insert_with(|| json!([]));
    let Some(listed) = listed.as_array_mut() else {
        return Ok(());
    };
    let mut seen: BTreeSet<String> = listed
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    for id in ids.into_iter().map(String::from) {
        if seen.insert(id.clone()) {
            listed.push(Value::String(id));
        }
    }
    Ok(())
}

/// Returns the options of `config` that name a file on this computer.
pub(crate) fn local_files(config: &Config) -> Vec<String> {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let mut config = serde_json::to_value(config).expect("a config converts to JSON");
    let mut fields = Vec::new();
    for pattern in LOCAL_PATHS.into_iter().chain([KERNEL_CONFIG_BASE]) {
        let mut paths = Vec::new();
        strings_at(&mut config, pattern, &mut paths);
        paths.retain(|path| pattern != KERNEL_CONFIG_BASE || looks_like_a_path(path));
        if !paths.is_empty() {
            fields.push(field_name(pattern));
        }
    }
    fields
}

/// Returns a pattern's field, without the positions in lists.
fn field_name(pattern: &[&str]) -> String {
    let names: Vec<_> = pattern
        .iter()
        .copied()
        .filter(|&name| name != "*")
        .collect();
    names.join(".")
}

/// Makes local paths relative to the current folder instead of the file that sets them.
fn resolve_local_paths(layer: &mut Value, source: &Source) -> Result<(), Diagnostic> {
    for pattern in LOCAL_PATHS.into_iter().chain([KERNEL_CONFIG_BASE]) {
        let mut paths = Vec::new();
        strings_at(layer, pattern, &mut paths);
        for path in paths {
            if pattern == KERNEL_CONFIG_BASE && !looks_like_a_path(path) {
                continue;
            }
            match source {
                Source::Remote { url, .. } => {
                    return Err(remote_local_path(&field_name(pattern)).in_file(url));
                }
                Source::File(file) => *path = relative_to(&folder_of(file), path),
                Source::Stdin | Source::Preset(_) => {}
            }
        }
    }
    Ok(())
}

/// Collects the strings at `pattern`, where `*` matches every item in a list.
fn strings_at<'a>(value: &'a mut Value, pattern: &[&str], found: &mut Vec<&'a mut String>) {
    match (pattern, value) {
        ([], Value::String(text)) => found.push(text),
        (["*", rest @ ..], Value::Array(items)) => {
            for item in items {
                strings_at(item, rest, found);
            }
        }
        ([name, rest @ ..], Value::Object(fields)) => {
            if let Some(field) = fields.get_mut(*name) {
                strings_at(field, rest, found);
            }
        }
        _ => {}
    }
}

fn folder_of(file: &str) -> String {
    Path::new(file)
        .parent()
        .map_or_default(|folder| folder.display().to_string())
}

/// Joins with `/`, which Windows accepts too, so plans look the same on every OS.
fn relative_to(folder: &str, path: &str) -> String {
    if folder.is_empty() || path.starts_with('/') || Path::new(path).is_absolute() {
        return path.to_owned();
    }
    let path = path.strip_prefix("./").unwrap_or(path);
    format!("{}/{path}", folder.trim_end_matches('/'))
}

fn looks_like_a_path(text: &str) -> bool {
    let has_json_extension = Path::new(text)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    text.contains(['/', '\\']) || has_json_extension
}

fn is_sha256(text: &str) -> bool {
    super::text::Sha256::try_from(text.to_owned()).is_ok()
}

pub(crate) fn unknown_preset(name: &str) -> Diagnostic {
    let names: Vec<_> = preset_names().collect();
    let closest = crate::text::closest(name, preset_names())
        .map_or_default(|closest| format!("Did you mean \"{closest}\"? "));
    Diagnostic::error(
        "unknown_preset",
        "extends",
        format!("There's no preset named \"{name}\"."),
    )
    .fix(format!(
        "{closest}Presets: {}. For a file, use a path like \"./{name}.json\".",
        names.join(", ")
    ))
}

fn remote_local_path(field: &str) -> Diagnostic {
    Diagnostic::error(
        "remote_local_path",
        field,
        "A config from the web can't use files on your computer.".to_owned(),
    )
    .fix("Download the config and its files, review them, then use the local copy.")
}

/// Turns a parser message into a sentence.
fn sentence(message: &str) -> String {
    let mut characters = message.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    let end = if message.ends_with('.') { "" } else { "." };
    format!("{}{}{end}", first.to_uppercase(), characters.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inputs for tests that read neither standard input nor the web.
    struct NoInputs;

    impl Inputs for NoInputs {
        fn read_stdin(&self) -> Result<String, String> {
            Err("not in tests".to_owned())
        }

        fn download(&self, _url: &str) -> Result<Vec<u8>, String> {
            Err("not in tests".to_owned())
        }
    }

    #[test]
    fn a_document_is_read_as_written() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("my.json");
        let written = json!({"extends": "base.json", "disk": {"image": {"path": "a.raw"}}});
        std::fs::write(&file, written.to_string()).unwrap();
        let read = read_document(&file.display().to_string(), &NoInputs).unwrap();
        assert_eq!(read, written);
        let preset = read_document("omarchy-like", &NoInputs).unwrap();
        assert_eq!(preset, json!({"extends": "omarchy-like"}));
    }

    #[test]
    fn null_removes_an_entry_of_a_map() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, layer: &Value| {
            let file = folder.path().join(name);
            std::fs::write(&file, layer.to_string()).unwrap();
            file.display().to_string()
        };
        let base = write(
            "base.json",
            &json!({
                "dev_envs": { "envs": { "rust": {}, "go": {} } },
                "apps": { "custom": { "flatpak": ["org.example.App"], "aur": ["foo"] } },
            }),
        );
        let laptop = write(
            "laptop.json",
            &json!({ "dev_envs": { "envs": { "go": null } }, "apps": { "custom": { "aur": null } } }),
        );
        let load = |set: &[&str]| {
            let set: Vec<_> = set.iter().map(|pair| (*pair).to_owned()).collect();
            let config = load(&[base.clone(), laptop.clone()], &set, &NoInputs)?;
            Ok::<_, Diagnostic>(serde_json::to_value(config).unwrap())
        };
        let merged = load(&[]).unwrap();
        assert_eq!(merged["dev_envs"]["envs"], json!({ "rust": {} }));
        assert_eq!(
            merged["apps"]["custom"],
            json!({ "flatpak": ["org.example.App"] })
        );
        let without_rust = load(&["dev_envs.envs.rust=null"]).unwrap();
        assert_eq!(without_rust["dev_envs"]["envs"], json!({}));
        assert!(load(&["dev_envs.envs.rsut=null"]).is_err());
    }

    #[test]
    fn a_document_that_is_not_a_config_is_a_problem() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("my.json");
        std::fs::write(&file, r#"{"no_such_field": 1}"#).unwrap();
        let path = file.display().to_string();
        let problem = read_document(&path, &NoInputs).unwrap_err();
        assert_eq!(problem.file.as_deref(), Some(path.as_str()));
    }

    #[test]
    fn rebasing_makes_paths_relative_to_the_file_and_leaves_presets() {
        let mut layer = json!({"extends": "base.json", "disk": {"image": {"path": "./a.raw"}}});
        rebase(&mut layer, "/configs/my.json");
        assert_eq!(
            layer,
            json!({"extends": "/configs/base.json", "disk": {"image": {"path": "/configs/a.raw"}}})
        );
        let mut layer = json!({"extends": "omarchy-like"});
        rebase(&mut layer, "/configs/my.json");
        assert_eq!(layer, json!({"extends": "omarchy-like"}));
    }
}
