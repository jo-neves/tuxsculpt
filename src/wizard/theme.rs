//! Colors for the terminal at hand. Nothing depends on color alone.

use ratatui::style::{Color, Modifier, Style};

/// How many colors the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Depth {
    None,
    Basic,
    Indexed,
    Full,
}

impl Depth {
    /// Reads the depth from the environment variables, as `lookup` returns them.
    pub(super) fn detect(lookup: impl Fn(&str) -> Option<String>) -> Self {
        // https://no-color.org: any non-empty value turns color off.
        if lookup("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Self::None;
        }
        let colors = lookup("COLORTERM").unwrap_or_default();
        if colors.contains("truecolor") || colors.contains("24bit") {
            return Self::Full;
        }
        if lookup("TERM").is_some_and(|term| term.contains("256color")) {
            return Self::Indexed;
        }
        Self::Basic
    }
}

pub(super) struct Theme {
    pub(super) accent: Style,
    pub(super) muted: Style,
    pub(super) error: Style,
    pub(super) warning: Style,
    pub(super) focus: Style,
}

impl Theme {
    pub(super) fn new(depth: Depth, high_contrast: bool) -> Self {
        let color = |full: Color, indexed: u8, basic: Color| match depth {
            Depth::None => Style::new(),
            Depth::Basic => Style::new().fg(basic),
            Depth::Indexed => Style::new().fg(Color::Indexed(indexed)),
            Depth::Full => Style::new().fg(full),
        };
        let focus = Style::new().add_modifier(Modifier::REVERSED);
        if high_contrast {
            let bold = Style::new().add_modifier(Modifier::BOLD);
            return Self {
                accent: bold,
                muted: Style::new(),
                error: bold,
                warning: bold,
                focus: focus.add_modifier(Modifier::BOLD),
            };
        }
        Self {
            accent: color(Color::Rgb(137, 180, 250), 111, Color::Cyan),
            muted: color(Color::Rgb(147, 153, 178), 103, Color::Gray),
            error: color(Color::Rgb(243, 139, 168), 211, Color::Red),
            warning: color(Color::Rgb(249, 226, 175), 223, Color::Yellow),
            focus,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_decides_the_colors() {
        let with = |pairs: &'static [(&str, &str)]| {
            Depth::detect(move |name| {
                let found = pairs.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert_eq!(with(&[("TERM", "linux")]), Depth::Basic);
        assert_eq!(with(&[("TERM", "xterm-256color")]), Depth::Indexed);
        assert_eq!(with(&[("COLORTERM", "truecolor")]), Depth::Full);
        assert_eq!(
            with(&[("COLORTERM", "truecolor"), ("NO_COLOR", "1")]),
            Depth::None
        );
    }
}
