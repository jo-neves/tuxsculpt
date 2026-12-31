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
    form::{Field, Kind, Page},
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
    pub(super) fn search(&mut self) {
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
    pages: Vec<&'static Page>,
    page: usize,
    field: usize,
    /// The IDs of the pages that were shown.
    visited: BTreeSet<&'static str>,
    mode: Mode,
    help: bool,
    pub(super) contrast: bool,
    /// Keeps help open, and lists recommended choices first.
    beginner: bool,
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
    pub(super) fn new(draft: Draft, save_to: PathBuf, beginner: bool) -> Self {
        let pages = draft.pages();
        let visited = pages.first().map(|page| page.id).into_iter().collect();
        Self {
            pages,
            draft,
            text: Text::english(),
            page: 0,
            field: 0,
            visited,
            mode: Mode::Browse,
            help: true,
            contrast: false,
            beginner,
            scroll: 0,
            note: None,
            hits: Vec::new(),
            end: None,
            save_to,
        }
    }

    /// Returns the page on screen.
    fn current_page(&self) -> &'static Page {
        self.pages[self.page]
    }

    /// Returns the question under the cursor. `None` on the review page.
    fn current_field(&self) -> Option<&'static Field> {
        self.current_page().fields.get(self.field)
    }

    /// Returns whether the page on screen is the review, which shows the plan.
    fn is_review(&self) -> bool {
        self.current_page().id == "review"
    }

    /// Returns whether the page on screen only has something to read.
    fn is_text(&self) -> bool {
        self.current_page().fields.is_empty()
    }

    /// Hands back the config when the wizard is done with it.
    pub(super) fn into_draft(self) -> Draft {
        self.draft
    }

    /// Shows another page, from its first question.
    fn go_to(&mut self, page: usize) {
        self.page = page.min(self.pages.len() - 1);
        self.visited.insert(self.current_page().id);
        self.field = 0;
        self.scroll = 0;
    }

    /// Asks about what the last answer needs, and stays on the same page.
    fn update_pages(&mut self) {
        let shown = self.current_page().id;
        self.pages = self.draft.pages();
        let place = self.pages.iter().position(|page| page.id == shown);
        // Only an answer on an earlier page takes away a page.
        self.page = place.unwrap_or_default();
    }

    /// Handles a key press.
    pub(super) fn on_key(&mut self, key: KeyEvent) {
        self.handle(key);
        self.update_pages();
    }

    fn handle(&mut self, key: KeyEvent) {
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
            KeyCode::Up if self.is_text() => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down if self.is_text() => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Up => self.field = self.field.saturating_sub(1),
            KeyCode::Down => self.field = (self.field + 1).min(last),
            // Beginner mode keeps it open, so the key would only have an effect later.
            KeyCode::Char('?') if !self.beginner => self.help = !self.help,
            KeyCode::F(2) => self.contrast = !self.contrast,
            KeyCode::F(3) => {
                self.beginner = !self.beginner;
                let words = if self.beginner {
                    "beginner-on"
                } else {
                    "beginner-off"
                };
                self.note = Some(self.text.get(words));
            }
            KeyCode::Char('s') => {
                self.mode = Mode::Save(line(&self.save_to.display().to_string()));
            }
            KeyCode::Enter if self.is_review() => {
                if self.draft.is_ready() {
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
        if self.draft.is_read_only(field) {
            self.note = Some(format!("⚠ {}.", self.text.get("help-fixed")));
            return;
        }
        match field.kind {
            Kind::Toggle | Kind::Secret(_) => question::cycle(&mut self.draft, field),
            Kind::Line | Kind::List | Kind::Words | Kind::Number => {
                self.mode = Mode::Type(line(&question::typed(&self.draft, field)));
            }
            Kind::Preset | Kind::Disk | Kind::Choice | Kind::Many | Kind::Keys => {
                if let Some(picker) = Picker::new(&self.draft, &self.text, field, self.beginner) {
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
            KeyCode::F(3) => picker.show_all(),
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
    use std::collections::BTreeMap;

    use jiff::civil::Date;
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        config::Config,
        detect::Hardware,
        plan::{Applied, change, plan},
        resolve::resolve,
        wizard::{
            form::PAGES,
            system::{Outside, System},
        },
    };

    pub(in crate::wizard) fn app() -> App {
        app_on(json!({}), None)
    }

    pub(in crate::wizard) fn app_on(document: Value, hardware: Option<Hardware>) -> App {
        let draft = Draft::new(document, hardware, Date::constant(2026, 12, 21));
        App::new(draft, PathBuf::from("my.json"), false)
    }

    /// Changes a system that has VLC, and that someone installed htop on.
    pub(in crate::wizard) fn app_of_system() -> App {
        App::new(draft_of_system(), PathBuf::from("my.json"), false)
    }

    pub(in crate::wizard) fn draft_of_system() -> Draft {
        let config = json!({
            "distro": { "name": "arch" }, "disk": { "target": "/dev/disk/by-id/x" },
            "network": { "hostname": "pc" }, "apps": { "catalog": ["vlc"] },
            "users": { "accounts": [
                { "name": "ana", "admin": true, "password": { "secret": "ana" } },
            ] },
        });
        let config: Config = serde_json::from_value(config).unwrap();
        let today = Date::constant(2026, 12, 21);
        let installed = plan(&config, None, today).unwrap();
        let config = resolve(&config, None).unwrap().config;
        let applied = Applied::new(&installed, &config);
        let planner = move |config: &Config| {
            change(&applied, config, None, &BTreeMap::new(), today).map(|change| change.plan)
        };
        let system = System {
            planner: Box::new(planner),
            config,
            installed: "2026-12-01 10:00".to_owned(),
            changed: Some("2026-12-20 18:30".to_owned()),
            drift: vec![(Outside::PackagesAdded, vec!["htop".to_owned()])],
        };
        Draft::of_system(system, None, today)
    }

    #[test]
    fn what_needs_a_reinstall_is_read_only_on_an_installed_system() {
        let mut app = app_of_system();
        let page = app.pages.iter().position(|page| page.id == "distro");
        app.go_to(page.unwrap());
        press(&mut app, &[KeyCode::Enter]);
        assert!(matches!(app.mode, Mode::Browse));
        assert!(app.note.as_ref().unwrap().contains("without reinstalling"));
    }

    #[test]
    fn choosing_gentoo_adds_its_page_and_keeps_the_place() {
        let mut app = app();
        let ids = |app: &App| app.pages.iter().map(|page| page.id).collect::<Vec<_>>();
        press(
            &mut app,
            &[KeyCode::Tab, KeyCode::Tab, KeyCode::BackTab, KeyCode::Enter],
        );
        press(
            &mut app,
            &"gentoo".chars().map(KeyCode::Char).collect::<Vec<_>>(),
        );
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_page().id, "distro");
        assert_eq!(ids(&app)[1..4], ["distro", "gentoo", "disk"]);
        // The page after it was seen already, and the new one wasn't.
        assert!(app.visited.contains("disk") && !app.visited.contains("gentoo"));
        app.draft.set("distro.name", Some(json!("arch")));
        press(&mut app, &[KeyCode::Tab]);
        assert!(!ids(&app).contains(&"gentoo"));
    }

    #[test]
    fn a_password_that_stays_is_shown_as_set() {
        let app = app_of_system();
        let mut fields = PAGES.iter().flat_map(|page| page.fields);
        let field = fields
            .find(|field| matches!(field.kind, Kind::Secret(_)) && field.path.contains("accounts"));
        assert_eq!(question::show(&app.draft, &app.text, field.unwrap()), "Set");
    }

    #[test]
    fn applying_needs_something_to_change() {
        let mut app = app_of_system();
        app.go_to(app.pages.len() - 1);
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.end, None);
        app.draft.set("network.hostname", Some(json!("laptop")));
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.end, Some(End::Install));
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

    /// Opens the list for a question, and returns the app with what it lists.
    fn open_list(app: &mut App, page: &str, field: usize) -> Vec<String> {
        app.go_to(PAGES.iter().position(|found| found.id == page).unwrap());
        app.field = field;
        press(app, &[KeyCode::Enter]);
        listed(app)
    }

    fn listed(app: &App) -> Vec<String> {
        let Mode::Pick(picker) = &app.mode else {
            panic!("no list is open");
        };
        picker.shown().map(|offer| offer.label.clone()).collect()
    }

    #[test]
    fn beginner_mode_lists_recommended_choices_first() {
        let mut app = app();
        press(&mut app, &[KeyCode::F(3)]);
        let shown = open_list(&mut app, "disk", 5);
        assert_eq!(shown, ["Not set", "ext4"]);
        // Searching finds the others.
        write(&mut app, "zfs");
        assert_eq!(listed(&app), ["zfs"]);
        press(&mut app, &[KeyCode::Backspace; 3]);
        assert_eq!(listed(&app), ["Not set", "ext4"]);
        press(&mut app, &[KeyCode::F(3)]);
        assert!(listed(&app).contains(&"zfs".to_owned()));
    }

    #[test]
    fn beginner_mode_keeps_what_is_chosen_in_the_list() {
        let mut app = app_on(json!({"disk": {"filesystem": "xfs"}}), None);
        press(&mut app, &[KeyCode::F(3)]);
        assert_eq!(open_list(&mut app, "disk", 5), ["Not set", "ext4", "xfs"]);
        // The cursor starts on it, so Enter changes nothing.
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.draft.value("disk.filesystem"), Some(&json!("xfs")));
    }

    #[test]
    fn listing_every_choice_or_clearing_a_search_keeps_the_value() {
        for keys in [
            [KeyCode::F(3)].as_slice(),
            &[KeyCode::Char('z'), KeyCode::Backspace],
        ] {
            for beginner in [true, false] {
                let mut app = app_on(json!({"disk": {"filesystem": "xfs"}}), None);
                app.beginner = beginner;
                open_list(&mut app, "disk", 5);
                press(&mut app, keys);
                press(&mut app, &[KeyCode::Enter]);
                assert_eq!(
                    app.draft.value("disk.filesystem"),
                    Some(&json!("xfs")),
                    "{keys:?}, beginner: {beginner}"
                );
            }
        }
    }

    #[test]
    fn beginner_mode_lists_everything_when_nothing_is_recommended() {
        let mut app = app();
        press(&mut app, &[KeyCode::F(3)]);
        assert!(open_list(&mut app, "preset", 0).len() > 2);
    }

    #[test]
    fn beginner_mode_keeps_help_open() {
        let mut app = app();
        let hidden = Vec::new();
        press(&mut app, &[KeyCode::Char('?')]);
        assert_eq!(app.screen().help, hidden);
        press(&mut app, &[KeyCode::F(3)]);
        assert_ne!(app.screen().help, hidden);
        press(&mut app, &[KeyCode::Char('?')]);
        assert_ne!(app.screen().help, hidden);
        // The key did nothing, so help is as it was before beginner mode.
        press(&mut app, &[KeyCode::F(3)]);
        assert_eq!(app.screen().help, hidden);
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
