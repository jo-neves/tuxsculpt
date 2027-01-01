//! Applies one theme to the desktop, terminals, the editor and the wallpaper.

use super::palette::Palette;
use crate::{
    config::{
        desktop::{DesktopEnvironment, Theme},
        system::DistroName,
    },
    exec::{
        Failure, succeeded,
        target::{
            chroot::Chroot,
            system::ENVIRONMENT,
            users::home::{self, Home},
        },
    },
    plan::is_named,
    resolve::Resolved,
};
use std::{collections::BTreeSet, fmt::Write as _};

pub(in crate::exec::target) const WALLPAPER: &str = "/usr/share/backgrounds/tuxsculpt.svg";
/// The folder with the sources of the system's dconf settings.
pub(in crate::exec) const DCONF_FOLDER: &str = "/etc/dconf/db/";
const QT_THEME_VARIABLE: &str = "QT_QPA_PLATFORMTHEME=";
const QT_THEME: &str = "QT_QPA_PLATFORMTHEME=qt6ct";

/// Sets up the monitors in Plasma once, at the first start.
pub(super) const MONITORS_START: &str = ".config/autostart/tuxsculpt-monitors.desktop";
/// Start Plasma's theme once, and then remove themselves.
const KDE_START: &str = ".config/autostart/tuxsculpt-theme.desktop";
const KDE_SCRIPT: &str = ".local/share/tuxsculpt-theme.sh";

const WALLPAPER_IMAGE: &str = include_str!("../../../../assets/theme/wallpaper.svg");
const GTK_COLORS: &str = include_str!("../../../../assets/theme/gtk.css");
const GTK_SETTINGS: &str = include_str!("../../../../assets/theme/gtk-settings.ini");
const DCONF: &str = include_str!("../../../../assets/theme/dconf.ini");
const XFCE: &str = include_str!("../../../../assets/theme/xsettings.xml");
const KDE: &str = include_str!("../../../../assets/theme/kde.colors");
const KONSOLE: &str = include_str!("../../../../assets/theme/konsole.colorscheme");
const QT: &str = include_str!("../../../../assets/theme/qt6ct.conf");
const FOOT_SETTINGS: &str = ".config/foot/foot.ini";
const FOOT: &str = include_str!("../../../../assets/theme/foot.ini");
const QT_COLORS: &str = include_str!("../../../../assets/theme/qt6ct-colors.conf");

/// Debian 12's Alacritty only reads YAML.
const ALACRITTY_YAML: &str = include_str!("../../../../assets/theme/alacritty.yml");
/// The section of foot's settings with the colors, and its name before foot 1.26. Later versions
/// refuse the old name.
const FOOT_COLORS: (&str, &str) = ("[colors-dark]", "[colors]");

/// Apps that read their colors from a file in the home folder, by package name.
const APPS: [(&str, &str, &str); 6] = [
    (
        "alacritty",
        ".config/alacritty/alacritty.toml",
        include_str!("../../../../assets/theme/alacritty.toml"),
    ),
    ("foot", FOOT_SETTINGS, FOOT),
    (
        "ghostty",
        ".config/ghostty/config",
        include_str!("../../../../assets/theme/ghostty.conf"),
    ),
    (
        "kitty",
        ".config/kitty/kitty.conf",
        include_str!("../../../../assets/theme/kitty.conf"),
    ),
    (
        "wezterm",
        ".config/wezterm/wezterm.lua",
        include_str!("../../../../assets/theme/wezterm.lua"),
    ),
    (
        // Outside ~/.config/nvim, which may hold a Neovim distribution or the user's own files.
        "neovim",
        ".local/share/nvim/site/plugin/tuxsculpt.lua",
        include_str!("../../../../assets/theme/neovim.lua"),
    ),
];

/// A theme that's made of a distro's own packages, instead of from a palette.
struct Look {
    gtk: &'static str,
    icons: &'static str,
    /// Cinnamon's panel and menus.
    cinnamon: Option<&'static str>,
    /// Whether it needs a wallpaper. Ubuntu's comes with its settings.
    has_wallpaper: bool,
}

