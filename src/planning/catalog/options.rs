//! Every option a config can set, read from the config's JSON Schema.

use std::{collections::BTreeMap, sync::LazyLock};

use serde_json::{Map, Value};

use super::Catalog;
use crate::config;

/// What the schema says about an option.
#[derive(Debug, Default)]
pub(super) struct SchemaOption {
    pub(super) summary: String,
    /// Names of the values it accepts, in schema order.
    pub(super) values: Vec<String>,
}

/// Returns the options in the schema by path. Items of a list use the list's own path.
pub(super) fn schema_options() -> &'static BTreeMap<String, SchemaOption> {
    static OPTIONS: LazyLock<BTreeMap<String, SchemaOption>> = LazyLock::new(|| {
        let schema = config::schema();
        let mut walker = Walker {
            definitions: &schema["$defs"],
            options: BTreeMap::new(),
        };
        if let Some(sections) = schema["properties"].as_object() {
            walker.fields("", sections);
        }
        walker.options
    });
    &OPTIONS
}

/// Returns the path of every option: config fields, their values, and catalog entries.
pub fn option_paths() -> impl Iterator<Item = &'static str> {
    let catalog = Catalog::get();
    let from_schema = schema_options().keys().map(String::as_str);
    let only_in_catalog = catalog
        .entries()
        .map(|(path, _)| path)
        .filter(|path| !schema_options().contains_key(*path));
    from_schema.chain(only_in_catalog)
}

struct Walker<'a> {
    definitions: &'a Value,
    options: BTreeMap<String, SchemaOption>,
}

impl<'a> Walker<'a> {
    fn fields(&mut self, parent: &str, fields: &'a Map<String, Value>) {
        for (name, schema) in fields {
            // Only for editors.
            if name == "$schema" {
                continue;
            }
            let path = join(parent, name);
            self.add(&path, schema);
            self.contents(&path, schema);
        }
    }

    fn add(&mut self, path: &str, schema: &Value) {
        let summary = schema["description"].as_str().unwrap_or_default();
        let option = self.options.entry(path.to_owned()).or_default();
        // Line breaks and code marks from a doc comment mean nothing to the reader.
        option.summary = summary.replace('\n', " ").replace('`', "");
    }

    /// Adds whatever is inside an option: fields, values, list items or map keys.
    fn contents(&mut self, path: &str, schema: &'a Value) {
        if let Some(name) = schema["$ref"]
            .as_str()
            .and_then(|reference| reference.strip_prefix("#/$defs/"))
        {
            self.contents(path, &self.definitions[name]);
            return;
        }
        if let Some(value) = schema["const"].as_str() {
            self.add(&join(path, value), schema);
            if let Some(option) = self.options.get_mut(path) {
                option.values.push(value.to_owned());
            }
            return;
        }
        for alternatives in ["anyOf", "oneOf"] {
            for alternative in schema[alternatives].as_array().into_iter().flatten() {
                self.contents(path, alternative);
            }
        }
        if let Some(fields) = schema["properties"].as_object() {
            self.fields(path, fields);
        }
        if schema["items"].is_object() {
            self.contents(path, &schema["items"]);
        }
        if schema["propertyNames"].is_object() {
            self.contents(path, &schema["propertyNames"]);
            self.contents(path, &schema["additionalProperties"]);
        }
    }
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        return name.to_owned();
    }
    format!("{parent}.{name}")
}
