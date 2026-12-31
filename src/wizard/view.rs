//! Draws the wizard: pages on the left, questions in the middle, help beside or below them, and
//! the state of the config with the keys at the bottom.

use std::fmt::Write as _;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{
    app::{App, Body, Hit, Popup, Said, Screen, Tone},
    theme::Theme,
};

/// The smallest terminal everything fits in.
const MIN_WIDTH: u16 = 80;
const MIN_HEIGHT: u16 = 24;
/// From this width, help has its own column.
const WIDE: u16 = 110;
const SIDEBAR_WIDTH: u16 = 24;
const HELP_HEIGHT: u16 = 8;
/// The rows that stay free for questions when there are many notes above them.
const MIN_QUESTIONS: u16 = 4;

/// Where things went on screen.
#[derive(Default)]
struct Drawn {
    hits: Vec<(Rect, Hit)>,
    /// How far the plan can scroll.
    last_scroll: u16,
}

impl Drawn {
    /// Records where each row of a list is, so it can be clicked.
    fn rows(&mut self, inner: Rect, offset: usize, count: usize, hit: impl Fn(usize) -> Hit) {
        for (row, position) in (offset..count).take(inner.height.into()).enumerate() {
            let row = u16::try_from(row).unwrap_or(u16::MAX);
            let area = Rect::new(inner.x, inner.y + row, inner.width, 1);
            self.hits.push((area, hit(position)));
        }
    }
}

/// Draws the wizard, and records where clickable things went.
pub(super) fn draw(frame: &mut Frame, app: &mut App, theme: &Theme) {
    let area = frame.area();
    let mut drawn = Drawn::default();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        let message = app.too_small(MIN_WIDTH, MIN_HEIGHT);
        frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), area);
    } else {
        screen(frame, &app.screen(), theme, &mut drawn);
    }
    app.drawn(drawn.hits, drawn.last_scroll);
}

/// Draws everything on a window that's big enough.
fn screen(frame: &mut Frame, screen: &Screen, theme: &Theme, drawn: &mut Drawn) {
    let area = frame.area();
    let [top, bottom] = Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(area);
    let [left, rest] =
        Layout::horizontal([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(0)]).areas(top);
    let has_help = !screen.help.is_empty();
    let help_width = if has_help && area.width >= WIDE {
        area.width / 3
    } else {
        0
    };
    let [mut middle, mut help] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(help_width)]).areas(rest);
    if has_help && help_width == 0 {
        [middle, help] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(HELP_HEIGHT)]).areas(middle);
    }
    sidebar(frame, screen, theme, left, drawn);
    body(frame, screen, theme, middle, drawn);
    if has_help {
        let lines: Vec<_> = screen.help.iter().map(|said| line(said, theme)).collect();
        let widget = Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .block(block(theme, screen.help_title.clone()));
        frame.render_widget(widget, help);
    }
    let [state, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(bottom);
    let message = Paragraph::new(line(&screen.state, theme)).wrap(Wrap { trim: true });
    frame.render_widget(message, state);
    frame.render_widget(
        Paragraph::new(screen.keys.as_str()).style(theme.muted),
        keys,
    );
    popup(frame, &screen.popup, theme, middle, drawn);
}

/// Returns text in the style of its tone.
fn line<'a>((tone, text): &'a Said, theme: &Theme) -> Line<'a> {
    let style = match tone {
        Tone::Plain => Style::new(),
        Tone::Accent => theme.accent,
        Tone::Muted => theme.muted,
        Tone::Warning => theme.warning,
        Tone::Error => theme.error,
    };
    Line::styled(text.as_str(), style)
}

/// Returns a rounded box with a title.
fn block<'a>(theme: &Theme, title: String) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.muted)
        .title(Span::styled(title, theme.accent))
}

/// Draws the list of pages.
fn sidebar(frame: &mut Frame, screen: &Screen, theme: &Theme, area: Rect, drawn: &mut Drawn) {
    let items: Vec<_> = screen
        .pages
        .iter()
        .map(|said| ListItem::new(line(said, theme)))
        .collect();
    let block = block(theme, "tuxsculpt".to_owned());
    let inner = block.inner(area);
    let mut state = ListState::default().with_selected(Some(screen.page));
    frame.render_stateful_widget(List::new(items).block(block), area, &mut state);
    drawn.rows(inner, state.offset(), screen.pages.len(), Hit::Page);
}

