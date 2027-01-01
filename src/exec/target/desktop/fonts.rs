//! How text is drawn, and the font of terminals and editors.

use std::fmt::Write as _;

use super::theme;
use crate::{
    catalog::{Catalog, FONTS},
    config::desktop::{DesktopEnvironment, FontHinting, FontRendering, Fonts, SubpixelOrder},
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

/// After the distro's defaults, which are numbered 10, and before `50-user.conf`, so that each user's
/// own settings still win. `/etc/fonts/local.conf` is read after those and would replace them.
const RENDERING: &str = "/etc/fonts/conf.d/20-tuxsculpt-rendering.conf";
/// Read after the user's own settings, which win, and before the distro's choice of fonts.
const DEFAULT_FONT: &str = "/etc/fonts/conf.d/52-tuxsculpt-monospace.conf";
/// GNOME, Cinnamon and Budgie don't ask fontconfig.
const GNOME: &str = "/etc/dconf/db/local.d/20-tuxsculpt-fonts";
/// Plasma doesn't either. The user's own file wins.
const PLASMA: &str = "/etc/xdg/kdeglobals";

/// Sets up fonts for every user.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
    fonts: &Fonts,
) -> Result<(), Failure> {
    if let Some(rendering) = &fonts.rendering {
        configure_rendering(chroot, rendering)?;
    }
    let chosen = fonts.monospace.as_ref().and_then(|id| {
        let entry = Catalog::get().entry(&format!("{FONTS}.{}", id.as_str()))?;
        entry.monospace.as_deref()
    });
    chosen.map_or(Ok(()), |font| configure_monospace(chroot, resolved, font))
}

/// Makes `font` the one that apps get when they ask for a monospaced font.
fn configure_monospace(chroot: Chroot, resolved: &Resolved, font: &str) -> Result<(), Failure> {
    // An alias alone loses to any font that covers the user's language better. The first part is as
    // strong as the app's own choice, and doesn't match when the user's settings name another font.
    let settings = format!(
        "  <match>\n    \
             <test name=\"family\" qual=\"first\"><string>monospace</string></test>\n    \
             <edit name=\"family\" mode=\"prepend\" binding=\"same\"><string>{font}</string></edit>\n  \
           </match>\n  \
           <alias>\n    <family>monospace</family>\n    <prefer><family>{font}</family></prefer>\n  </alias>\n"
    );
    chroot.write(DEFAULT_FONT, "0644", fontconfig(&settings))?;
    let desktop = resolved.config.desktop.as_ref();
    let environments = desktop.and_then(|desktop| desktop.environments.as_deref());
    if environments.is_some_and(|all| all.contains(&DesktopEnvironment::Kde)) {
        // The size and style are Plasma's own defaults. Plasma 5 and 6 both read this format.
        let settings = format!("[General]\nfixed={font},10,-1,5,50,0,0,0,0,0\n");
        chroot.write(PLASMA, "0644", settings)?;
    }
    if resolved.has_font_in_dconf() {
        let settings = format!(
            "# Written by tuxsculpt. It's a default, so every user can change it.\n\
             [org/gnome/desktop/interface]\nmonospace-font-name='{font} 11'\n"
        );
        theme::write_defaults(chroot, GNOME, &settings)?;
    }
    Ok(())
}

/// Returns a file of settings for fontconfig.
fn fontconfig(settings: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n\
         <!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n\
         <!-- Written by tuxsculpt. -->\n\
         <fontconfig>\n{settings}</fontconfig>\n"
    )
}

/// Sets how text is drawn, for every app that uses fontconfig.
fn configure_rendering(chroot: Chroot, rendering: &FontRendering) -> Result<(), Failure> {
    let hinting = rendering.hinting.map(|hinting| match hinting {
        FontHinting::None => "hintnone",
        FontHinting::Slight => "hintslight",
        FontHinting::Medium => "hintmedium",
        FontHinting::Full => "hintfull",
    });
    let subpixel = rendering.subpixel.map(|order| match order {
        SubpixelOrder::None => "none",
        SubpixelOrder::Rgb => "rgb",
        SubpixelOrder::Bgr => "bgr",
        SubpixelOrder::Vrgb => "vrgb",
        SubpixelOrder::Vbgr => "vbgr",
    });
    let options = [
        (
            "antialias",
            "bool",
            rendering
                .antialiasing
                .map(|on| if on { "true" } else { "false" }),
        ),
        ("hintstyle", "const", hinting),
        ("rgba", "const", subpixel),
    ];
    let mut edits = String::new();
    for (name, kind, value) in options {
        let Some(value) = value else {
            continue;
        };
        let _ = writeln!(
            edits,
            "    <edit name=\"{name}\" mode=\"assign\"><{kind}>{value}</{kind}></edit>"
        );
    }
    let settings = fontconfig(&format!("  <match target=\"font\">\n{edits}  </match>\n"));
    chroot.write(RENDERING, "0644", settings)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn configured(changes: &serde_json::Value) -> Recorder {
        let runner = Recorder::default();
        let resolved = resolved(changes);
        let fonts = resolved.config.fonts.as_ref().unwrap();
        configure(Chroot { runner: &runner }, &resolved, fonts).unwrap();
        runner
    }

    #[test]
    fn only_chosen_font_settings_are_written() {
        let runner = Recorder::default();
        let rendering =
            serde_json::from_value(json!({ "hinting": "slight", "antialiasing": true })).unwrap();
        configure_rendering(Chroot { runner: &runner }, &rendering).unwrap();
        let settings = runner.find(RENDERING);
        assert!(settings.has_input("<const>hintslight</const>"));
        assert!(settings.has_input("<bool>true</bool>"));
        assert!(!settings.has_input("rgba"));
    }

    #[test]
    fn the_chosen_font_is_used_wherever_a_desktop_looks_for_it() {
        let fonts = json!({ "monospace": "fira-code-nerd" });
        let runner = configured(&json!({ "fonts": fonts }));
        assert_eq!(runner.lines().len(), 1);
        let settings = runner.find(DEFAULT_FONT);
        assert!(settings.has_input("<prefer><family>FiraCode Nerd Font</family></prefer>"));
        // Fontconfig would use another font for some languages without this.
        assert!(settings.has_input("binding=\"same\"><string>FiraCode Nerd Font</string>"));

        let runner = configured(&json!({
            "fonts": fonts,
            "desktop": { "environments": ["kde", "gnome"] },
        }));
        assert!(
            runner
                .find(PLASMA)
                .has_input("fixed=FiraCode Nerd Font,10,")
        );
        assert!(
            runner
                .find(GNOME)
                .has_input("monospace-font-name='FiraCode Nerd Font 11'")
        );
        runner.find("dconf update");

        let budgie = json!({ "fonts": fonts, "desktop": { "environments": ["budgie"] } });
        configured(&budgie).find(GNOME);
    }

    #[test]
    fn only_installing_fonts_changes_no_settings() {
        let runner = configured(&json!({ "fonts": { "families": ["fira-code"] } }));
        assert_eq!(runner.lines(), [""; 0]);
    }
}
