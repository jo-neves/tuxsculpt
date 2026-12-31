//! What a question offers, what it shows and what an answer does. Both front ends use this.

use serde_json::{Map, Value, json};

use super::{
    draft::Draft,
    form::{self, Field, Kind},
    text::Text,
};
use crate::{
    catalog::{Catalog, entries_for},
    config::{layers, system::DistroName},
    diagnostic::Diagnostic,
    plan::{AffectedPartition, PartitionFate},
};

/// Something a question offers.
pub(super) struct Offer {
    /// What choosing it sets. `None` unsets the field.
    pub(super) value: Option<Value>,
    pub(super) label: String,
    pub(super) summary: String,
    /// Suits someone who isn't sure, and the chosen distro has it.
    pub(super) recommended: bool,
}

impl Offer {
    fn new(value: Option<Value>, label: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            value,
            label: label.into(),
            summary: summary.into(),
            recommended: false,
        }
    }
}

/// Returns a field's label.
pub(super) fn label(text: &Text, field: &Field) -> String {
    text.get(&format!(
        "field-{}",
        form::help_path(field.path).replace('.', "-")
    ))
}

/// Returns a choice's name, marked when it's recommended.
pub(super) fn choice(text: &Text, offer: &Offer) -> String {
    if offer.recommended {
        return text.with("value-recommended", &[("value", &offer.label)]);
    }
    offer.label.clone()
}

/// Returns what a question offers. Typed questions offer nothing.
pub(super) fn offers(draft: &Draft, text: &Text, field: &Field) -> Vec<Offer> {
    let unset = || Offer::new(None, text.get("value-unset"), "");
    match field.kind {
        Kind::Preset => std::iter::once(Offer::new(None, text.get("preset-none"), ""))
            .chain(layers::preset_names().map(|name| {
                Offer::new(Some(json!(name)), name, text.get(&format!("preset-{name}")))
            }))
            .collect(),
        Kind::Disk => disks(draft, text),
        Kind::Choice => std::iter::once(unset())
            .chain(listed(draft, field))
            .collect(),
        Kind::Many | Kind::Keys => listed(draft, field).collect(),
        Kind::Toggle | Kind::Secret(_) | Kind::Line | Kind::List | Kind::Words | Kind::Number => {
            Vec::new()
        }
    }
}

/// Returns the values a list question accepts.
fn listed(draft: &Draft, field: &Field) -> impl Iterator<Item = Offer> {
    let chosen = |path: &str| draft.value(path).and_then(Value::as_str);
    form::values(field, chosen).into_iter().map(|found| Offer {
        recommended: found.recommended && is_on_distro(draft, field, &found.value),
        ..Offer::new(Some(json!(found.value)), found.value, found.summary)
    })
}

/// Returns whether the chosen distro has a value, as far as the catalog knows.
fn is_on_distro(draft: &Draft, field: &Field, value: &str) -> bool {
    let option = form::help_path(field.path);
    let parent = entries_for(&option);
    let Some(entry) = Catalog::get().entry(&format!("{parent}.{value}")) else {
        return true;
    };
    let distro = draft.value("distro.name").and_then(Value::as_str);
    distro.is_none_or(|distro| {
        DistroName::ALL.into_iter().any(|found| {
            found.to_string().eq_ignore_ascii_case(distro) && entry.is_offered_on(found)
        })
    })
}

/// Returns the disks in this computer, and a disk image.
fn disks(draft: &Draft, text: &Text) -> Vec<Offer> {
    let found = draft.disks().iter();
    let mut offers: Vec<_> = found
        .map(|disk| {
            // A stable name still points at the same disk after a restart.
            let name = disk.ids.first().unwrap_or(&disk.path);
            let model = disk.model.as_deref().unwrap_or_default();
            let summary = format!("{model} {}", size(disk.size_bytes));
            Offer::new(Some(json!(name)), &disk.path, summary.trim())
        })
        .collect();
    offers.push(Offer::new(Some(json!("image")), text.get("disk-image"), ""));
    offers
}

/// Returns the value for a disk typed as a path. Search would match another disk whose details
/// share its letters, like "/dev/sdb" in "/dev/sda … 512 GB", so a path is only matched exactly.
pub(super) fn typed_disk(offers: &[Offer], typed: &str) -> Option<Value> {
    if !typed.starts_with('/') {
        return None;
    }
    let found = offers.iter().find(|offer| {
        offer.label == typed || offer.value.as_ref().and_then(Value::as_str) == Some(typed)
    });
    // A detected disk is kept by its stable name.
    Some(
        found
            .and_then(|offer| offer.value.clone())
            .unwrap_or_else(|| json!(typed)),
    )
}