impl Look {
    fn of(theme: Option<Theme>) -> Option<Self> {
        match theme? {
            Theme::MintY => Some(Self {
                gtk: "Mint-Y-Aqua",
                icons: "Mint-Y-Aqua",
                cinnamon: Some("Mint-Y-Dark-Aqua"),
                has_wallpaper: true,
            }),
            Theme::Yaru => Some(Self {
                gtk: "Yaru",
                icons: "Yaru",
                cinnamon: None,
                has_wallpaper: false,
            }),
            Theme::Catppuccin
            | Theme::Nord
            | Theme::Dracula
            | Theme::Gruvbox
            | Theme::TokyoNight
            | Theme::RosePine => None,
        }
    }

    /// Returns the defaults of the desktops that keep their settings in dconf.
    fn dconf(&self) -> String {
        let Self { gtk, icons, .. } = self;
        let mut text =
            "# Written by tuxsculpt. These are defaults, so every user can change them.\n"
                .to_owned();
        for desktop in ["gnome", "cinnamon", "mate"] {
            let _ = write!(
                text,
                "\n[org/{desktop}/desktop/interface]\ngtk-theme='{gtk}'\nicon-theme='{icons}'\n"
            );
        }
        if let Some(theme) = self.cinnamon {
            let _ = write!(text, "\n[org/cinnamon/theme]\nname='{theme}'\n");
        }
        if self.has_wallpaper {
            for desktop in ["gnome", "cinnamon"] {
                let _ = write!(
                    text,
                    "\n[org/{desktop}/desktop/background]\npicture-uri='file://{WALLPAPER}'\n"
                );
                if desktop == "gnome" {
                    // GNOME has another one for its dark style.
                    let _ = writeln!(text, "picture-uri-dark='file://{WALLPAPER}'");
                }
            }
            let _ = write!(
                text,
                "\n[org/mate/desktop/background]\npicture-filename='{WALLPAPER}'\n"
            );
        }
        text
    }

    /// Returns the settings of Linux Mint's sign-in screen.
    fn greeter(&self) -> String {
        let Self { gtk, icons, .. } = self;
        let mut text = format!(
            "# Written by tuxsculpt.\n[Greeter]\ntheme-name={gtk}\nicon-theme-name={icons}\n"
        );
        if self.has_wallpaper {
            let _ = writeln!(text, "background={WALLPAPER}");
        }
        text
    }

    /// Makes it the default of every user. Apps with colors of their own keep them.
    fn apply(&self, chroot: Chroot, installed: &BTreeSet<&str>) -> Result<(), Failure> {
        if self.has_wallpaper {
            let image = Palette::of(None).fill_in(WALLPAPER_IMAGE, &[]);
            chroot.write(WALLPAPER, "0644", image)?;
        }
        if installed.contains("slick-greeter") {
            chroot.write("/etc/lightdm/slick-greeter.conf", "0644", self.greeter())?;
        }
        system_defaults(chroot, &self.dconf())
    }
}

/// Returns whether the chosen theme puts an image at [`WALLPAPER`].
pub(in crate::exec::target) fn has_wallpaper(resolved: &Resolved) -> bool {
    let themes = resolved.config.themes.as_ref();
    themes.is_some_and(|themes| Look::of(themes.theme).is_none_or(|look| look.has_wallpaper))
}

