//! The wizard's state, and how keys and the mouse change it.

use std::{collections::BTreeSet, path::PathBuf};

use nucleo_matcher::{
    Config as MatcherConfig, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
};
use ratatui_textarea::{CursorMove, TextArea};

mod screen;

pub(super) use self::screen::{Body, Popup, Said, Screen, Tone};
use super::{
    draft::Draft,
    form::{Field, Kind, PAGES, Page},
    question::{self, Offer},
    text::Text,
};

/// How the wizard ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Quit,
    Install,
}

/// What the keys do at the moment.
pub(super) enum Mode {
    /// Moving between pages and questions.
    Browse,
    /// Choosing from a list.
    Pick(Picker),
    /// Typing an answer.
    Type(Box<TextArea<'static>>),
    /// Typing where to save.
    Save(Box<TextArea<'static>>),
    /// Confirming that changes can be lost.
    Quit,
}

/// A list to choose from, narrowed by typing.
pub(super) struct Picker {
    pub(super) offers: Vec<Offer>,
    pub(super) filter: String,
    /// Positions in `offers` that match the filter, best first.
    pub(super) matches: Vec<usize>,
    /// Position in `matches`.
    pub(super) cursor: usize,
    /// The selected values, when more than one can be.
    pub(super) selected: Option<BTreeSet<String>>,
}

impl Picker {
    /// Returns the list for a question, or `None` when it's answered another way.
    pub(super) fn new(draft: &Draft, text: &Text, field: &Field) -> Option<Self> {
        let many = matches!(field.kind, Kind::Many | Kind::Keys);
        let offers = question::offers(draft, text, field);
        if offers.is_empty() {
            return None;
        }
        let current = draft.value(field.path);
        let cursor = offers
            .iter()
            .position(|offer| offer.value.as_ref() == current);
        let mut picker = Self {
            offers,
            filter: String::new(),
            matches: Vec::new(),
            cursor: 0,
            selected: many.then(|| question::selected(draft, field).into_iter().collect()),
        };
        picker.search();
        picker.cursor = cursor.unwrap_or(0);
        Some(picker)
    }

    /// Returns the offers that match the search.
    pub(super) fn shown(&self) -> impl Iterator<Item = &Offer> {
        self.matches
            .iter()
            .filter_map(|position| self.offers.get(*position))
    }

    /// Returns whether a choice is selected, when more than one can be.
    pub(super) fn is_selected(&self, offer: &Offer) -> bool {
        let value = offer.value.as_ref().and_then(|value| value.as_str());
        value
            .zip(self.selected.as_ref())
            .is_some_and(|(value, selected)| selected.contains(value))
    }

    /// Lists the offers that match the filter, best first, and moves the cursor to the top.
    pub(super) fn search(&mut self) {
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
    fn mark(&mut self) {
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

/// Something on screen that can be clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Page(usize),
    Field(usize),
    Offer(usize),
}

pub(super) struct App {
    draft: Draft,
    text: Text,
    page: usize,
    field: usize,
    visited: BTreeSet<usize>,
    mode: Mode,
    help: bool,
    pub(super) contrast: bool,
    /// Lines scrolled past on the review page.
    scroll: u16,
    /// What just happened, shown until the next key.
    note: Option<String>,
    /// Where the clickable things were last drawn.
    hits: Vec<(Rect, Hit)>,
    pub(super) end: Option<End>,
    save_to: PathBuf,
}

impl App {
    /// Starts at the first page. `save_to` is offered when saving.
    pub(super) fn new(draft: Draft, save_to: PathBuf) -> Self {
        Self {
            draft,
            text: Text::english(),
            page: 0,
            field: 0,
            visited: BTreeSet::from([0]),
            mode: Mode::Browse,
            help: true,
            contrast: false,
            scroll: 0,
            note: None,
            hits: Vec::new(),
            end: None,
            save_to,
        }
    }

    /// Returns the page on screen.
    fn current_page(&self) -> &'static Page {
        &PAGES[self.page]
    }

    /// Returns the question under the cursor. `None` on the review page.
    fn current_field(&self) -> Option<&'static Field> {
        self.current_page().fields.get(self.field)
    }

    /// Returns whether the page on screen is the review, which shows the plan.
    fn is_review(&self) -> bool {
        self.current_page().fields.is_empty()
    }

    /// Hands back the config when the wizard is done with it.
    pub(super) fn into_draft(self) -> Draft {
        self.draft
    }

    /// Shows another page, from its first question.
    fn go_to(&mut self, page: usize) {
        self.page = page.min(PAGES.len() - 1);
        self.visited.insert(self.page);
        self.field = 0;
        self.scroll = 0;
    }

    /// Handles a key press.
    pub(super) fn on_key(&mut self, key: KeyEvent) {
        self.note = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.end = Some(End::Quit);
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Browse) {
            Mode::Browse => self.browse(key),
            Mode::Pick(picker) => self.pick(picker, key),
            Mode::Type(input) => self.type_answer(input, key),
            Mode::Save(input) => self.type_path(input, key),
            Mode::Quit => match key.code {
                KeyCode::Char('y') => self.end = Some(End::Quit),
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.mode = Mode::Quit,
            },
        }
    }

    /// Handles a key while moving between pages and questions.
    fn browse(&mut self, key: KeyEvent) {
        let last = self.current_page().fields.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.draft.has_changes() {
                    self.mode = Mode::Quit;
                } else {
                    self.end = Some(End::Quit);
                }
            }
            KeyCode::Tab | KeyCode::PageDown | KeyCode::Right => self.go_to(self.page + 1),
            KeyCode::BackTab | KeyCode::PageUp | KeyCode::Left => {
                self.go_to(self.page.saturating_sub(1));
            }
            KeyCode::Up if self.is_review() => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down if self.is_review() => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up => self.field = self.field.saturating_sub(1),
            KeyCode::Down => self.field = (self.field + 1).min(last),
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::F(2) => self.contrast = !self.contrast,
            KeyCode::Char('s') => {
                self.mode = Mode::Save(line(&self.save_to.display().to_string()));
            }
            KeyCode::Enter if self.is_review() => {
                if self.draft.plan().is_some() {
                    self.end = Some(End::Install);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.open(),
            _ => {}
        }
    }

    /// Starts answering the current question.
    fn open(&mut self) {
        let Some(field) = self.current_field() else {
            return;
        };
        match field.kind {
            Kind::Toggle | Kind::Secret(_) => question::cycle(&mut self.draft, field),
            Kind::Line | Kind::List | Kind::Words | Kind::Number => {
                self.mode = Mode::Type(line(&question::typed(&self.draft, field)));
            }
            Kind::Preset | Kind::Disk | Kind::Choice | Kind::Many | Kind::Keys => {
                if let Some(picker) = Picker::new(&self.draft, &self.text, field) {
                    self.mode = Mode::Pick(picker);
                }
            }
        }
    }

    /// Handles a key while choosing from a list.
    fn pick(&mut self, mut picker: Picker, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                self.choose(picker);
                return;
            }
            KeyCode::Up => picker.cursor = picker.cursor.saturating_sub(1),
            KeyCode::Down => {
                let last = picker.matches.len().saturating_sub(1);
                picker.cursor = (picker.cursor + 1).min(last);
            }
            KeyCode::Char(' ') if picker.selected.is_some() => picker.mark(),
            KeyCode::Char(letter) => {
                picker.filter.push(letter);
                picker.search();
            }
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.search();
            }
            _ => {}
        }
        self.mode = Mode::Pick(picker);
    }

    /// Takes what the picker has as the answer.
    fn choose(&mut self, picker: Picker) {
        let Some(field) = self.current_field() else {
            return;
        };
        if let Some(selected) = picker.selected {
            let values: Vec<_> = selected.into_iter().collect();
            question::select(&mut self.draft, field, &values);
            return;
        }
        if field.kind == Kind::Disk
            && let Some(value) = question::typed_disk(&picker.offers, &picker.filter)
        {
            self.draft.set(field.path, Some(value));
            return;
        }
        match picker.current() {
            Some(offer) => self.draft.set(field.path, offer.value.clone()),
            // A disk that wasn't detected, such as one in another computer, can be typed.
            None if field.kind == Kind::Disk => {
                self.draft.set(field.path, Some(picker.filter.into()));
            }
            None => {}
        }
    }

    /// Handles a key while typing an answer.
    fn type_answer(&mut self, mut input: Box<TextArea<'static>>, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                let Some(field) = self.current_field() else {
                    return;
                };
                match question::enter(&mut self.draft, field, &input.lines().concat()) {
                    Ok(()) => return,
                    Err(problem) => self.note = Some(self.text.get(problem)),
                }
            }
            _ => {
                input.input(key);
            }
        }
        self.mode = Mode::Type(input);
    }

    /// Handles a key while typing where to save, and saves on Enter.
    fn type_path(&mut self, mut input: Box<TextArea<'static>>, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {}
            KeyCode::Enter => {
                let path = input.lines().concat();
                self.note = Some(match self.draft.save(path.as_ref()) {
                    Ok(()) => {
                        self.save_to = PathBuf::from(&path);
                        self.text.with("status-saved", &[("path", &path)])
                    }
                    Err(error) => self.text.with(
                        "status-not-saved",
                        &[("path", &path), ("reason", &error.to_string())],
                    ),
                });
            }
            _ => {
                input.input(key);
                self.mode = Mode::Save(input);
            }
        }
    }

    /// Handles a click or scroll. A scroll moves like the arrow keys.
    pub(super) fn on_mouse(&mut self, event: MouseEvent) {
        match event.kind {
            MouseEventKind::ScrollUp => self.on_key(KeyCode::Up.into()),
            MouseEventKind::ScrollDown => self.on_key(KeyCode::Down.into()),
            MouseEventKind::Down(MouseButton::Left) => {
                let at = Position::new(event.column, event.row);
                let hit = self.hits.iter().find(|(area, _)| area.contains(at));
                if let Some((_, hit)) = hit.copied() {
                    self.click(hit);
                }
            }
            _ => {}
        }
    }

    /// Does what clicking a page, a question or a choice does.
    fn click(&mut self, hit: Hit) {
        match (hit, &mut self.mode) {
            (Hit::Page(page), Mode::Browse) => self.go_to(page),
            (Hit::Field(field), Mode::Browse) => {
                self.field = field;
                self.open();
            }
            (Hit::Offer(position), Mode::Pick(picker)) => {
                picker.cursor = position;
                let key = if picker.selected.is_some() {
                    KeyCode::Char(' ')
                } else {
                    KeyCode::Enter
                };
                self.on_key(key.into());
            }
            _ => {}
        }
    }
}