/// Writes a size the way disks are sold.
pub(super) fn size(bytes: u64) -> String {
    let gigabytes = bytes / 1_000_000_000;
    if gigabytes == 0 {
        return format!("{} MB", bytes / 1_000_000);
    }
    if gigabytes >= 1000 {
        return format!("{}.{} TB", gigabytes / 1000, gigabytes % 1000 / 100);
    }
    format!("{gigabytes} GB")
}

/// Returns a problem as one line: what's wrong, then what to do.
pub(super) fn describe(problem: &Diagnostic) -> String {
    let mut text = match &problem.path {
        Some(path) => format!("{path}: {}", problem.message),
        None => problem.message.clone(),
    };
    if let Some(fix) = &problem.fix {
        text.push(' ');
        text.push_str(fix);
    }
    text
}

/// Returns everything to check before installing.
pub(super) fn summary(draft: &Draft, text: &Text) -> Vec<String> {
    let title = |key: &str| text.get(key);
    let mut lines = Vec::new();
    let found = draft.problems();
    let mut list = |heading: &str, mark: char, errors: bool| {
        let mut matching = found
            .iter()
            .filter(|found| found.is_error() == errors)
            .peekable();
        if matching.peek().is_some() {
            lines.push(title(heading));
            lines.extend(matching.map(|found| format!("{mark} {}", describe(found))));
            lines.push(String::new());
        }
    };
    list("review-problems", '!', true);
    list("review-warnings", '⚠', false);
    let Some(plan) = draft.plan() else {
        return lines;
    };
    let changed = draft.differences(text);
    if !changed.is_empty() {
        lines.push(title("review-changes"));
        lines.extend(changed);
        lines.push(String::new());
    }
    if draft.is_change() && plan.steps.is_empty() {
        lines.push(title("status-no-change"));
        return lines;
    }
    if !plan.disks.is_empty() {
        lines.push(title("review-disks"));
        for disk in &plan.disks {
            let model = disk.model.as_deref().unwrap_or_default();
            let serial = disk.serial.as_ref();
            let serial = serial.map_or_default(|serial| {
                format!(", {}", text.with("review-serial", &[("serial", serial)]))
            });
            let size = size(disk.size_bytes);
            lines.push(format!("  {} {model} {size}{serial}", disk.path));
            let partitions = disk.partitions.iter();
            lines.extend(partitions.map(|partition| format!("    {}", fate(text, partition))));
        }
    }
    if plan.erases_data {
        lines.push(format!("⚠ {}", title("review-erases")));
        lines.push(String::new());
    }
    if !plan.runs_code.is_empty() {
        lines.push(title("review-code"));
        for code in &plan.runs_code {
            lines.push(format!("  {} ({})", code.source, code.user));
        }
        lines.push(String::new());
    }
    let count = plan.steps.len().to_string();
    lines.push(text.with("review-steps", &[("count", &count)]));
    lines.extend(
        plan.steps
            .iter()
            .map(|step| format!("  {}", step.description)),
    );
    lines
}

/// Says what happens to a partition.
fn fate(text: &Text, partition: &AffectedPartition) -> String {
    let used = partition.used_bytes.map(size);
    let used = used.map(|size| text.with("review-used", &[("size", &size)]));
    let label = partition.label.as_ref().map(|label| format!("\"{label}\""));
    let details = [
        Some(size(partition.size_bytes)),
        partition.filesystem.clone(),
        label,
        used,
    ];
    let details: Vec<_> = details.into_iter().flatten().collect();
    let name = format!("{} ({})", partition.path, details.join(", "));
    let folders = partition.keeps.join(", ");
    let values = [("partition", name.as_str()), ("folders", &folders)];
    let key = match partition.fate {
        PartitionFate::Erase if !folders.is_empty() => {
            return text.with("review-erase-except", &values);
        }
        PartitionFate::Keep if !folders.is_empty() => {
            return text.with("review-keep-with", &values);
        }
        PartitionFate::Erase => "review-erase",
        PartitionFate::Keep => "review-keep",
        PartitionFate::Shrink => "review-shrink",
    };
    text.with(key, &[("partition", &name)])
}

/// Returns a value as it would be typed to answer a question of this kind.
fn written(kind: Kind, value: &Value) -> String {
    match value {
        Value::Array(items) if kind == Kind::Words => {
            items.iter().map(plain).collect::<Vec<_>>().join(" ")
        }
        value => plain(value),
    }
}