/// Draws the questions with their values, or the plan.
fn body(frame: &mut Frame, screen: &Screen, theme: &Theme, area: Rect, drawn: &mut Drawn) {
    let block = block(theme, screen.title.clone());
    let inner = block.inner(area);
    match &screen.body {
        Body::Review { lines, scroll } => {
            let lines: Vec<_> = lines.iter().map(|text| Line::from(text.as_str())).collect();
            let widget = Paragraph::new(lines).wrap(Wrap { trim: false });
            let rows = u16::try_from(widget.line_count(inner.width)).unwrap_or(u16::MAX);
            drawn.last_scroll = rows.saturating_sub(inner.height);
            let scroll = (*scroll).min(drawn.last_scroll);
            frame.render_widget(widget.scroll((scroll, 0)).block(block), area);
        }
        Body::Questions { rows, current } => {
            frame.render_widget(block, area);
            let mut notes: Vec<_> = screen
                .notes
                .iter()
                .map(|note| Line::from(note.as_str()))
                .collect();
            if let Some((total, sizes)) = &screen.partitions {
                // Above the legend.
                notes.insert(
                    1.min(notes.len()),
                    Line::from(partition_bar(sizes, *total, inner.width)),
                );
            }
            if !notes.is_empty() {
                notes.push(Line::default());
            }
            let height = u16::try_from(notes.len())
                .unwrap_or(u16::MAX)
                .min(inner.height.saturating_sub(MIN_QUESTIONS));
            let [top, list] =
                Layout::vertical([Constraint::Length(height), Constraint::Min(0)]).areas(inner);
            frame.render_widget(Paragraph::new(notes).style(theme.muted), top);
            let items: Vec<_> = rows.iter().map(|row| ListItem::new(row.as_str())).collect();
            let mut state = ListState::default().with_selected(Some(*current));
            let widget = List::new(items).highlight_style(theme.focus);
            frame.render_stateful_widget(widget, list, &mut state);
            drawn.rows(list, state.offset(), rows.len(), Hit::Field);
        }
    }
}

/// Draws partitions to scale, numbered in order.
fn partition_bar(sizes: &[u64], total: u64, width: u16) -> String {
    let mut bar = String::new();
    for (number, size) in (1..).zip(sizes) {
        let share = size.saturating_mul(width.into()) / total.max(1);
        // At least enough for the number, however small the partition is.
        let inside = usize::try_from(share).unwrap_or(0).max(3) - 2;
        // Writing to a string can't fail.
        let _ = write!(bar, "[{number:─^inside$}]");
    }
    bar
}

/// Draws what's open over the body: a question, a list or a text field.
fn popup(frame: &mut Frame, popup: &Popup, theme: &Theme, area: Rect, drawn: &mut Drawn) {
    match popup {
        Popup::None => {}
        Popup::Confirm(question) => {
            let area = centered(area, 3);
            frame.render_widget(Clear, area);
            let message = Paragraph::new(question.as_str());
            frame.render_widget(message.block(block(theme, String::new())), area);
        }
        Popup::Input { title, input } => {
            let area = centered(area, 3);
            frame.render_widget(Clear, area);
            let block = block(theme, title.clone());
            let inner = block.inner(area);
            frame.render_widget(block, area);
            frame.render_widget(*input, inner);
        }
        Popup::List {
            title,
            items,
            current,
            empty,
        } => {
            let height = u16::try_from(items.len().max(1) + 2).unwrap_or(u16::MAX);
            let area = centered(area, height);
            frame.render_widget(Clear, area);
            let block = block(theme, title.clone());
            let inner = block.inner(area);
            if items.is_empty() {
                let message = Paragraph::new(empty.as_str()).wrap(Wrap { trim: true });
                frame.render_widget(message.block(block), area);
                return;
            }
            let rows: Vec<_> = items
                .iter()
                .map(|(label, summary)| {
                    ListItem::new(Line::from(vec![
                        Span::raw(format!("{label}  ")),
                        Span::styled(summary.as_str(), theme.muted),
                    ]))
                })
                .collect();
            let mut state = ListState::default().with_selected(Some(*current));
            let widget = List::new(rows).block(block).highlight_style(theme.focus);
            frame.render_stateful_widget(widget, area, &mut state);
            drawn.rows(inner, state.offset(), items.len(), Hit::Offer);
        }
    }
}

