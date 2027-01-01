//! Typing in languages with more characters than keys.

use std::fmt::Write as _;

use super::theme::write_defaults;
use crate::{
    config::{
        desktop::DesktopEnvironment,
        system::{DistroName, InputFramework, InputMethod},
        text::CatalogId,
    },
    exec::{
        Failure,
        target::{chroot::Chroot, environment},
    },
    resolve::Resolved,
};

/// What Plasma starts to type with on Wayland.
const FCITX_LAUNCHER: &str = "/usr/share/applications/org.fcitx.Fcitx5.desktop";

fn input_method(resolved: &Resolved) -> Option<&InputMethod> {
    resolved.config.locale.as_ref()?.input_method.as_ref()
}

fn layout(resolved: &Resolved) -> &str {
    let locale = resolved.config.locale.as_ref();
    let layouts = locale.and_then(|locale| locale.keyboard_layouts.as_ref());
    layouts
        .and_then(|layouts| layouts.first())
        .map_or("us", String::as_str)
}

/// Returns the program that window managers start to type with.
pub(super) fn program(resolved: &Resolved) -> Option<&'static str> {
    Some(match input_method(resolved)?.framework? {
        InputFramework::Fcitx5 => "fcitx5 -d",
        InputFramework::Ibus => "ibus-daemon --daemonize --replace --xim",
    })
}

/// Turns on the framework and its engines for every user.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    let Some(input_method) = input_method(resolved) else {
        return Ok(());
    };
    // Validation asks for one.
    let Some(framework) = input_method.framework else {
        return Ok(());
    };
    let desktop = resolved.config.desktop.as_ref();
    let environments = desktop
        .and_then(|desktop| desktop.environments.as_deref())
        .unwrap_or_default();
    // Plasma and GNOME talk to the framework themselves on Wayland. GTK's own way is worse there.
    let has_own_way = environments.iter().all(|environment| {
        matches!(
            environment,
            DesktopEnvironment::Kde | DesktopEnvironment::Gnome
        )
    });
    let name = match framework {
        InputFramework::Fcitx5 => "fcitx",
        InputFramework::Ibus => "ibus",
    };
    let modifiers = format!("@im={name}");
    let mut variables = vec![("XMODIFIERS", modifiers.as_str()), ("QT_IM_MODULE", name)];
    if !has_own_way {
        variables.push(("GTK_IM_MODULE", name));
    }
    environment::set(chroot, resolved.init, "input", &variables)?;
    let engines = input_method.engines.iter().flatten().map(CatalogId::as_str);
    let engines: Vec<_> = engines.collect();
    match framework {
        InputFramework::Fcitx5 => {
            let profile = fcitx_profile(layout(resolved), &engines);
            chroot.write("/etc/xdg/fcitx5/profile", "0644", profile)?;
            if environments.contains(&DesktopEnvironment::Kde) {
                let settings =
                    format!("# Written by tuxsculpt.\n[Wayland]\nInputMethod={FCITX_LAUNCHER}\n");
                chroot.write("/etc/xdg/kwinrc", "0644", settings)?;
            }
            Ok(())
        }
        InputFramework::Ibus => {
            let engines: Vec<_> = engines.into_iter().map(ibus_engine).collect();
            let settings = ibus_settings(layout(resolved), &engines);
            write_defaults(
                chroot,
                "/etc/dconf/db/local.d/20-tuxsculpt-input",
                &settings,
            )?;
            let needs_start = environments
                .iter()
                .any(|environment| *environment != DesktopEnvironment::Gnome);
            if !needs_start || resolved.target.distro == DistroName::Fedora {
                return Ok(());
            }
            let start = "[Desktop Entry]\nType=Application\nName=IBus\nExec=ibus-daemon --daemonize --replace --xim\nNotShowIn=GNOME;\nNoDisplay=true\n";
            chroot.write("/etc/xdg/autostart/tuxsculpt-ibus.desktop", "0644", start)
        }
    }
}

/// Returns the input methods that Ctrl+Space goes through. The plain keyboard is first.
fn fcitx_profile(layout: &str, engines: &[&str]) -> String {
    let keyboard = format!("keyboard-{layout}");
    let items: Vec<_> = [keyboard.as_str()]
        .into_iter()
        .chain(engines.iter().copied())
        .collect();
    let preferred = items.get(1).copied().unwrap_or(&keyboard);
    let mut text =
        format!("[Groups/0]\nName=Default\nDefault Layout={layout}\nDefaultIM={preferred}\n");
    for (index, item) in items.iter().enumerate() {
        let _ = write!(text, "\n[Groups/0/Items/{index}]\nName={item}\nLayout=\n");
    }
    text + "\n[GroupOrder]\n0=Default\n"
}

/// Returns the name that `IBus` has for an engine.
fn ibus_engine(engine: &str) -> &str {
    match engine {
        "mozc" => "mozc-jp",
        "pinyin" => "libpinyin",
        other => other,
    }
}

/// Returns the defaults for GNOME, which has its own list, and for other desktops.
fn ibus_settings(layout: &str, engines: &[&str]) -> String {
    let mut sources = String::new();
    for engine in engines {
        // Writing to a string can't fail.
        let _ = write!(sources, ", ('ibus', '{engine}')");
    }
    let list: Vec<_> = engines.iter().map(|engine| format!("'{engine}'")).collect();
    let list = list.join(", ");
    format!(
        "# Written by tuxsculpt. These are defaults, so every user can change them.\n\
         [org/gnome/desktop/input-sources]\nsources=[('xkb', '{layout}'){sources}]\n\n\
         [desktop/ibus/general]\npreload-engines=[{list}]\nengines-order=[{list}]\n"
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn run(framework: &str, engine: &str, environment: &str) -> Recorder {
        let runner = Recorder::default();
        let changes: Value = json!({
            "locale": { "keyboard_layouts": ["pt"], "input_method": { "framework": framework, "engines": [engine] } },
            "desktop": { "environments": [environment] },
        });
        configure(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
        runner
    }

    #[test]
    fn fcitx_has_the_keyboard_and_the_engines() {
        let runner = run("fcitx5", "mozc", "kde");
        let profile = runner.find("/etc/xdg/fcitx5/profile");
        assert!(profile.has_input("DefaultIM=mozc\n"));
        assert!(profile.has_input("[Groups/0/Items/0]\nName=keyboard-pt\n"));
        assert!(profile.has_input("[Groups/0/Items/1]\nName=mozc\n"));
        assert!(
            runner
                .find("/etc/xdg/kwinrc")
                .has_input("InputMethod=/usr/share/applications/")
        );
        assert!(!runner.find("profile.d").has_input("GTK_IM_MODULE"));
        assert!(
            run("fcitx5", "mozc", "sway")
                .find("profile.d")
                .has_input("GTK_IM_MODULE='fcitx'")
        );
    }

    #[test]
    fn ibus_is_ready_in_gnome_and_started_elsewhere() {
        let gnome = run("ibus", "mozc", "gnome");
        let settings = gnome.find("20-tuxsculpt-input");
        assert!(settings.has_input("sources=[('xkb', 'pt'), ('ibus', 'mozc-jp')]\n"));
        assert!(!gnome.lines().iter().any(|line| line.contains("autostart")));
        run("ibus", "pinyin", "xfce").find("/etc/xdg/autostart/tuxsculpt-ibus.desktop");
    }
}