/// Returns a value as one line of text.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(plain).collect::<Vec<_>>().join(", "),
        value => value.to_string(),
    }
}

/// Returns the values a `Many` or `Keys` question has selected.
pub(super) fn selected(draft: &Draft, field: &Field) -> Vec<String> {
    match draft.value(field.path) {
        Some(Value::Array(items)) => items.iter().map(plain).collect(),
        // A null removes an entry of the preset.
        Some(Value::Object(entries)) => entries
            .iter()
            .filter(|(_, settings)| !settings.is_null())
            .map(|(name, _)| name.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// Selects exactly `values`. An empty selection unsets the field, or empties it when the preset
/// would fill it in again.
pub(super) fn select(draft: &mut Draft, field: &Field, values: &[String]) {
    // Entries that stay keep their settings.
    let mut entries: Map<_, _> = values
        .iter()
        .map(|name| {
            let settings = draft.value(&format!("{}.{name}", field.path));
            let settings = settings.filter(|settings| !settings.is_null()).cloned();
            (name.clone(), settings.unwrap_or_else(|| json!({})))
        })
        .collect();
    // Without the field, only what the preset selects is left.
    draft.set(field.path, None);
    let inherited = selected(draft, field);
    if values.is_empty() && inherited.is_empty() {
        return;
    }
    let value = if field.kind == Kind::Keys {
        // Entries are merged with the preset's, so leaving one out wouldn't remove it.
        for name in inherited {
            entries.entry(name).or_insert(Value::Null);
        }
        Value::Object(entries)
    } else {
        json!(values)
    };
    draft.set(field.path, Some(value));
}

/// Returns a field's value as shown next to its label.
pub(super) fn show(draft: &Draft, text: &Text, field: &Field) -> String {
    let Some(value) = draft.value(field.path) else {
        return text.get("value-unset");
    };
    let shown = match (field.kind, value) {
        // Without a new one, the installed system keeps its password.
        (Kind::Secret(_), _) if draft.is_applied(field.path) => text.get("value-secret-kept"),
        (Kind::Secret(_), _) => text.get("value-secret"),
        (_, Value::Bool(true)) => text.get("value-yes"),
        (_, Value::Bool(false)) => text.get("value-no"),
        (Kind::Many | Kind::Keys, _) => {
            let names = selected(draft, field);
            if names.is_empty() {
                text.get("value-none")
            } else {
                names.join(", ")
            }
        }
        (kind, value) => written(kind, value),
    };
    if draft.own(field.path).is_some() {
        return shown;
    }
    text.with("value-inherited", &[("value", &shown)])
}

/// Changes a `Toggle` or `Secret` question to its next value.
pub(super) fn cycle(draft: &mut Draft, field: &Field) {
    let own = draft.own(field.path);
    let next = match field.kind {
        Kind::Secret(name) => own.is_none().then(|| json!({ "secret": name })),
        _ => match own.and_then(Value::as_bool) {
            None => Some(json!(true)),
            Some(true) => Some(json!(false)),
            Some(false) => None,
        },
    };
    draft.set(field.path, next);
}

/// Returns the text to start editing a typed question with.
pub(super) fn typed(draft: &Draft, field: &Field) -> String {
    draft
        .value(field.path)
        .map_or_default(|value| written(field.kind, value))
}

/// Sets a typed answer. An empty one unsets the field. Returns the key of what's wrong with it.
pub(super) fn enter(draft: &mut Draft, field: &Field, answer: &str) -> Result<(), &'static str> {
    let answer = answer.trim();
    let value = match field.kind {
        _ if answer.is_empty() => None,
        Kind::Number => Some(json!(
            answer.parse::<u64>().map_err(|_| "plain-not-number")?
        )),
        Kind::List => {
            let items: Vec<_> = answer
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .collect();
            Some(json!(items))
        }
        Kind::Words => Some(json!(answer.split_whitespace().collect::<Vec<_>>())),
        _ => Some(json!(answer)),
    };
    draft.set(field.path, value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;

    use super::*;
    use crate::config::system::DistroName;

    fn draft() -> Draft {
        Draft::new(json!({}), None, Date::constant(2026, 12, 21))
    }

    const fn field(path: &'static str, kind: Kind) -> Field {
        Field { path, kind }
    }

    #[test]
    fn the_review_says_what_happens_to_each_partition() {
        let partition = |fate, keeps: &[&str]| AffectedPartition {
            path: "/dev/sda2".to_owned(),
            size_bytes: 500_000_000_000,
            used_bytes: Some(2_000_000_000),
            filesystem: Some("btrfs".to_owned()),
            label: Some("Linux".to_owned()),
            fate,
            keeps: keeps.iter().map(|folder| (*folder).to_owned()).collect(),
        };
        let text = Text::english();
        let details = "/dev/sda2 (500 GB, btrfs, \"Linux\", 2 GB used)";
        let keep = partition(PartitionFate::Keep, &[]);
        assert_eq!(fate(&text, &keep), format!("Keep {details}"));
        let keep = partition(PartitionFate::Keep, &["/home"]);
        assert_eq!(fate(&text, &keep), format!("Keep {details}, with /home"));
        let erase = partition(PartitionFate::Erase, &["/home"]);
        assert_eq!(
            fate(&text, &erase),
            format!("Erase {details}, except /home")
        );
    }

    #[test]
    fn a_toggle_goes_through_all_three_states() {
        let mut draft = draft();
        let toggle = field("audio.pro_audio", Kind::Toggle);
        for expected in [Some(json!(true)), Some(json!(false)), None] {
            cycle(&mut draft, &toggle);
            assert_eq!(draft.own(toggle.path), expected.as_ref());
        }
    }

    #[test]
    fn a_secret_is_named_not_written() {
        let mut draft = draft();
        let secret = field("encryption.passphrase", Kind::Secret("disk_passphrase"));
        cycle(&mut draft, &secret);
        assert_eq!(
            draft.own(secret.path),
            Some(&json!({"secret": "disk_passphrase"}))
        );
    }

    #[test]
    fn typed_lists_and_numbers_are_converted() {
        let mut draft = draft();
        let list = field("locale.keyboard_layouts", Kind::List);
        enter(&mut draft, &list, "quiet, splash,").unwrap();
        assert_eq!(draft.own(list.path), Some(&json!(["quiet", "splash"])));
        let number = field("boot.timeout_seconds", Kind::Number);
        assert_eq!(enter(&mut draft, &number, "soon"), Err("plain-not-number"));
        enter(&mut draft, &number, " 3 ").unwrap();
        assert_eq!(draft.own(number.path), Some(&json!(3)));
        enter(&mut draft, &number, "").unwrap();
        assert_eq!(draft.own(number.path), None);
    }

    #[test]
    fn kernel_parameters_are_separated_by_spaces_and_keep_their_commas() {
        let mut draft = draft();
        let parameters = form::PAGES
            .iter()
            .flat_map(|page| page.fields)
            .find(|field| field.path == "boot.kernel_parameters")
            .unwrap();
        enter(&mut draft, parameters, " console=ttyS0,115200  quiet ").unwrap();
        assert_eq!(
            draft.own(parameters.path),
            Some(&json!(["console=ttyS0,115200", "quiet"]))
        );
        assert_eq!(typed(&draft, parameters), "console=ttyS0,115200 quiet");
    }

    #[test]
    fn selecting_environments_keeps_their_settings() {
        let mut draft = draft();
        draft.set("dev_envs.envs.rust.toolchain", Some(json!("stable")));
        let envs = field("dev_envs.envs", Kind::Keys);
        select(&mut draft, &envs, &["rust".to_owned(), "go".to_owned()]);
        assert_eq!(
            draft.own(envs.path),
            Some(&json!({"go": {}, "rust": {"toolchain": "stable"}}))
        );
    }

    #[test]
    fn what_the_preset_selects_can_be_unselected() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path().join("base.json");
        let settings = json!({
            "desktop": { "environments": ["kde"] },
            "dev_envs": { "envs": { "rust": { "toolchain": "stable" }, "go": {} } },
        });
        std::fs::write(&base, settings.to_string()).unwrap();
        let mut draft = draft();
        draft.set("extends", Some(json!(base)));
        let desktops = field("desktop.environments", Kind::Many);
        let envs = field("dev_envs.envs", Kind::Keys);
        assert_eq!(selected(&draft, &desktops), ["kde"]);

        select(&mut draft, &desktops, &[]);
        assert_eq!(selected(&draft, &desktops), Vec::<String>::new());
        assert_eq!(show(&draft, &Text::english(), &desktops), "None");
        select(&mut draft, &envs, &["rust".to_owned()]);
        assert_eq!(selected(&draft, &envs), ["rust"]);
        assert_eq!(
            draft.own(envs.path),
            Some(&json!({ "rust": { "toolchain": "stable" }, "go": null }))
        );
        select(&mut draft, &envs, &[]);
        assert_eq!(selected(&draft, &envs), Vec::<String>::new());
        // What's installed, and not only what's shown.
        assert!(draft.merged("dev_envs.envs.rust").is_none());
        assert!(draft.merged("desktop.environments.0").is_none());
    }

    #[test]
    fn warnings_are_not_listed_as_things_to_fix() {
        // Too small an image is an error. Not knowing the graphics card is only a warning.
        let document = json!({
            "extends": "omarchy-like",
            "disk": {"target": "image", "image": {"path": "a.raw", "format": "raw", "size": "1G"}},
        });
        let draft = Draft::new(document, None, Date::constant(2026, 12, 21));
        let text = Text::english();
        let lines = summary(&draft, &text);
        let graphics = lines.iter().find(|line| line.contains("graphics")).unwrap();
        assert!(graphics.starts_with('⚠'), "{lines:?}");
        assert!(lines.contains(&text.get("review-warnings")), "{lines:?}");
    }

    #[test]
    fn a_typed_disk_path_is_only_matched_exactly() {
        let offers = vec![
            Offer::new(
                Some(json!("/dev/disk/by-id/a")),
                "/dev/sda",
                "Example 512 GB",
            ),
            Offer::new(Some(json!("image")), "Disk image", ""),
        ];
        assert_eq!(
            typed_disk(&offers, "/dev/sdb"),
            Some(json!("/dev/sdb")),
            "not /dev/sda, whose details hold a b"
        );
        assert_eq!(
            typed_disk(&offers, "/dev/sda"),
            Some(json!("/dev/disk/by-id/a"))
        );
        assert_eq!(typed_disk(&offers, "image"), None);
    }

    /// Beginners shouldn't be led to something that stops the install.
    #[test]
    fn recommended_choices_are_valid_on_every_distro() {
        let text = Text::english();
        for distro in DistroName::ALL {
            let distro = distro.to_string().to_lowercase();
            for field in form::PAGES.iter().flat_map(|page| page.fields) {
                let image = json!({"path": "a.raw", "format": "raw", "size": "40G"});
                let start = json!({
                    "distro": {"name": distro},
                    "disk": {"target": "image", "image": image},
                    "encryption": {"luks": true, "passphrase": {"secret": "disk"}},
                });
                let mut draft = Draft::new(start, None, Date::constant(2026, 12, 21));
                let recommended = offers(&draft, &text, field)
                    .into_iter()
                    .filter(|offer| offer.recommended);
                for offer in recommended {
                    let value = offer.value.unwrap();
                    let value = match field.kind {
                        Kind::Many => json!([value]),
                        _ => value,
                    };
                    draft.set(field.path, Some(value));
                    assert!(
                        !draft.has_error_in(std::iter::once(field.path)),
                        "{} = {} on {distro}: {:?}",
                        field.path,
                        offer.label,
                        draft.problems()
                    );
                }
            }
        }
    }

    #[test]
    fn a_choice_the_distro_lacks_is_not_recommended() {
        let init = field("init", Kind::Choice);
        let recommended = |distro: &str| {
            let mut draft = draft();
            draft.set("distro.name", Some(json!(distro)));
            let offers = offers(&draft, &Text::english(), &init).into_iter();
            offers
                .filter(|offer| offer.recommended)
                .map(|offer| offer.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(recommended("fedora"), ["systemd"]);
        assert_eq!(recommended("alpine"), Vec::<String>::new());
    }

    #[test]
    fn disk_sizes_are_decimal() {
        assert_eq!(size(629_145_600), "629 MB");
        assert_eq!(size(512_110_190_592), "512 GB");
        assert_eq!(size(2_000_398_934_016), "2.0 TB");
    }

    #[test]
    fn warnings_are_not_counted_as_errors() {
        let mut draft = draft();
        draft.set("extends", Some(json!("omarchy-like")));
        draft.set("disk.target", Some(json!("image")));
        // Too small, and without hardware there's also a graphics warning.
        draft.set("disk.image.size", Some(json!("1G")));
        let lines = summary(&draft, &Text::english());
        let warning = lines.iter().find(|line| line.contains("graphics")).unwrap();
        assert!(warning.starts_with('⚠'), "{lines:?}");
        assert!(lines.iter().any(|line| line.starts_with('!')), "{lines:?}");
    }
}