/// Returns a box of `height` rows in the middle of `area`.
fn centered(area: Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let y = area.y + (area.height - height) / 2;
    Rect::new(area.x + 1, y, area.width.saturating_sub(2), height)
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    use serde_json::json;

    use super::{
        super::{
            app::tests::{app, app_of_system, app_on},
            form::PAGES,
            theme::Depth,
        },
        *,
    };
    use crate::detect::Hardware;

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let theme = Theme::new(Depth::None, false);
        terminal.draw(|frame| draw(frame, app, &theme)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(width.into())
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn the_first_page_fits_80_by_24() {
        insta::assert_snapshot!(screen(&mut app(), 80, 24));
    }

    #[test]
    fn gentoo_has_a_page_for_building_your_own() {
        let today = jiff::civil::date(2026, 12, 21);
        let config = json!({ "distro": { "name": "gentoo" }, "gentoo": { "use": ["-X"] } });
        let draft = crate::wizard::draft::Draft::new(config, None, today);
        let mut app = App::new(draft, "tuxsculpt.json".into(), false);
        app.on_key(KeyCode::Tab.into());
        app.on_key(KeyCode::Tab.into());
        insta::assert_snapshot!(screen(&mut app, 80, 24));
    }

    #[test]
    fn a_picker_lists_the_presets() {
        let mut app = app();
        app.on_key(KeyCode::Enter.into());
        insta::assert_snapshot!(screen(&mut app, 80, 24));
    }

    #[test]
    fn many_partitions_leave_room_for_the_questions() {
        let partition = |number: u8| {
            json!({
                "path": format!("/dev/sda{number}"), "ids": [], "size_bytes": 50_000_000_000_u64,
                "used_bytes": null, "filesystem": "ext4", "label": null, "mounted": false,
            })
        };
        let disk = json!({
            "path": "/dev/sda", "ids": [], "model": null, "serial": null,
            "size_bytes": 1_000_000_000_000_u64, "removable": false, "filesystem": null,
            "partitions": (1..=15).map(partition).collect::<Vec<_>>(),
        });
        let hardware: Hardware = serde_json::from_value(json!({
            "product": null, "virtual_machine": null, "memory_bytes": null, "secure_boot": null,
            "cpu": { "vendor": null, "architecture": "x86_64", "threads": 1, "x86_level": null },
            "firmware": "uefi", "tpm2": false, "apple_t2": false, "gpus": [], "disks": [disk],
        }))
        .unwrap();
        let mut app = app_on(json!({ "disk": { "target": "/dev/sda" } }), Some(hardware));
        let position = PAGES.iter().position(|page| page.id == "disk").unwrap();
        for _ in 0..position {
            app.on_key(KeyCode::Tab.into());
        }
        let shown = screen(&mut app, 80, 24);
        let label = app.screen().body;
        let Body::Questions { rows, .. } = label else {
            panic!("no questions");
        };
        let first = rows[0].split("  ").next().unwrap();
        assert!(shown.contains(first), "{shown}");
        assert!(shown.contains("/dev/sda1 "), "{shown}");
    }

    #[test]
    fn beginner_mode_marks_recommended_choices_and_its_keys_fit() {
        let mut app = app();
        app.on_key(KeyCode::F(3).into());
        app.on_key(KeyCode::Tab.into());
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("F3 beginner mode off"), "{shown}");
        app.on_key(KeyCode::Enter.into());
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("fedora (recommended)"), "{shown}");
        assert!(shown.contains("4 more"), "{shown}");
        assert!(shown.contains("F3 show all"), "{shown}");
    }

    #[test]
    fn the_overview_of_a_system_shows_its_drift() {
        insta::assert_snapshot!(screen(&mut app_of_system(), 80, 24));
    }

    #[test]
    fn the_review_of_a_change_shows_the_differences_and_steps() {
        let mut app = app_of_system();
        // Network and sound, where the computer's name is the first question.
        while app.screen().title.split(" · ").next() != Some("Network and sound") {
            app.on_key(KeyCode::Tab.into());
        }
        app.on_key(KeyCode::Enter.into());
        for letter in "2".chars() {
            app.on_key(KeyCode::Char(letter).into());
        }
        app.on_key(KeyCode::Enter.into());
        while app.screen().title != "Review" {
            app.on_key(KeyCode::Tab.into());
            screen(&mut app, 80, 24);
        }
        insta::assert_snapshot!(screen(&mut app, 80, 24));
    }

    #[test]
    fn a_small_window_says_what_it_needs() {
        let shown = screen(&mut app(), 60, 20);
        assert!(shown.contains("at least 80×24"), "{shown}");
    }

    #[test]
    fn every_page_draws_and_the_review_lists_problems() {
        let mut app = app();
        for _ in 1..PAGES.len() {
            app.on_key(KeyCode::Tab.into());
            screen(&mut app, 80, 24);
            screen(&mut app, 140, 40);
        }
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("Fix these before installing"), "{shown}");
    }
}
