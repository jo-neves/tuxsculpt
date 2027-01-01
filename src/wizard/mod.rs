//! The wizard: a terminal interface that edits the config of a new or an installed system. It only changes the config;
//! planning and installing are the same as on the command line.

mod app;
mod draft;
mod form;
mod picker;
mod plain;
mod question;
mod system;
mod text;
mod theme;
mod view;

use std::{
    io,
    path::{Path, PathBuf},
};

use ratatui::crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
    execute,
};

#[cfg(target_os = "linux")]
pub(crate) use self::system::{Outside, System};
use self::{
    app::App,
    theme::{Depth, Theme},
};
pub(crate) use self::{
    app::End,
    draft::{DEFAULT_FILE, Draft},
};

/// Puts the terminal back when dropped, so it's put back after a crash too. Ratatui's own panic
/// hook doesn't turn mouse capture off.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        // Nothing more can be done when the terminal can't be written to.
        let _ = execute!(io::stdout(), DisableMouseCapture);
        ratatui::restore();
    }
}

/// Runs the full-screen wizard until the user quits or asks to install.
pub(crate) fn full_screen(
    draft: Draft,
    save_to: PathBuf,
    beginner: bool,
) -> io::Result<(End, Draft)> {
    let mut terminal = ratatui::try_init()?;
    let _restore = Restore;
    execute!(io::stdout(), EnableMouseCapture)?;
    let depth = Depth::detect(|name| std::env::var(name).ok());
    let mut app = App::new(draft, save_to, beginner);
    loop {
        let theme = Theme::new(depth, app.contrast);
        terminal.draw(|frame| view::draw(frame, &mut app, &theme))?;
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => app.on_key(key),
            Event::Mouse(mouse) => app.on_mouse(mouse),
            _ => {}
        }
        if let Some(end) = app.end {
            return Ok((end, app.into_draft()));
        }
    }
}

/// Runs the wizard one line at a time.
pub(crate) fn line_by_line(
    mut draft: Draft,
    save_to: &Path,
    beginner: bool,
) -> io::Result<(End, Draft)> {
    let end = plain::run(
        &mut draft,
        save_to,
        beginner,
        io::stdin().lock(),
        io::stdout().lock(),
    )?;
    Ok((end, draft))
}