/// Applies the theme for every user. `installed` has the names of the installed packages.
pub(in crate::exec) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
    installed: &BTreeSet<&str>,
) -> Result<(), Failure> {
    let themes = resolved.config.themes.as_ref();
    if let Some(look) = Look::of(themes.and_then(|themes| themes.theme)) {
        return look.apply(chroot, installed);
    }
    let palette = Palette::of(themes);
    let is_dark = palette.is_dark();
    let (scheme, kind) = if is_dark {
        ("prefer-dark", "dark")
    } else {
        ("default", "light")
    };
    let gtk = gtk_theme(resolved.target.distro, is_dark);
    let fill_in = |template: &str, home: &str| {
        let values = [
            ("gtk", gtk),
            ("scheme", scheme),
            ("background_kind", kind),
            ("dark", if is_dark { "true" } else { "false" }),
            ("wallpaper", WALLPAPER),
            ("home", home),
        ];
        palette.fill_in(template, &values)
    };
    let desktop = resolved.config.desktop.as_ref();
    let environments = desktop
        .and_then(|desktop| desktop.environments.as_deref())
        .unwrap_or_default();
    let has = |environment| environments.contains(&environment);
    // Alpine doesn't package qt6ct.
    let has_qt_theme = resolved.target.distro != DistroName::Alpine;

    if !environments.is_empty() {
        chroot.write(WALLPAPER, "0644", fill_in(WALLPAPER_IMAGE, ""))?;
        system_defaults(chroot, &fill_in(DCONF, ""))?;
        // KDE and LXQt set the colors of Qt apps themselves.
        if has_qt_theme && !has(DesktopEnvironment::Kde) && !has(DesktopEnvironment::Lxqt) {
            let current = chroot.run("cat", ["--", ENVIRONMENT])?;
            chroot.write(ENVIRONMENT, "0644", with_qt_theme(&current))?;
        }
    }
    let has_app = |name: &str| installed.iter().any(|package| is_named(package, name));
    for home in home::homes(chroot, resolved) {
        let folder = home.path();
        let write = |path: &str, template: &str| home.write(path, fill_in(template, &folder));
        for (package, path, template) in APPS {
            if has_app(package) {
                write(path, template)?;
            }
        }
        if has_app("foot") && !succeeded(home.run("foot", &["--check-config"]))? {
            let (new, old) = FOOT_COLORS;
            write(FOOT_SETTINGS, &FOOT.replace(new, old))?;
        }
        if has_app("alacritty") && has_old_alacritty(resolved) {
            write(".config/alacritty/alacritty.yml", ALACRITTY_YAML)?;
        }
        if environments.is_empty() {
            continue;
        }
        for version in ["3.0", "4.0"] {
            write(&format!(".config/gtk-{version}/gtk.css"), GTK_COLORS)?;
            write(&format!(".config/gtk-{version}/settings.ini"), GTK_SETTINGS)?;
        }
        if has_qt_theme {
            write(".config/qt6ct/qt6ct.conf", QT)?;
            write(".config/qt6ct/colors/tuxsculpt.conf", QT_COLORS)?;
        }
        if has(DesktopEnvironment::Xfce) {
            let folder = ".config/xfce4/xfconf/xfce-perchannel-xml";
            write(&format!("{folder}/xsettings.xml"), XFCE)?;
        }
        if has(DesktopEnvironment::Kde) {
            kde(home, &fill_in(KDE, &folder), &fill_in(KONSOLE, &folder))?;
        }
    }
    Ok(())
}

/// Returns whether the distro's Alacritty is older than 0.13, the first version that reads TOML.
fn has_old_alacritty(resolved: &Resolved) -> bool {
    resolved.target.distro == DistroName::Debian
        && matches!(resolved.target.release.as_str(), "11" | "12")
}

/// Returns the GTK 3 theme that looks like GTK 4 apps. Debian and Gentoo don't package adw-gtk3, so
/// they get GTK's own theme.
fn gtk_theme(distro: DistroName, is_dark: bool) -> &'static str {
    match (distro.uses_apt() || distro == DistroName::Gentoo, is_dark) {
        (true, true) => "Adwaita-dark",
        (true, false) => "Adwaita",
        (false, true) => "adw-gtk3-dark",
        (false, false) => "adw-gtk3",
    }
}

/// Returns the environment file with Qt apps taking their colors from qt6ct. Other lines stay,
/// because packages and the user may set variables there too.
fn with_qt_theme(environment: &str) -> String {
    let others = environment
        .lines()
        .filter(|line| !line.trim_start().starts_with(QT_THEME_VARIABLE));
    joined(others.chain([QT_THEME]))
}

fn joined<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines.fold(String::new(), |mut text, line| {
        text.push_str(line);
        text.push('\n');
        text
    })
}

/// Sets the defaults of GNOME, and of desktops that keep their settings in the same place.
fn system_defaults(chroot: Chroot, settings: &str) -> Result<(), Failure> {
    write_defaults(chroot, "/etc/dconf/db/local.d/10-tuxsculpt", settings)
}

/// Writes one file of the system's dconf settings, and uses it.
pub(in crate::exec::target) fn write_defaults(
    chroot: Chroot,
    path: &str,
    settings: &str,
) -> Result<(), Failure> {
    let profile = "user-db:user\nsystem-db:local\n";
    chroot.write("/etc/dconf/profile/user", "0644", profile)?;
    chroot.write(path, "0644", settings)?;
    chroot.run("dconf", ["update"]).map(|_| ())
}