/// Returns a 1-line input holding `text`, with the cursor at its end.
fn line(text: &str) -> Box<TextArea<'static>> {
    let mut input = TextArea::new(vec![text.to_owned()]);
    input.move_cursor(CursorMove::End);
    Box::new(input)
}

#[cfg(test)]
pub(super) mod tests {
    use jiff::civil::Date;
    use serde_json::{Value, json};

    use super::*;
    use crate::detect::Hardware;

    pub(in crate::wizard) fn app() -> App {
        app_on(json!({}), None)
    }

    pub(in crate::wizard) fn app_on(document: Value, hardware: Option<Hardware>) -> App {
        let draft = Draft::new(document, hardware, Date::constant(2026, 12, 21));
        App::new(draft, PathBuf::from("my.json"))
    }

    fn press(app: &mut App, keys: &[KeyCode]) {
        for key in keys {
            app.on_key((*key).into());
        }
    }

    fn write(app: &mut App, text: &str) {
        for letter in text.chars() {
            press(app, &[KeyCode::Char(letter)]);
        }
    }

    #[test]
    fn choosing_a_preset_sets_extends() {
        let mut app = app();
        press(&mut app, &[KeyCode::Enter]);
        write(&mut app, "omarchy");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.draft.document(), &json!({"extends": "omarchy-like"}));
    }

    #[test]
    fn escape_leaves_the_answer_alone() {
        let mut app = app();
        press(&mut app, &[KeyCode::Enter, KeyCode::Down, KeyCode::Esc]);
        assert_eq!(app.draft.document(), &json!({}));
    }

    #[test]
    fn a_typed_answer_is_kept() {
        let mut app = app();
        press(&mut app, &[KeyCode::Tab, KeyCode::Down, KeyCode::Enter]);
        write(&mut app, "13");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.draft.document(), &json!({"distro": {"release": "13"}}));
    }

    #[test]
    fn space_selects_several() {
        let mut app = app();
        app.go_to(PAGES.iter().position(|page| page.id == "desktop").unwrap());
        press(
            &mut app,
            &[
                KeyCode::Enter,
                KeyCode::Char(' '),
                KeyCode::Down,
                KeyCode::Char(' '),
                KeyCode::Enter,
            ],
        );
        let desktops = app.draft.value("desktop.environments").unwrap();
        assert_eq!(desktops.as_array().unwrap().len(), 2, "{desktops}");
    }

    #[test]
    fn quitting_with_changes_asks_first() {
        let mut app = app();
        press(
            &mut app,
            &[
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::Char('q'),
            ],
        );
        assert!(matches!(app.mode, Mode::Quit));
        press(&mut app, &[KeyCode::Char('n')]);
        assert_eq!(app.end, None);
        press(&mut app, &[KeyCode::Char('q'), KeyCode::Char('y')]);
        assert_eq!(app.end, Some(End::Quit));
    }

    #[test]
    fn install_needs_a_config_without_errors() {
        let mut app = app();
        app.go_to(PAGES.len() - 1);
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.end, None);
    }
}
