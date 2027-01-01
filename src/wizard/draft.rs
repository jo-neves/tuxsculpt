//! The config being edited. It's kept as JSON, the way it's saved, and checked through the same
//! pipeline as the command line.

use std::{
    fs::OpenOptions,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use jiff::civil::Date;
use serde_json::{Map, Value, json};

use super::{
    form::{self, Field, Page},
    system::System,
    text::Text,
};
use crate::{
    config::{Config, layers, options::is_fixed},
    detect::{Disk, Gpu, Hardware},
    diagnostic::Diagnostic,
    plan::{Plan, plan},
    readiness::support,
    validate::is_set_by_asahi,
};

/// Where the config is saved when no other file was opened. Relative paths in a new config are
/// relative to it.
pub(crate) const DEFAULT_FILE: &str = "tuxsculpt.json";

/// A config layer under edit, with what it amounts to.
pub(crate) struct Draft {
    document: Value,
    hardware: Option<Hardware>,
    today: Date,
    /// The document merged with what it extends. Kept from the last time it could be read.
    merged: Value,
    check: Result<Plan, Vec<Diagnostic>>,
    changed: bool,
    /// The file the document was read from or saved to, which saving may replace.
    file: Option<PathBuf>,
    /// The system to change, instead of installing one.
    system: Option<System>,
}

/// Feeds the document to [`layers::load`], which reads it as standard input.
struct Document(String);

impl layers::Inputs for Document {
    fn read_stdin(&self) -> Result<String, String> {
        Ok(self.0.clone())
    }

    fn download(&self, _url: &str) -> Result<Vec<u8>, String> {
        Err("The wizard can't download configs. Save it to a file first.".to_owned())
    }
}

impl Draft {
    /// Starts editing `document`, which is `{}` for a new config.
    pub(crate) fn new(document: Value, hardware: Option<Hardware>, today: Date) -> Self {
        let mut draft = Self {
            document,
            hardware,
            today,
            merged: json!({}),
            check: Err(Vec::new()),
            changed: false,
            file: None,
            system: None,
        };
        draft.refresh();
        draft
    }

    /// Starts from the config of an installed system, to change it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn of_system(system: System, hardware: Option<Hardware>, today: Date) -> Self {
        // A config only holds text, numbers, lists and maps with text keys, which always convert.
        let document = serde_json::to_value(&system.config).expect("a config converts to JSON");
        let mut draft = Self {
            system: Some(system),
            ..Self::new(document, hardware, today)
        };
        draft.refresh();
        draft
    }

    /// Returns whether this changes an installed system.
    pub(super) fn is_change(&self) -> bool {
        self.system.is_some()
    }

    /// Returns whether there's something to do.
    pub(super) fn is_ready(&self) -> bool {
        self.plan().is_some_and(|plan| !plan.steps.is_empty())
    }

    /// Returns the pages to ask about.
    pub(super) fn pages(&self) -> Vec<&'static Page> {
        let distro = self.value("distro.name").and_then(Value::as_str);
        form::pages(self.is_change(), self.hardware.as_ref(), distro)
    }

    /// Returns whether a question can't be answered, because only a new install could change it, or
    /// because Asahi's installer decides it.
    pub(super) fn is_read_only(&self, field: &Field) -> bool {
        let path = form::help_path(field.path);
        let has_asahi = self
            .hardware
            .as_ref()
            .is_some_and(Hardware::is_apple_silicon);
        // What a config already has there is a mistake, and has to be removable.
        let is_asahi_s = has_asahi && is_set_by_asahi(&path) && self.value(field.path).is_none();
        is_asahi_s || (self.is_change() && is_fixed(&path))
    }

    /// Returns whether an answer is the one that the installed system already has.
    pub(super) fn is_applied(&self, path: &str) -> bool {
        let Some(system) = &self.system else {
            return false;
        };
        let applied = serde_json::to_value(&system.config).unwrap_or_default();
        self.own(path).is_some() && find(&applied, path) == self.own(path)
    }

    /// Returns the lines about the installed system.
    pub(super) fn overview(&self, text: &Text) -> Vec<String> {
        let system = self.system.as_ref();
        system.map_or_default(|system| system.overview(text))
    }

    /// Returns what differs from the installed system, 1 option on each line.
    pub(super) fn differences(&self, text: &Text) -> Vec<String> {
        let (Some(system), Ok(config)) = (&self.system, self.config()) else {
            return Vec::new();
        };
        system.differences(text, &config)
    }

    /// Returns the config that the document amounts to.
    ///
    /// # Errors
    ///
    /// Fails when it isn't a config.
    pub(crate) fn config(&self) -> Result<Config, Diagnostic> {
        let input = Document(self.rebased().to_string());
        layers::load(&["-".to_owned()], &[], &input)
    }

    /// Lets saving replace `file`, which the document was read from.
    pub(crate) fn opened(&mut self, file: PathBuf) {
        self.file = Some(file);
        self.refresh();
    }

    /// Returns the document with paths that work from anywhere. Relative ones are relative to
    /// its file, or to this folder before there is one.
    fn rebased(&self) -> Value {
        let mut document = self.document.clone();
        let file = self.file.as_deref().unwrap_or(Path::new(DEFAULT_FILE));
        // Only fails without a current folder, and then the paths stay relative.
        let file = std::path::absolute(file).unwrap_or_else(|_| file.to_owned());
        layers::rebase(&mut document, &file.display().to_string());
        document
    }

    #[cfg(test)]
    pub(crate) fn document(&self) -> &Value {
        &self.document
    }

    /// Returns this computer's disks, when they're known.
    pub(crate) fn disks(&self) -> &[Disk] {
        self.hardware.as_ref().map_or(&[], |found| &found.disks)
    }

    /// Returns the disk with this path or stable name.
    pub(crate) fn disk(&self, path: &str) -> Option<&Disk> {
        self.hardware.as_ref()?.disk(path)
    }

    /// Returns this computer's graphics cards, when they're known.
    pub(crate) fn gpus(&self) -> &[Gpu] {
        self.hardware.as_ref().map_or(&[], |found| &found.gpus)
    }

    /// Returns what an install would do, unless something stops there being a plan.
    pub(crate) fn plan(&self) -> Option<&Plan> {
        self.check.as_ref().ok()
    }

    /// Returns what's wrong: only warnings when there's a plan.
    pub(crate) fn problems(&self) -> &[Diagnostic] {
        match &self.check {
            Ok(plan) => &plan.warnings,
            Err(problems) => problems,
        }
    }

    /// Returns whether an error is about one of these fields.
    pub(crate) fn has_error_in<'a>(&self, fields: impl Iterator<Item = &'a str>) -> bool {
        let fields: Vec<_> = fields.map(form::help_path).collect();
        self.problems()
            .iter()
            .filter(|problem| problem.is_error())
            .filter_map(|problem| problem.path.as_deref())
            .any(|path| {
                let path = form::help_path(path);
                fields.iter().any(|field| {
                    let below = path.strip_prefix(field.as_str());
                    below.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                })
            })
    }

    /// Saves the config, unless a file already holds it, without replacing anyone else's file.
    /// Returns the file that holds it.
    ///
    /// # Errors
    ///
    /// Fails when nothing can be written there.
    pub(crate) fn keep(&mut self, save_to: &Path) -> io::Result<PathBuf> {
        if let Some(file) = self.file.as_ref().filter(|_| !self.changed) {
            return Ok(file.clone());
        }
        let first = self.file.clone().unwrap_or_else(|| save_to.to_owned());
        let mut path = first.clone();
        let mut number = 1;
        loop {
            match self.save(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < 100 => {
                    number += 1;
                    path = first.with_extension(format!("{number}.json"));
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Returns whether there are changes that weren't saved.
    pub(crate) fn has_changes(&self) -> bool {
        self.changed
    }

    /// Returns the value this config sets itself.
    pub(crate) fn own(&self, path: &str) -> Option<&Value> {
        find(&self.document, path)
    }

    /// Returns the value an install would use: its own, or the one it extends.
    pub(crate) fn value(&self, path: &str) -> Option<&Value> {
        self.own(path).or_else(|| find(&self.merged, path))
    }

    /// Returns the value in the merged config, which is what an install reads.
    #[cfg(test)]
    pub(crate) fn merged(&self, path: &str) -> Option<&Value> {
        find(&self.merged, path)
    }

    /// Sets a field, or unsets it with `None`.
    pub(crate) fn set(&mut self, path: &str, value: Option<Value>) {
        let disk = self.value("disk.target").cloned();
        self.copy_inherited_list(path);
        match value {
            Some(value) => insert(&mut self.document, path, value),
            None => remove(&mut self.document, path),
        }
        self.changed = true;
        self.refresh();
        if disk.as_ref() != self.value("disk.target")
            && let Some(hardware) = &mut self.hardware
            && hardware.folders.take().is_some()
        {
            // They were found on the other disk.
            self.refresh();
        }
    }

    /// Saves the config. Secrets are only named, so the file holds none.
    ///
    /// # Errors
    ///
    /// Fails for a file that exists and wasn't opened or saved before, so nothing is lost.
    pub(crate) fn save(&mut self, path: &Path) -> io::Result<()> {
        let folder = |file: &Path| {
            std::path::absolute(file)
                .ok()
                .and_then(|file| file.parent().map(Path::to_owned))
        };
        let current = folder(self.file.as_deref().unwrap_or(Path::new(DEFAULT_FILE)));
        let document = if folder(path) == current {
            self.document.clone()
        } else {
            self.rebased()
        };
        let mut text = serde_json::to_string_pretty(&document)?;
        text.push('\n');
        // "./my.json" and "my.json" are the same file.
        let is_own = self.file.as_deref().is_some_and(|own| {
            own == path
                || std::path::absolute(own)
                    .is_ok_and(|own| std::path::absolute(path).is_ok_and(|path| own == path))
        });
        let mut file = OpenOptions::new()
            .write(true)
            .create(is_own)
            .truncate(is_own)
            .create_new(!is_own)
            .open(path)?;
        file.write_all(text.as_bytes())?;
        self.document = document;
        self.file = Some(path.to_owned());
        self.changed = false;
        Ok(())
    }

    /// A later layer replaces a whole list, so editing 1 item of an inherited list needs all of it.
    fn copy_inherited_list(&mut self, path: &str) {
        let parts: Vec<_> = path.split('.').collect();
        let Some(position) = parts.iter().position(|part| part.parse::<usize>().is_ok()) else {
            return;
        };
        let list = parts[..position].join(".");
        if self.own(&list).is_some() {
            return;
        }
        if let Some(inherited) = find(&self.merged, &list) {
            insert(&mut self.document, &list, inherited.clone());
        }
    }

    /// Plans an install, if `apply` can carry it out.
    fn install(&self, config: &Config) -> Result<Plan, Vec<Diagnostic>> {
        let hardware = self.hardware.as_ref();
        let plan = plan(config, hardware, self.today)?;
        let found = support::problems(&plan, config, hardware, self.today);
        if found.is_empty() {
            return Ok(plan);
        }
        Err([found, plan.warnings].concat())
    }

    /// Checks the document again, through the same pipeline as "plan".
    fn refresh(&mut self) {
        self.check = match self.config() {
            Ok(config) => {
                self.merged = serde_json::to_value(&config).unwrap_or_default();
                match &self.system {
                    Some(system) => (system.planner)(&config),
                    None => self.install(&config),
                }
            }
            Err(problem) => Err(vec![problem]),
        };
    }
}

/// Returns the value at `path`, where a number is a list position.
fn find<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |value, part| match value {
        Value::Array(items) => items.get(part.parse::<usize>().ok()?),
        value => value.get(part),
    })
}

/// Sets the value at `path`, making the objects and lists on the way.
fn insert(target: &mut Value, path: &str, value: Value) {
    let (part, rest) = path
        .split_once('.')
        .map_or((path, None), |(a, b)| (a, Some(b)));
    let index = part.parse::<usize>().ok();
    if index.is_some() && !target.is_array() {
        *target = Value::Array(Vec::new());
    } else if index.is_none() && !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let slot = match target {
        Value::Array(items) => {
            let Some(index) = index else {
                return;
            };
            while items.len() <= index {
                items.push(json!({}));
            }
            &mut items[index]
        }
        Value::Object(fields) => fields.entry(part).or_insert(Value::Null),
        _ => return,
    };
    match rest {
        Some(rest) => insert(slot, rest, value),
        None => *slot = value,
    }
}

/// Removes the value at `path`, and any object or list it leaves empty.
fn remove(target: &mut Value, path: &str) {
    let (part, rest) = path
        .split_once('.')
        .map_or((path, None), |(a, b)| (a, Some(b)));
    let index = part.parse::<usize>().ok();
    let child = if target.is_array() {
        index.and_then(|index| target.get_mut(index))
    } else {
        target.get_mut(part)
    };
    let Some(child) = child else {
        return;
    };
    if let Some(rest) = rest {
        remove(child, rest);
        let is_empty = match child {
            Value::Object(fields) => fields.is_empty(),
            Value::Array(items) => items.iter().all(|item| item == &json!({})),
            _ => false,
        };
        if !is_empty {
            return;
        }
    }
    if let Value::Object(fields) = target {
        fields.remove(part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(document: Value) -> Draft {
        Draft::new(document, None, Date::constant(2026, 12, 21))
    }

    #[test]
    fn what_asahi_decides_can_only_be_removed() {
        let disk = "Disk Size: 500 GB (500000000000 Bytes)";
        let mac = crate::detect::macos::apple_silicon("Apple M2", "1", disk, "/dev/nvme0n1");
        let today = Date::constant(2026, 12, 21);
        let mut draft = Draft::new(json!({}), mac, today);
        let is_fixed = |draft: &Draft, path| {
            let mut fields = draft.pages().into_iter().flat_map(|page| page.fields);
            draft.is_read_only(fields.find(|field| field.path == path).unwrap())
        };
        for path in [
            "graphics.policy",
            "graphics.video_acceleration",
            "boot.loader",
            "kernel.variant",
        ] {
            assert!(is_fixed(&draft, path), "{path}");
        }
        for path in [
            "apple.fn_keys",
            "desktop.environments",
            "distro.name",
            "disk.target",
        ] {
            assert!(!is_fixed(&draft, path), "{path}");
        }
        draft.set("boot.loader", Some(json!("limine")));
        assert!(!is_fixed(&draft, "boot.loader"));
        let pc = Draft::new(json!({}), None, today);
        assert!(!is_fixed(&pc, "graphics.policy"));
    }

    #[test]
    fn setting_and_unsetting_leaves_no_empty_objects() {
        let mut draft = draft(json!({}));
        draft.set("disk.swap.type", Some(json!("zram")));
        assert_eq!(
            draft.document(),
            &json!({"disk": {"swap": {"type": "zram"}}})
        );
        draft.set("disk.swap.type", None);
        assert_eq!(draft.document(), &json!({}));
    }

    #[test]
    fn a_list_position_makes_a_list() {
        let mut draft = draft(json!({}));
        draft.set("users.accounts.0.name", Some(json!("me")));
        assert_eq!(
            draft.document(),
            &json!({"users": {"accounts": [{"name": "me"}]}})
        );
        draft.set("users.accounts.0.name", None);
        assert_eq!(draft.document(), &json!({}));
    }

    #[test]
    fn preset_values_are_inherited_but_not_copied() {
        let draft = draft(json!({"extends": "omarchy-like"}));
        assert_eq!(draft.value("shell.profile"), Some(&json!("modern-zsh")));
        assert_eq!(draft.own("shell.profile"), None);
    }

    #[test]
    fn editing_an_inherited_list_item_keeps_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path().join("base.json");
        std::fs::write(
            &base,
            r#"{"users":{"accounts":[{"name":"a"},{"name":"b"}]}}"#,
        )
        .unwrap();
        let mut draft = draft(json!({"extends": base}));
        draft.set("users.accounts.0.admin", Some(json!(true)));
        assert_eq!(
            draft.own("users.accounts"),
            Some(&json!([{"name": "a", "admin": true}, {"name": "b"}]))
        );
    }

    #[test]
    fn a_value_that_cannot_be_read_is_a_problem() {
        let mut draft = draft(json!({}));
        draft.set("disk.image.size", Some(json!("lots")));
        assert!(draft.plan().is_none());
        let problems = draft.problems();
        assert_eq!(problems[0].path.as_deref(), Some("disk.image.size"));
    }

    #[test]
    fn an_error_in_a_list_item_belongs_to_its_question() {
        let mut draft = draft(json!({"extends": "omarchy-like"}));
        draft.set("users.accounts.0.name", Some(json!("root")));
        assert!(draft.has_error_in(["users.accounts.0.name"].into_iter()));
        assert!(!draft.has_error_in(["users.accounts.0.admin"].into_iter()));
    }

    #[test]
    fn folders_that_were_found_on_another_disk_are_forgotten() {
        let hardware = json!({
            "cpu": { "architecture": "x86_64", "threads": 4 },
            "firmware": "uefi", "tpm2": false, "apple_t2": false, "gpus": [], "folders": [],
            "disks": [{ "path": "/dev/sda", "ids": [], "size_bytes": 1, "removable": false, "partitions": [] }],
        });
        let hardware = serde_json::from_value(hardware).unwrap();
        let target = json!({ "disk": { "target": "/dev/sda" } });
        let mut draft = Draft::new(target, Some(hardware), Date::constant(2026, 12, 21));
        let has_folders = |draft: &Draft| draft.hardware.as_ref().unwrap().folders.is_some();
        draft.set("disk.filesystem", Some(json!("btrfs")));
        assert!(has_folders(&draft));
        draft.set("disk.target", Some(json!("/dev/disk/by-id/other")));
        assert!(!has_folders(&draft));
    }

    #[test]
    fn a_complete_config_has_a_plan_and_saves() {
        let mut draft = draft(json!({"extends": "omarchy-like"}));
        draft.set("disk.target", Some(json!("/dev/disk/by-id/nvme-Example")));
        draft.set("users.accounts.0.name", Some(json!("me")));
        draft.set(
            "users.accounts.0.password",
            Some(json!({"secret": "password"})),
        );
        draft.set("users.accounts.0.admin", Some(json!(true)));
        assert!(draft.plan().is_some(), "{:?}", draft.problems());
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("my.json");
        draft.save(&file).unwrap();
        assert!(!draft.has_changes());
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(&saved, draft.document());
    }

    #[test]
    fn relative_paths_stay_right_wherever_it_is_saved() {
        let folder = tempfile::tempdir().unwrap();
        let sub = folder.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("base.json"), r#"{"extends": "omarchy-like"}"#).unwrap();
        let file = sub.join("my.json");
        let mut draft = draft(json!({"extends": "base.json"}));
        draft.opened(file.clone());
        assert_eq!(draft.value("shell.profile"), Some(&json!("modern-zsh")));
        let extends_in = |file: &Path| {
            let text = std::fs::read_to_string(file).unwrap();
            serde_json::from_str::<Value>(&text).unwrap()["extends"].clone()
        };
        draft.save(&file).unwrap();
        assert_eq!(extends_in(&file), json!("base.json"));
        let elsewhere = folder.path().join("other.json");
        draft.save(&elsewhere).unwrap();
        assert_eq!(extends_in(&elsewhere), json!(sub.join("base.json")));
    }

    #[test]
    fn keeping_never_replaces_another_file_or_rewrites_a_saved_one() {
        let folder = tempfile::tempdir().unwrap();
        let taken = folder.path().join("tuxsculpt.json");
        std::fs::write(&taken, "theirs").unwrap();
        let mut draft = draft(json!({}));
        let kept = draft.keep(&taken).unwrap();
        assert_eq!(kept, folder.path().join("tuxsculpt.2.json"));
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "theirs");
        // Already saved, so it's the same file again.
        assert_eq!(draft.keep(&taken).unwrap(), kept);
    }

    #[test]
    fn saving_does_not_replace_another_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("theirs.json");
        std::fs::write(&file, "keep me").unwrap();
        let mut draft = draft(json!({}));
        let error = draft.save(&file).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep me");
        draft.opened(file.clone());
        draft.save(&file).unwrap();
    }
}