/// Writes Plasma's colors, and applies them and the wallpaper at the first start.
fn kde(home: Home, colors: &str, terminal_colors: &str) -> Result<(), Failure> {
    /// Where Plasma keeps the wallpaper of each desktop.
    const PLASMA_DESKTOPS: &str = ".config/plasma-org.kde.plasma.desktop-appletsrc";
    const PROFILE: &str =
        "[Appearance]\nColorScheme=Tuxsculpt\n\n[General]\nName=Tuxsculpt\nParent=FALLBACK/\n";
    home.write(".local/share/color-schemes/Tuxsculpt.colors", colors)?;
    home.write(
        ".local/share/konsole/Tuxsculpt.colorscheme",
        terminal_colors,
    )?;
    home.write(".local/share/konsole/Tuxsculpt.profile", PROFILE)?;
    let default = "[Desktop Entry]\nDefaultProfile=Tuxsculpt.profile\n";
    home.write(".config/konsolerc", default)?;
    // Plasma can only change its wallpaper while it runs, so this does it once, at the first start.
    // The colors have to be set the same way: Plasma forgets them if they're only in its file.
    let folder = home.path();
    let script = format!(
        "# Written by tuxsculpt. Applies the theme once, then removes itself.\n\
         # Setting the wallpaper also succeeds when Plasma has no desktop yet. Once Plasma saved it,\n\
         # its panel is there too, and doesn't miss the colors.\n\
         for delay in 1 2 4 8 16; do\n\
         \x20   plasma-apply-wallpaperimage {WALLPAPER}\n\
         \x20   sleep \"$delay\"\n\
         \x20   if grep -qs {WALLPAPER} {folder}/{PLASMA_DESKTOPS}; then\n\
         \x20       # Plasma ignores the one it has, also when its colors changed.\n\
         \x20       plasma-apply-colorscheme BreezeLight\n\
         \x20       plasma-apply-colorscheme Tuxsculpt && rm -- {folder}/{KDE_START} {folder}/{KDE_SCRIPT}\n\
         \x20       exit\n\
         \x20   fi\n\
         done\n"
    );
    home.replace(KDE_SCRIPT, script)?;
    let start = format!(
        "[Desktop Entry]\nType=Application\nName=Apply the theme\nOnlyShowIn=KDE;\n\
         Exec=sh {folder}/{KDE_SCRIPT}\n"
    );
    home.replace(KDE_START, start)
}

/// Returns whether a file is meant to be gone after the first start.
pub(in crate::exec) fn removes_itself(path: &str) -> bool {
    [KDE_START, KDE_SCRIPT, MONITORS_START]
        .iter()
        .any(|file| path.ends_with(&format!("/{file}")))
}

/// Takes the Qt theme out of the environment file, which was there before and has other lines too.
pub(in crate::exec) fn remove_qt_theme(chroot: Chroot) -> Result<(), Failure> {
    let current = chroot.run("cat", ["--", ENVIRONMENT])?;
    if !current.lines().any(|line| line == QT_THEME) {
        return Ok(());
    }
    let others = current.lines().filter(|line| *line != QT_THEME);
    chroot.write(ENVIRONMENT, "0644", joined(others))
}

