//! Desktop, shell, fonts, themes and dotfiles.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use super::text::{CatalogId, GitRef, GitUrl, ItemName, UserName};

/// Desktops and window managers.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Desktop {
    /// Desktops and window managers to install. Use an empty list for a server.
    pub environments: Option<Vec<DesktopEnvironment>>,
    /// Sign-in screen.
    pub display_manager: Option<DisplayManager>,
    /// File managers. The desktop's own when left out.
    pub file_managers: Option<Vec<FileManager>>,
}

/// A desktop or window manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopEnvironment {
    /// KDE Plasma.
    Kde,
    /// GNOME.
    Gnome,
    /// Xfce.
    Xfce,
    /// `LXQt`.
    Lxqt,
    /// Cinnamon.
    Cinnamon,
    /// MATE.
    Mate,
    /// Budgie.
    Budgie,
    /// COSMIC.
    Cosmic,
    /// Hyprland.
    Hyprland,
    /// Sway.
    Sway,
    /// niri.
    Niri,
    /// i3.
    I3,
    /// bspwm.
    Bspwm,
    /// river.
    River,
}

/// A sign-in screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayManager {
    /// Sign in from the text console.
    None,
    /// SDDM.
    Sddm,
    /// GDM.
    Gdm,
    /// `LightDM`.
    Lightdm,
    /// greetd.
    Greetd,
}

/// A file manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FileManager {
    /// Dolphin.
    Dolphin,
    /// GNOME Files.
    Nautilus,
    /// Nemo.
    Nemo,
    /// Thunar.
    Thunar,
    /// PCManFM-Qt.
    PcmanfmQt,
    /// Xplorer.
    Xplorer,
    /// Sigma File Manager.
    SigmaFileManager,
}

/// Built-in shell setup, for users with no dotfiles.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Shell {
    /// Ready-made terminal shell setup.
    pub profile: Option<ShellProfile>,
    /// Desktop bar or shell, for window managers.
    pub desktop_shell: Option<DesktopShell>,
}

/// A ready-made terminal shell setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ShellProfile {
    /// Bash with sensible defaults.
    Minimal,
    /// Zsh with Starship, fzf, zoxide, eza, bat, suggestions and highlighting.
    ModernZsh,
    /// Fish with the same tools.
    FishFriendly,
    /// Nushell with Starship.
    Nushell,
}

/// A desktop bar or shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopShell {
    /// None.
    None,
    /// Quickshell.
    Quickshell,
    /// Waybar.
    Waybar,
    /// eww.
    Eww,
}

/// Fonts.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fonts {
    /// Font families to install, such as `noto` or `jetbrains-mono`.
    pub families: Option<Vec<CatalogId>>,
    /// The font that terminals and editors use, unless they have a setting of their own. It's installed
    /// too, so it doesn't have to be in `families`.
    pub monospace: Option<CatalogId>,
    /// How text is drawn.
    pub rendering: Option<FontRendering>,
}

/// How text is drawn.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FontRendering {
    /// Smooth the edges of letters.
    pub antialiasing: Option<bool>,
    /// How strongly letters are fitted to the pixel grid.
    pub hinting: Option<FontHinting>,
    /// Order of colors inside each pixel.
    pub subpixel: Option<SubpixelOrder>,
}

/// How strongly letters are fitted to the pixel grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FontHinting {
    /// Not at all.
    None,
    /// Slightly.
    Slight,
    /// Moderately.
    Medium,
    /// Fully.
    Full,
}

/// Order of colors inside each pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SubpixelOrder {
    /// Don't use subpixels.
    None,
    /// Red, green, blue.
    Rgb,
    /// Blue, green, red.
    Bgr,
    /// Vertical red, green, blue.
    Vrgb,
    /// Vertical blue, green, red.
    Vbgr,
}

/// One theme for the desktop, terminal, prompt, bar, editor and wallpaper.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Themes {
    /// The theme.
    pub theme: Option<Theme>,
    /// Catppuccin flavor.
    pub flavor: Option<CatppuccinFlavor>,
}

/// A theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    /// Catppuccin.
    Catppuccin,
    /// Nord.
    Nord,
    /// Dracula.
    Dracula,
    /// Gruvbox.
    Gruvbox,
    /// Tokyo Night.
    TokyoNight,
    /// Rosé Pine.
    RosePine,
    /// Linux Mint's look, for Cinnamon, GNOME, MATE and Budgie.
    MintY,
    /// Ubuntu's look, for GNOME, Cinnamon, MATE and Budgie.
    Yaru,
}

/// A Catppuccin flavor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CatppuccinFlavor {
    /// Light.
    Latte,
    /// Dark, with low contrast.
    Frappe,
    /// Dark, with medium contrast.
    Macchiato,
    /// Darkest.
    Mocha,
}

/// Your own dotfiles, applied after the built-in shell setup.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dotfiles {
    /// Repository address.
    pub repo: Option<GitUrl>,
    /// Branch, tag or commit.
    #[serde(rename = "ref")]
    pub reference: Option<GitRef>,
    /// How the files are applied.
    pub method: Option<DotfilesMethod>,
    /// Folders to apply, for `stow`.
    pub packages: Option<Vec<ItemName>>,
    /// User who gets the dotfiles.
    pub user: Option<UserName>,
    /// Skip the built-in shell setup in `shell.profile`.
    pub replace_builtin: Option<bool>,
}

/// How dotfiles are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DotfilesMethod {
    /// Detect the method from the repository's layout. It may run scripts, so it needs
    /// `--allow-scripts`. A repository with both Stow package folders and dotfiles at the top
    /// needs a method set.
    Auto,
    /// GNU Stow.
    Stow,
    /// chezmoi. Runs the scripts in the repository, so it needs `--allow-scripts`.
    Chezmoi,
    /// yadm. Runs the scripts in the repository, so it needs `--allow-scripts`.
    Yadm,
    /// A bare Git repository.
    Bare,
    /// Copy the files.
    Copy,
    /// Run the repository's `install.sh`. Needs `--allow-scripts`.
    Script,
}
