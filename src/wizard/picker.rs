//! A list to choose an answer from.

use std::collections::BTreeSet;

use nucleo_matcher::{
    Config as MatcherConfig, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde_json::Value;

use super::{
    draft::Draft,
    form::{Field, Kind},
    question::{self, Offer},
    text::Text,
};

/// A list to choose from, narrowed by typing.
pub(super) struct Picker {
    offers: Vec<Offer>,
    filter: String,
    /// Positions in `offers` that match the filter, best first.
    matches: Vec<usize>,
    /// Position in `matches`.
    cursor: usize,
    /// The selected values, when more than one can be.
    selected: Option<BTreeSet<String>>,
    /// Position in `offers` of the value the question had when the list was opened.
    current: Option<usize>,
    /// Only the recommended choices are listed until something is searched for.
    recommended_only: bool,
}

impl Picker {
    /// Returns the list for a question, or `None` when it's answered another way. For a
    /// `beginner`, it starts with the recommended choices, if there are any.
    pub(super) fn new(draft: &Draft, text: &Text, field: &Field, beginner: bool) -> Option<Self> {
        let many = matches!(field.kind, Kind::Many | Kind::Keys);
        let offers = question::offers(draft, text, field);
        if offers.is_empty() {
            return None;
        }
        let current = draft.value(field.path);
        let current = offers
            .iter()
            .position(|offer| offer.value.as_ref() == current);
        let recommended_only = beginner && offers.iter().any(|offer| offer.recommended);
        let mut picker = Self {
            offers,
            filter: String::new(),
            matches: Vec::new(),
            cursor: 0,
            selected: many.then(|| question::selected(draft, field).into_iter().collect()),
            current,
            recommended_only,
        };
        picker.search();
        Some(picker)
    }

    /// Returns the offers that match the search.
    pub(super) fn shown(&self) -> impl Iterator<Item = &Offer> {
        self.matches
            .iter()
            .filter_map(|position| self.offers.get(*position))
    }

    /// Returns how many offers match the search.
    pub(super) fn count(&self) -> usize {
        self.matches.len()
    }

    /// Returns the position of the cursor in what's shown.
    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Returns what's searched for. Empty when nothing is.
    pub(super) fn filter(&self) -> &str {
        &self.filter
    }

    /// Returns whether more than one choice can be selected.
    pub(super) fn takes_many(&self) -> bool {
        self.selected.is_some()
    }

    pub(super) fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub(super) fn move_down(&mut self) {
        let last = self.matches.len().saturating_sub(1);
        self.cursor = (self.cursor + 1).min(last);
    }

    /// Moves the cursor to a position in what's shown.
    pub(super) fn point_at(&mut self, position: usize) {
        self.cursor = position;
    }

    /// Adds a letter to the search.
    pub(super) fn type_letter(&mut self, letter: char) {
        self.filter.push(letter);
        self.search();
    }

    /// Takes the last letter off the search.
    pub(super) fn erase_letter(&mut self) {
        self.filter.pop();
        self.search();
    }

    /// Searches for `text` instead. An empty one ends the search.
    pub(super) fn search_for(&mut self, text: &str) {
        text.clone_into(&mut self.filter);
        self.search();
    }

    /// Returns the disk that `text` names in another way than the offers do.
    pub(super) fn typed_disk(&self, text: &str) -> Option<Value> {
        question::typed_disk(&self.offers, text)
    }

    /// Takes what's selected, or what's under the cursor, as the answer.
    pub(super) fn choose(self, draft: &mut Draft, field: &Field) {
        if let Some(selected) = self.selected {
            let values: Vec<_> = selected.into_iter().collect();
            question::select(draft, field, &values);
            return;
        }
        if field.kind == Kind::Disk
            && let Some(value) = self.typed_disk(&self.filter)
        {
            draft.set(field.path, Some(value));
            return;
        }
        match self.current() {
            Some(offer) => draft.set(field.path, offer.value.clone()),
            // A disk that wasn't detected, such as one in another computer, can be typed.
            None if field.kind == Kind::Disk => draft.set(field.path, Some(self.filter.into())),
            None => {}
        }
    }

    /// Returns whether a choice is selected, when more than one can be.
    pub(super) fn is_selected(&self, offer: &Offer) -> bool {
        let value = offer.value.as_ref().and_then(|value| value.as_str());
        value
            .zip(self.selected.as_ref())
            .is_some_and(|(value, selected)| selected.contains(value))
    }

    /// Returns how many choices are left out because they aren't recommended.
    pub(super) fn left_out(&self) -> usize {
        if self.recommended_only && self.filter.is_empty() {
            self.offers.len() - self.matches.len()
        } else {
            0
        }
    }

    /// Lists every choice, and not only the recommended ones. The cursor stays on the same one.
    pub(super) fn show_all(&mut self) {
        if self.left_out() == 0 {
            return;
        }
        let under_cursor = self.matches.get(self.cursor).copied();
        self.recommended_only = false;
        self.search();
        self.move_to(under_cursor);
    }

    /// Moves the cursor to the offer at this position in `offers`, or to the top when it isn't
    /// listed.
    fn move_to(&mut self, offer: Option<usize>) {
        let cursor = self
            .matches
            .iter()
            .position(|position| Some(*position) == offer);
        self.cursor = cursor.unwrap_or(0);
    }

    /// Returns whether an offer is listed before anything is searched for. What unsets the field
    /// and what's chosen already always are, so neither is lost by pressing Enter.
    fn is_listed(&self, position: usize, offer: &Offer) -> bool {
        !self.recommended_only
            || offer.recommended
            || offer.value.is_none()
            || self.current == Some(position)
            || self.is_selected(offer)
    }

    /// Lists the offers that match the filter, best first, and moves the cursor to the top. Without
    /// a filter, it moves to the value the question has, so that Enter changes nothing.
    fn search(&mut self) {
        if self.filter.is_empty() {
            let offers = self.offers.iter().enumerate();
            self.matches = offers
                .filter(|(position, offer)| self.is_listed(*position, offer))
                .map(|(position, _)| position)
                .collect();
            self.move_to(self.current);
            return;
        }
        let mut matcher = Matcher::new(MatcherConfig::DEFAULT);
        let pattern = Pattern::parse(&self.filter, CaseMatching::Ignore, Normalization::Smart);
        let mut buffer = Vec::new();
        let mut scored: Vec<_> = self
            .offers
            .iter()
            .enumerate()
            .filter_map(|(position, offer)| {
                let haystack = format!("{} {}", offer.label, offer.summary);
                let haystack = nucleo_matcher::Utf32Str::new(&haystack, &mut buffer);
                Some((position, pattern.score(haystack, &mut matcher)?))
            })
            .collect();
        // Stable, so equal matches keep the catalog's order.
        scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
        self.matches = scored.into_iter().map(|(position, _)| position).collect();
        self.cursor = 0;
    }

    /// Returns the offer under the cursor.
    pub(super) fn current(&self) -> Option<&Offer> {
        self.offers.get(*self.matches.get(self.cursor)?)
    }

    /// Selects or unselects the offer under the cursor.
    pub(super) fn mark(&mut self) {
        let Some(value) = self
            .current()
            .and_then(|offer| offer.value.as_ref()?.as_str())
        else {
            return;
        };
        let value = value.to_owned();
        if let Some(selected) = &mut self.selected
            && !selected.remove(&value)
        {
            selected.insert(value);
        }
    }
}