/// Compiles the system's dconf settings again, after their sources changed.
pub(in crate::exec) fn update_dconf(chroot: Chroot) -> Result<(), Failure> {
    // It can be gone together with the desktop.
    if !succeeded(chroot.run("test", ["-x", "/usr/bin/dconf"]))? {
        return Ok(());
    }
    chroot.run("dconf", ["update"]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::target::desktop::palette::tests::every_theme;
    use crate::exec::testing::{Recorder, resolved};

    fn run(changes: &Value, installed: &[&str]) -> Recorder {
        let runner = Recorder::default();
        let installed = installed.iter().copied().collect();
        configure(Chroot { runner: &runner }, &resolved(changes), &installed).unwrap();
        runner
    }

    #[test]
    fn every_theme_fills_in_every_file() {
        let packages = APPS.map(|(package, _, _)| package);
        for themes in every_theme() {
            let config = json!({
                "themes": themes,
                "desktop": { "environments": ["kde", "gnome", "xfce"] },
            });
            let runner = run(&config, &packages);
            for command in runner.commands.borrow().iter() {
                assert!(!command.has_input("{{"), "{themes:?}: {command}");
            }
        }
    }

    #[test]
    fn gentoo_s_names_and_themes_are_known() {
        let sway = json!({
            "distro": { "name": "gentoo" },
            "themes": { "theme": "nord" },
            "desktop": { "environments": ["sway"] },
        });
        let runner = run(&sway, &["app-editors/neovim", "x11-terms/kitty:0"]);
        runner.find(".local/share/nvim/site/plugin/tuxsculpt.lua");
        runner.find(".config/kitty/kitty.conf");
        assert!(
            runner
                .find("gtk-3.0/settings.ini")
                .has_input("Adwaita-dark")
        );
    }

    #[test]
    fn only_installed_apps_get_files() {
        let server = json!({ "themes": { "theme": "nord" } });
        let lines = run(&server, &["neovim"]).lines();
        assert!(
            lines
                .iter()
                .any(|line| line.ends_with("plugin/tuxsculpt.lua"))
        );
        for other in ["kitty", "gtk", "dconf", "kdeglobals", "backgrounds"] {
            assert!(!lines.concat().contains(other), "{other}");
        }
    }

    #[test]
    fn a_distro_s_own_look_only_sets_defaults() {
        let mint = json!({
            "distro": { "name": "ubuntu" },
            "themes": { "theme": "mint-y" },
            "desktop": { "environments": ["cinnamon"], "display_manager": "lightdm" },
        });
        let runner = run(&mint, &["kitty", "slick-greeter"]);
        let defaults = runner.find("local.d/10-tuxsculpt");
        assert!(defaults.has_input("[org/cinnamon/desktop/interface]\ngtk-theme='Mint-Y-Aqua'\n"));
        assert!(defaults.has_input("picture-uri-dark='file:///usr/share/backgrounds/"));
        assert!(defaults.has_input("[org/cinnamon/theme]\nname='Mint-Y-Dark-Aqua'\n"));
        assert!(!runner.find(WALLPAPER).has_input("{{"));
        let greeter = runner.find("/etc/lightdm/slick-greeter.conf");
        assert!(greeter.has_input("theme-name=Mint-Y-Aqua\n"));
        let lines = runner.lines().concat();
        for other in ["kitty", "gtk.css", "qt6ct", ENVIRONMENT] {
            assert!(!lines.contains(other), "{other}");
        }

        let ubuntu = json!({
            "distro": { "name": "ubuntu" },
            "themes": { "theme": "yaru" },
            "desktop": { "environments": ["gnome"] },
        });
        let runner = run(&ubuntu, &[]);
        assert!(runner.find("10-tuxsculpt").has_input("icon-theme='Yaru'\n"));
        let lines = runner.lines().concat();
        assert!(!lines.contains(WALLPAPER) && !lines.contains("slick-greeter"));
    }

    #[test]
    fn foot_gets_the_section_name_its_version_knows() {
        let nord = json!({ "themes": { "theme": "nord" } });
        let written = |runner: Recorder| {
            let installed = BTreeSet::from(["foot"]);
            configure(Chroot { runner: &runner }, &resolved(&nord), &installed).unwrap();
            let commands = runner.commands.borrow();
            let has = |section: &str| commands.iter().any(|command| command.has_input(section));
            (has("[colors-dark]\n"), has("[colors]\n"))
        };
        assert_eq!(written(Recorder::default()), (true, false));
        let old = Recorder::default().fail("foot --check-config");
        assert_eq!(written(old), (true, true));
        assert!(FOOT.contains(FOOT_COLORS.0));
    }

    #[test]
    fn debian_12_gets_alacritty_colors_as_yaml() {
        let has_yaml = |release: &str| {
            let config = json!({
                "distro": { "name": "debian", "release": release },
                "themes": { "theme": "nord" },
            });
            let lines = run(&config, &["alacritty"]).lines().concat();
            lines.contains("alacritty.yml")
        };
        assert!(has_yaml("12"));
        assert!(!has_yaml("13"));
    }

    #[test]
    fn light_themes_are_not_dark() {
        let latte = json!({
            "themes": { "theme": "catppuccin", "flavor": "latte" },
            "desktop": { "environments": ["gnome"] },
        });
        let runner = run(&latte, &[]);
        assert!(
            runner
                .find("gtk-3.0/settings.ini")
                .has_input("gtk-theme-name=adw-gtk3\n")
        );
        assert!(
            runner
                .find("local.d/10-tuxsculpt")
                .has_input("color-scheme='default'")
        );
    }

    #[test]
    fn debian_gets_gtk_s_own_theme() {
        let nord = json!({
            "distro": { "name": "debian" },
            "themes": { "theme": "nord" },
            "desktop": { "environments": ["gnome"] },
        });
        let settings = run(&nord, &[]).find("gtk-3.0/settings.ini");
        assert!(settings.has_input("gtk-theme-name=Adwaita-dark\n"));
    }

    #[test]
    fn alpine_does_not_name_a_qt_theme_it_does_not_have() {
        let nord = json!({
            "distro": { "name": "alpine" },
            "themes": { "theme": "nord" },
            "desktop": { "environments": ["sway"] },
        });
        let runner = run(&nord, &[]);
        let settings = runner.find("gtk-3.0/settings.ini");
        assert!(settings.has_input("gtk-theme-name=adw-gtk3-dark\n"));
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("qt6ct") && !lines.contains(ENVIRONMENT),
            "{lines}"
        );
    }

    #[test]
    fn plasma_applies_its_colors_itself() {
        let kde = json!({ "themes": { "theme": "nord" }, "desktop": { "environments": ["kde"] } });
        let runner = run(&kde, &[]);
        let start = runner.find("autostart/tuxsculpt-theme.desktop");
        assert!(start.has_input("Exec=sh /home/ana/.local/share/tuxsculpt-theme.sh\n"));
        let script = runner.find(".local/share/tuxsculpt-theme.sh");
        // The command succeeds before Plasma has a desktop, so only Plasma's own file shows it worked.
        assert!(script.has_input("grep -qs /usr/share/backgrounds/tuxsculpt.svg"));
        // A panel that's still starting misses the new colors.
        assert!(script.has_input(
            "        plasma-apply-colorscheme BreezeLight\n        plasma-apply-colorscheme Tuxsculpt && rm -- "
        ));
        assert!(!runner.lines().concat().contains("kdeglobals"));
    }

    #[test]
    fn kde_sets_the_colors_of_qt_apps_itself() {
        let with = |environment| {
            let config = json!({ "themes": { "theme": "nord" }, "desktop": { "environments": [environment] } });
            run(&config, &[])
                .lines()
                .concat()
                .contains("/etc/environment")
        };
        assert!(!with("kde"));
        assert!(with("hyprland"));
    }

    #[test]
    fn only_the_qt_theme_leaves_the_environment() {
        let runner = Recorder::default().answer("cat", "EDITOR=nvim\nQT_QPA_PLATFORMTHEME=qt6ct\n");
        remove_qt_theme(Chroot { runner: &runner }).unwrap();
        let written = runner.find("install -D");
        assert!(written.has_input("EDITOR=nvim\n") && !written.has_input("qt6ct"));
        let runner = Recorder::default().answer("cat", "QT_QPA_PLATFORMTHEME=gtk3\n");
        remove_qt_theme(Chroot { runner: &runner }).unwrap();
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn dconf_is_only_updated_when_it_is_there() {
        let runner = Recorder::default();
        update_dconf(Chroot { runner: &runner }).unwrap();
        runner.find("dconf update");
        let runner = Recorder::default().fail("test -x");
        update_dconf(Chroot { runner: &runner }).unwrap();
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn the_qt_theme_keeps_other_variables() {
        let current = "# Comment.\nEDITOR=nvim\nQT_QPA_PLATFORMTHEME=gtk3\n";
        let expected = "# Comment.\nEDITOR=nvim\nQT_QPA_PLATFORMTHEME=qt6ct\n";
        assert_eq!(with_qt_theme(current), expected);
        assert_eq!(with_qt_theme(expected), expected);
        assert_eq!(with_qt_theme(""), "QT_QPA_PLATFORMTHEME=qt6ct\n");
    }
}
