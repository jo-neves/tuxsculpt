//! Brings what an older `tuxsculpt` wrote down about a system up to date, so that every newer one can
//! read it. Only changes JSON. What's on the disk stays until a change saves it again.

use serde_json::{Map, Value};

/// Changes a map with a `config`, `steps`, or both, from one version of the format to the next.
type Migration = fn(&mut Map<String, Value>);

/// How the format changed. The first one turns version 1 into 2. None is ever removed, because
/// someone may skip many releases.
const MIGRATIONS: &[Migration] = &[];
/// The version of the format.
#[expect(clippy::cast_possible_truncation, reason = "there are only a few")]
pub(crate) const FORMAT: u32 = 1 + MIGRATIONS.len() as u32;

/// An option that has another name since a version of the catalog, or that's gone.
struct Renamed {
    since: u32,
    /// Its path in the catalog, such as `apps.catalog.vlc`.
    from: &'static str,
    /// Its new name, without the path.
    to: Option<&'static str>,
}

const RENAMED: &[Renamed] = &[];

/// Brings a record up to date, with the older ones inside it.
pub(crate) fn update(record: &mut Value) {
    update_with(record, MIGRATIONS, RENAMED);
}

fn update_with(record: &mut Value, migrations: &[Migration], renamed: &[Renamed]) {
    let Some(record) = record.as_object_mut() else {
        return;
    };
    let versions = Versions {
        format: version(record, "format"),
        catalog: version(record, "catalog_version"),
    };
    record.insert("format".to_owned(), (1 + migrations.len()).into());
    record.insert("catalog_version".to_owned(), versions.catalog.into());
    versions.update(record, migrations, renamed);
    // Written together with the record.
    if let Some(after) = record.get_mut("after").and_then(Value::as_object_mut) {
        versions.update(after, migrations, renamed);
    }
    // Copied from an earlier record, which can be older.
    if let Some(before) = record.get_mut("before") {
        update_with(before, migrations, renamed);
    }
}

/// Returns a version in a record. It's the first one when the record doesn't say it.
fn version(record: &Map<String, Value>, name: &str) -> u64 {
    record.get(name).and_then(Value::as_u64).unwrap_or(1)
}

/// What a record was written with.
struct Versions {
    format: u64,
    catalog: u64,
}

impl Versions {
    fn update(
        &self,
        record: &mut Map<String, Value>,
        migrations: &[Migration],
        renamed: &[Renamed],
    ) {
        for (migration, from) in migrations.iter().zip(1..) {
            if from >= self.format {
                migration(record);
            }
        }
        let Some(config) = record.get_mut("config") else {
            return;
        };
        let newer = renamed
            .iter()
            .filter(|renamed| u64::from(renamed.since) > self.catalog);
        for renamed in newer {
            renamed.apply(config);
        }
    }
}

impl Renamed {
    fn apply(&self, config: &mut Value) {
        let Some((option, name)) = self.from.rsplit_once('.') else {
            return;
        };
        // The same names are used in both.
        let others = (option == "apps.catalog").then_some("privacy.tor_apps");
        for option in [option].into_iter().chain(others) {
            let value = config.pointer_mut(&format!("/{}", option.replace('.', "/")));
            match (value, self.to) {
                (Some(Value::Array(names)), to) => replace(names, name, to),
                (Some(value), Some(to)) if value == name => *value = to.into(),
                (Some(value), None) if value == name => *value = Value::Null,
                _ => {}
            }
        }
    }
}

