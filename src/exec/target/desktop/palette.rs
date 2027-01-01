//! Colors of each theme, and the files made from them.

use std::{collections::BTreeMap, sync::LazyLock};

use serde::Deserialize;

use crate::config::desktop::{CatppuccinFlavor, Theme, Themes};

const PALETTES: &str = include_str!("../../../../assets/palettes.toml");
const DEFAULT: &str = "default";

/// The colors of a theme, by what they're for.
#[derive(Debug, Clone, Deserialize)]
pub(in crate::exec::target) struct Palette {
    dark: bool,
    #[serde(flatten)]
    colors: BTreeMap<String, String>,
}

impl Palette {
    /// Returns the colors of the chosen theme, or neutral ones.
    pub(in crate::exec::target) fn of(themes: Option<&Themes>) -> &'static Self {
        static ALL: LazyLock<BTreeMap<String, Palette>> =
            LazyLock::new(|| toml::from_str(PALETTES).expect("built-in palettes are valid"));
        let name = themes.map_or(DEFAULT, name);
        ALL.get(name).expect("every theme has a palette")
    }

    /// Returns whether the background is dark, so apps should use their dark style.
    pub(in crate::exec::target) fn is_dark(&self) -> bool {
        self.dark
    }

    /// Fills in a file from `assets/`. `{{accent}}` becomes `#89b4fa`, `{{accent:bare}}` becomes
    /// `89b4fa`, and `{{accent:rgb}}` becomes `137,180,250`. `values` holds everything else.
    pub(in crate::exec::target) fn fill_in(
        &self,
        template: &str,
        values: &[(&str, &str)],
    ) -> String {
        let mut text = template.to_owned();
        for (name, value) in values {
            text = text.replace(&format!("{{{{{name}}}}}"), value);
        }
        for (name, color) in &self.colors {
            let bare = color.trim_start_matches('#');
            text = text
                .replace(&format!("{{{{{name}}}}}"), color)
                .replace(&format!("{{{{{name}:bare}}}}"), bare)
                .replace(&format!("{{{{{name}:rgb}}}}"), &rgb(bare));
        }
        text
    }
}

/// Turns a color like `89b4fa` into `137,180,250`.
fn rgb(bare: &str) -> String {
    let number = u32::from_str_radix(bare, 16).expect("built-in colors are valid");
    let [_, red, green, blue] = number.to_be_bytes();
    format!("{red},{green},{blue}")
}

/// Returns the name of the chosen theme's palette in `assets/palettes.toml`.
fn name(themes: &Themes) -> &'static str {
    match themes.theme {
        // These come with their own files, so only bars and wallpapers use the palette.
        None | Some(Theme::MintY | Theme::Yaru) => DEFAULT,
        Some(Theme::Nord) => "nord",
        Some(Theme::Dracula) => "dracula",
        Some(Theme::Gruvbox) => "gruvbox",
        Some(Theme::TokyoNight) => "tokyo-night",
        Some(Theme::RosePine) => "rose-pine",
        Some(Theme::Catppuccin) => match themes.flavor {
            Some(CatppuccinFlavor::Latte) => "catppuccin-latte",
            Some(CatppuccinFlavor::Frappe) => "catppuccin-frappe",
            Some(CatppuccinFlavor::Macchiato) => "catppuccin-macchiato",
            Some(CatppuccinFlavor::Mocha) | None => "catppuccin-mocha",
        },
    }
}

#[cfg(test)]
pub(in crate::exec::target) mod tests {
    use serde_json::json;

    use super::*;

    /// Returns every theme that a config can choose.
    pub(in crate::exec::target) fn every_theme() -> Vec<Themes> {
        let flavors = ["latte", "frappe", "macchiato", "mocha"]
            .map(|flavor| json!({ "theme": "catppuccin", "flavor": flavor }));
        let others = ["nord", "dracula", "gruvbox", "tokyo-night", "rose-pine"]
            .map(|theme| json!({ "theme": theme }));
        flavors
            .into_iter()
            .chain(others)
            .map(|themes| serde_json::from_value(themes).unwrap())
            .collect()
    }

    /// Returns how easy two colors are to tell apart, from 1 to 21, as WCAG defines it.
    fn contrast(first: &str, second: &str) -> f64 {
        let light = |color: &str| {
            let number = u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap();
            let [_, channels @ ..] = number.to_be_bytes();
            let [red, green, blue] = channels.map(|channel| {
                let part = f64::from(channel) / 255.0;
                if part <= 0.04045 {
                    part / 12.92
                } else {
                    ((part + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * red + 0.7152 * green + 0.0722 * blue
        };
        let (first, second) = (light(first), light(second));
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn text_is_readable_in_every_theme() {
        for themes in every_theme().iter().map(Some).chain([None]) {
            let colors = &Palette::of(themes).colors;
            for background in ["background", "panel"] {
                let found = contrast(&colors["text"], &colors[background]);
                assert!(found >= 4.5, "{themes:?} on {background}: {found}");
            }
        }
    }

    #[test]
    fn colors_are_written_in_every_format() {
        let themes = serde_json::from_value(json!({ "theme": "catppuccin" })).unwrap();
        let text = Palette::of(Some(&themes)).fill_in(
            "{{blue}} {{blue:bare}} {{blue:rgb}} {{keyboard}}",
            &[("keyboard", "pt")],
        );
        assert_eq!(text, "#89b4fa 89b4fa 137,180,250 pt");
    }
}
