//! The wizard's words, read from Fluent files so they can be translated without touching code.

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource};
use unic_langid::LanguageIdentifier;

const ENGLISH: &str = include_str!("en.ftl");

/// Looks up the wizard's words by key.
pub(super) struct Text {
    bundle: FluentBundle<FluentResource>,
}

impl Text {
    /// Loads the English words.
    pub(super) fn english() -> Self {
        let resource = FluentResource::try_new(ENGLISH.to_owned())
            .unwrap_or_else(|(_, errors)| panic!("built-in words are valid: {errors:?}"));
        let mut bundle = FluentBundle::new(vec![LanguageIdentifier::default()]);
        // Isolation marks show up as stray characters on some terminals.
        bundle.set_use_isolating(false);
        bundle
            .add_resource(resource)
            .expect("built-in keys are unique");
        Self { bundle }
    }

    /// Returns the words for `key`, or the key itself when there are none.
    pub(super) fn get(&self, key: &str) -> String {
        self.with(key, &[])
    }

    /// Returns the words for `key`, filled in with `values`.
    pub(super) fn with(&self, key: &str, values: &[(&str, &str)]) -> String {
        let Some(pattern) = self.bundle.get_message(key).and_then(|found| found.value()) else {
            return key.to_owned();
        };
        let mut arguments = FluentArgs::new();
        for (name, value) in values {
            arguments.set(*name, *value);
        }
        let mut errors = Vec::new();
        self.bundle
            .format_pattern(pattern, Some(&arguments), &mut errors)
            .into_owned()
    }

    /// Returns whether there are words for `key`.
    #[cfg(test)]
    pub(super) fn has(&self, key: &str) -> bool {
        self.bundle.has_message(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_words_show_their_key() {
        assert_eq!(Text::english().get("no-such-key"), "no-such-key");
    }

    #[test]
    fn values_are_filled_in() {
        let text = Text::english().with("page-position", &[("page", "2"), ("pages", "9")]);
        assert_eq!(text, "Step 2 of 9");
    }
}