/// Replaces a name in a list, or removes it when there's no other or the list has that one too.
fn replace(names: &mut Vec<Value>, from: &str, to: Option<&str>) {
    let to = to.filter(|to| !names.iter().any(|name| name == to));
    if let Some(to) = to
        && let Some(name) = names.iter_mut().find(|name| *name == from)
    {
        *name = to.into();
    }
    names.retain(|name| name != from);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::catalog::{CATALOG_VERSION, Catalog};

    /// `sound` was a word, and is a map now.
    const SOUND: Migration = |record| {
        if let Some(config) = record.get_mut("config") {
            let sound = config["sound"].take();
            config["sound"] = json!({ "server": sound });
        }
    };
    /// Steps got a number.
    const NUMBERS: Migration = |record| {
        let steps = record.get_mut("steps").and_then(Value::as_array_mut);
        for step in steps.into_iter().flatten() {
            step["number"] = json!(1);
        }
    };
    const NEW_NAMES: &[Renamed] = &[
        Renamed {
            since: 2,
            from: "apps.catalog.old",
            to: Some("new"),
        },
        Renamed {
            since: 3,
            from: "apps.catalog.gone",
            to: None,
        },
        Renamed {
            since: 3,
            from: "kernel.variant.fast",
            to: Some("quick"),
        },
    ];

    fn updated(mut record: Value) -> Value {
        update_with(&mut record, &[SOUND, NUMBERS], NEW_NAMES);
        record
    }

    #[test]
    fn a_record_goes_through_every_version_since_it_was_written() {
        let record = json!({
            "format": 1, "catalog_version": 3,
            "config": { "sound": "pipewire" }, "steps": [{ "id": "a" }],
        });
        assert_eq!(
            updated(record),
            json!({
                "format": 3, "catalog_version": 3,
                "config": { "sound": { "server": "pipewire" } },
                "steps": [{ "id": "a", "number": 1 }],
            })
        );
        let newer = json!({
            "format": 2, "catalog_version": 3, "config": { "sound": {} }, "steps": [],
        });
        assert_eq!(updated(newer.clone())["config"], newer["config"]);
    }

    /// A migration starts from an old state, but what it leads to is new.
    #[test]
    fn each_part_of_a_change_starts_from_its_own_version() {
        let change = json!({
            "format": 2, "catalog_version": 3, "steps": [{}],
            "before": { "format": 1, "catalog_version": 1, "config": { "sound": "a" }, "steps": [] },
            "after": { "config": { "sound": { "server": "b" } }, "steps": [{}] },
        });
        assert_eq!(
            updated(change),
            json!({
                "format": 3, "catalog_version": 3, "steps": [{ "number": 1 }],
                "before": {
                    "format": 3, "catalog_version": 1,
                    "config": { "sound": { "server": "a" } }, "steps": [],
                },
                "after": { "config": { "sound": { "server": "b" } }, "steps": [{ "number": 1 }] },
            })
        );
    }

    #[test]
    fn renamed_options_get_their_new_names_wherever_they_are() {
        let config = json!({
            "sound": null,
            "apps": { "catalog": ["vlc", "old", "gone"] },
            "privacy": { "tor_apps": ["old"] },
            "kernel": { "variant": "fast" },
        });
        let record =
            |version: u32| json!({ "format": 3, "catalog_version": version, "config": config });
        let new = &updated(record(1))["config"];
        assert_eq!(new["apps"]["catalog"], json!(["vlc", "new"]));
        assert_eq!(new["privacy"]["tor_apps"], json!(["new"]));
        assert_eq!(new["kernel"]["variant"], json!("quick"));
        // By then, it was the name of something else.
        let new = &updated(record(2))["config"];
        assert_eq!(new["apps"]["catalog"], json!(["vlc", "old"]));
        assert_eq!(updated(record(3))["config"], config);
    }

    #[test]
    fn an_option_that_has_both_names_is_there_once() {
        let config = json!({ "apps": { "catalog": ["new", "old"] } });
        let new = updated(json!({ "format": 3, "catalog_version": 1, "config": config }));
        assert_eq!(new["config"]["apps"]["catalog"], json!(["new"]));
    }

    #[test]
    fn a_record_without_versions_is_from_the_first() {
        let new = updated(json!({ "config": { "sound": "a" } }));
        assert_eq!(
            (&new["format"], &new["catalog_version"]),
            (&json!(3), &json!(1))
        );
        assert_eq!(new["config"]["sound"]["server"], json!("a"));
    }

    /// Otherwise a name that was updated already would be changed once more.
    #[test]
    fn names_that_went_away_never_come_back() {
        let catalog = Catalog::get();
        for renamed in RENAMED {
            assert!(renamed.since <= CATALOG_VERSION, "{}", renamed.from);
            assert!(catalog.entry(renamed.from).is_none(), "{}", renamed.from);
        }
    }
}
