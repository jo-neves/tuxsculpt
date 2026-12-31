//! Desktops, sign-in screens, sound and fonts.

use std::fmt::Write as _;

use super::{
    chroot::Chroot,
    home,
    palette::Palette,
    shell::bar_command,
    theme::{WALLPAPER, has_wallpaper},
};
use crate::{
    config::{
        desktop::{DesktopEnvironment, DisplayManager, FontHinting, FontRendering, SubpixelOrder},
        hardware::AudioServer,
        system::{DistroName, Init},
    },
    exec::{Failure, succeeded},
    resolve::Resolved,
};

const HYPRLAND: &str = include_str!("../../../assets/desktop/hyprland.lua");
const HYPRLAND_DEFAULT: &str = "/usr/share/hypr/hyprland.lua";
const SWAY: &str = include_str!("../../../assets/desktop/sway.conf");
const NIRI_DEFAULT: &str = "/usr/share/doc/niri/default-config.kdl";
const BSPWM_DEFAULTS: &str = "/usr/share/doc/bspwm/examples";
/// After the distro's defaults, which are numbered 10, and before `50-user.conf`, so that each user's
/// own settings still win. `/etc/fonts/local.conf` is read after those and would replace them.
const FONT_SETTINGS: &str = "/etc/fonts/conf.d/20-tuxsculpt-rendering.conf";

/// What `PipeWire` starts itself when systemd doesn't: the program that connects devices, and the one
/// for `PulseAudio`'s apps.
const PIPEWIRE_PROGRAMS: &str = "# Written by tuxsculpt.\ncontext.exec = [\n    { path = \"/usr/bin/wireplumber\" args = \"\" }\n    { path = \"/usr/bin/pipewire\" args = \"-c pipewire-pulse.conf\" }\n]\n";
/// What starts sound for each user with systemd.
const PIPEWIRE_UNITS: [&str; 3] = [
    "pipewire.socket",
    "pipewire-pulse.socket",
    "wireplumber.service",
];
/// Starts sound on desktops that read `/etc/xdg/autostart`.
const SOUND_START: &str =
    "[Desktop Entry]\nType=Application\nName=Sound\nExec=pipewire\nNoDisplay=true\n";

/// Sets up the sign-in screen, and the window managers that can't be used without a config.
pub(in crate::exec) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let Some(desktop) = &resolved.config.desktop else {
        return Ok(());
    };
    if desktop.display_manager == Some(DisplayManager::Greetd) {
        configure_greetd(chroot, resolved.target.distro)?;
    }
    if let Some(screen) = desktop.display_manager.and_then(program)
        && resolved.target.distro == DistroName::Gentoo
        && resolved.init == Init::Openrc
    {
        // 1 service starts every sign-in screen there. `CHECKVT` is the console that has to be free.
        let settings = format!("# Written by tuxsculpt.\nCHECKVT=7\nDISPLAYMANAGER=\"{screen}\"\n");
        chroot.write("/etc/conf.d/display-manager", "0644", settings)?;
    }
    let has_kde = desktop
        .environments
        .as_ref()
        .is_some_and(|environments| environments.contains(&DesktopEnvironment::Kde));
    if desktop.display_manager == Some(DisplayManager::Sddm) && has_kde {
        // Otherwise it looks nothing like the desktop, although Plasma comes with a matching one.
        let settings = "# Written by tuxsculpt.\n[Theme]\nCurrent=breeze\n";
        chroot.write("/etc/sddm.conf.d/10-tuxsculpt.conf", "0644", settings)?;
    }
    if desktop.display_manager == Some(DisplayManager::Gdm) {
        let environments = desktop.environments.as_deref().unwrap_or_default();
        choose_session(chroot, resolved, environments)?;
    }
    for environment in desktop.environments.iter().flatten() {
        match environment {
            DesktopEnvironment::Hyprland => hyprland(chroot, resolved)?,
            DesktopEnvironment::Sway => sway(chroot, resolved)?,
            DesktopEnvironment::Niri => niri(chroot, resolved)?,
            DesktopEnvironment::River => river(chroot, resolved)?,
            DesktopEnvironment::Bspwm => bspwm(chroot, resolved)?,
            // These work without a config.
            DesktopEnvironment::Kde
            | DesktopEnvironment::Gnome
            | DesktopEnvironment::Xfce
            | DesktopEnvironment::Lxqt
            | DesktopEnvironment::Cinnamon
            | DesktopEnvironment::Mate
            | DesktopEnvironment::Budgie
            | DesktopEnvironment::Cosmic
            | DesktopEnvironment::I3 => {}
        }
    }
    Ok(())
}

/// Makes GDM sign users in to the first of the `environments`. It starts GNOME otherwise, which some
/// distros install with it. Users who already have a session keep it.
fn choose_session(
    chroot: Chroot,
    resolved: &Resolved,
    environments: &[DesktopEnvironment],
) -> Result<(), Failure> {
    if environments.contains(&DesktopEnvironment::Gnome) {
        return Ok(());
    }
    let Some(&first) = environments.first() else {
        return Ok(());
    };
    let settings = format!("[User]\nSession={}\nSystemAccount=false\n", session(first));
    for account in home::accounts(resolved) {
        let path = format!("/var/lib/AccountsService/users/{}", account.name.as_str());
        if succeeded(chroot.run("test", ["-e", &path]))? {
            continue;
        }
        // Not recorded as a file of tuxsculpt, because it changes when the user picks another one.
        let args = ["-D", "--mode", "0600", "--", "/dev/stdin", &path];
        let install = Chroot::command("install", args).input(settings.as_str());
        chroot.runner.run(&install)?;
    }
    Ok(())
}

/// Returns the name that a desktop's session has on sign-in screens.
fn session(environment: DesktopEnvironment) -> &'static str {
    match environment {
        DesktopEnvironment::Kde => "plasma",
        DesktopEnvironment::Gnome => "gnome",
        DesktopEnvironment::Xfce => "xfce",
        DesktopEnvironment::Lxqt => "lxqt",
        DesktopEnvironment::Cinnamon => "cinnamon",
        DesktopEnvironment::Mate => "mate",
        DesktopEnvironment::Budgie => "budgie-desktop",
        DesktopEnvironment::Cosmic => "cosmic",
        DesktopEnvironment::Hyprland => "hyprland",
        DesktopEnvironment::Sway => "sway",
        DesktopEnvironment::Niri => "niri",
        DesktopEnvironment::River => "river",
        DesktopEnvironment::Bspwm => "bspwm",
        DesktopEnvironment::I3 => "i3",
    }
}

/// Returns the program that asks for the administrator's password in window managers. Arch's
/// polkit-gnome is missing from Debian 13 and Fedora, and MATE's is in all of them.
fn password_prompt(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Arch => "/usr/lib/polkit-gnome/polkit-gnome-authentication-agent-1",
        _ => "/usr/libexec/polkit-mate-authentication-agent-1",
    }
}

/// Returns river's example config, which differs between packages.
fn river_default(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Fedora => "/usr/share/river/init.example",
        _ => "/usr/share/river-classic/example/init",
    }
}

/// Returns the program of a sign-in screen.
fn program(screen: DisplayManager) -> Option<&'static str> {
    match screen {
        DisplayManager::None => None,
        DisplayManager::Sddm => Some("sddm"),
        DisplayManager::Gdm => Some("gdm"),
        DisplayManager::Lightdm => Some("lightdm"),
        DisplayManager::Greetd => Some("greetd"),
    }
}

/// Returns the user that the greetd package creates to run the sign-in screen.
fn greeter(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Debian | DistroName::Ubuntu => "_greetd",
        DistroName::Fedora | DistroName::Alpine | DistroName::Gentoo => "greetd",
        DistroName::Arch => "greeter",
    }
}

/// Returns the console that greetd's package is set up for. Its service stops the console's own
/// sign-in prompt there, which would otherwise take the console from the signed-in desktop. Alpine's
/// and Gentoo's don't, so they get a console without a prompt.
fn greeter_terminal(distro: DistroName) -> u8 {
    match distro {
        DistroName::Debian | DistroName::Ubuntu | DistroName::Alpine | DistroName::Gentoo => 7,
        DistroName::Arch | DistroName::Fedora => 1,
    }
}

/// Returns the group whose members can use the sound card before other programs. Elsewhere than
/// Arch, the `pipewire` package gives it the limits.
fn realtime_group(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Arch => "realtime",
        _ => "pipewire",
    }
}

/// greetd has no sign-in screen of its own. This one lists the installed desktops.
fn configure_greetd(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    let user = greeter(distro);
    let terminal = greeter_terminal(distro);
    let settings = format!(
        "# Written by tuxsculpt.\n\
        [terminal]\n\
        vt = {terminal}\n\n\
        [default_session]\n\
        command = \"tuigreet --time --asterisks --remember --remember-user-session\"\n\
        user = \"{user}\"\n"
    );
    chroot.write("/etc/greetd/config.toml", "0644", settings)?;
    // It remembers the last user here.
    let args = ["--directory", "--owner", user, "--group", user];
    let folder = ["--mode", "0755", "--", "/var/cache/tuigreet"];
    chroot
        .run("install", args.into_iter().chain(folder))
        .map(|_| ())
}

/// Returns the keyboard layouts as a list separated by commas.
fn keyboard(resolved: &Resolved) -> String {
    let locale = resolved.config.locale.as_ref();
    let layouts = locale.and_then(|locale| locale.keyboard_layouts.as_ref());
    layouts.map_or_else(|| "us".to_owned(), |layouts| layouts.join(","))
}

/// Returns the program that starts sound with the desktop, when no user service does it.
fn sound_program(resolved: &Resolved) -> Option<&'static str> {
    let audio = resolved.config.audio.as_ref();
    if audio.is_none_or(|audio| audio.server != Some(AudioServer::Pipewire)) {
        return None;
    }
    match resolved.target.distro {
        DistroName::Alpine => Some("pipewire"),
        DistroName::Gentoo if resolved.init == Init::Openrc => Some("gentoo-pipewire-launcher"),
        _ => None,
    }
}

/// Returns the program that draws the theme's wallpaper.
fn wallpaper(resolved: &Resolved) -> Option<String> {
    has_wallpaper(resolved).then(|| format!("swaybg --mode fill --image {WALLPAPER}"))
}

/// Returns the programs that window managers start: the one that asks for the administrator's
/// password, sound, `wallpaper` and the bar.
fn startup(resolved: &Resolved, wallpaper: Option<String>) -> Vec<String> {
    let bar = bar_command(resolved).map(str::to_owned);
    [password_prompt(resolved.target.distro).to_owned()]
        .into_iter()
        .chain(sound_program(resolved).map(str::to_owned))
        .chain(wallpaper)
        .chain(bar)
        .collect()
}

/// Adds settings to the config that Hyprland comes with, because it has every key binding.
fn hyprland(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let default = chroot.run("cat", ["--", HYPRLAND_DEFAULT])?;
    let commands: Vec<_> = startup(resolved, wallpaper(resolved))
        .iter()
        .map(|command| format!("\"{command}\""))
        .collect();
    let values = [
        ("keyboard", keyboard(resolved)),
        ("startup", commands.join(", ")),
    ];
    let values = values.each_ref().map(|(name, text)| (*name, text.as_str()));
    let added = Palette::of(resolved.config.themes.as_ref()).fill_in(HYPRLAND, &values);
    for home in home::homes(chroot, resolved) {
        home.write(".config/hypr/hyprland.lua", format!("{default}{added}"))?;
    }
    Ok(())
}

/// Sway's own config reads this folder.
fn sway(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let palette = Palette::of(resolved.config.themes.as_ref());
    let mut settings = palette.fill_in(SWAY, &[("keyboard", &keyboard(resolved))]);
    if has_wallpaper(resolved) {
        // Sway's own config sets a wallpaper too. A second program could draw below or above it.
        let _ = writeln!(settings, "output * bg {WALLPAPER} fill");
    }
    let commands = startup(resolved, None);
    if resolved.target.distro == DistroName::Gentoo {
        // Its package doesn't tell the services that D-Bus starts where the display is. Waybar needs
        // one of them, and closes without it.
        let option = match resolved.init {
            Init::Systemd => "--systemd ",
            _ => "",
        };
        let _ = writeln!(
            settings,
            "exec \"dbus-update-activation-environment {option}DISPLAY WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP; {}\"",
            commands.join(" & ")
        );
    } else {
        for command in commands {
            let _ = writeln!(settings, "exec {command}");
        }
    }
    if bar_command(resolved).is_some() {
        settings.push_str("bar bar-0 mode invisible\n");
    }
    chroot.write("/etc/sway/config.d/60-tuxsculpt.conf", "0644", settings)
}

/// niri's own config already starts Waybar.
fn niri(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    const BAR: &str = "spawn-at-startup \"waybar\"\n";
    let default = chroot.run("cat", ["--", NIRI_DEFAULT])?;
    let commands =
        startup(resolved, wallpaper(resolved))
            .iter()
            .fold(String::new(), |mut lines, command| {
                let words: Vec<_> = command
                    .split(' ')
                    .map(|word| format!("\"{word}\""))
                    .collect();
                let _ = writeln!(lines, "spawn-at-startup {}", words.join(" "));
                lines
            });
    // Without that line, the programs still have to start.
    let started = if default.contains(BAR) {
        default.replacen(BAR, &commands, 1)
    } else {
        format!("{default}\n{commands}")
    };
    let settings = started.replacen(
        "xkb {\n",
        &format!("xkb {{\n            layout \"{}\"\n", keyboard(resolved)),
        1,
    );
    for home in home::homes(chroot, resolved) {
        home.write(".config/niri/config.kdl", settings.as_str())?;
    }
    Ok(())
}

/// Adds the keyboard and the programs to river's example config.
fn river(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let default = chroot.run("cat", ["--", river_default(resolved.target.distro)])?;
    let mut settings = format!(
        "{default}\n# Added by tuxsculpt.\nriverctl keyboard-layout '{}'\n",
        keyboard(resolved)
    );
    for command in startup(resolved, wallpaper(resolved)) {
        let _ = writeln!(settings, "riverctl spawn '{command}'");
    }
    for home in home::homes(chroot, resolved) {
        home.write(".config/river/init", settings.as_str())?;
        home.run("chmod", &["0755", "--", ".config/river/init"])?;
    }
    Ok(())
}

/// Copies bspwm's example configs, which it can't be used without.
fn bspwm(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let read = |name: &str| chroot.run("cat", ["--", &format!("{BSPWM_DEFAULTS}/{name}")]);
    let manager = read("bspwmrc")?;
    // It uses a terminal that isn't installed.
    let keys = read("sxhkdrc")?.replace("urxvt", "alacritty");
    for home in home::homes(chroot, resolved) {
        home.write(".config/bspwm/bspwmrc", manager.as_str())?;
        home.run("chmod", &["0755", "--", ".config/bspwm/bspwmrc"])?;
        home.write(".config/sxhkd/sxhkdrc", keys.as_str())?;
    }
    Ok(())
}

/// Turns off what starts `PipeWire` for each user. Has to run while its units are still there.
pub(in crate::exec) fn stop_pipewire(chroot: Chroot) -> Result<(), Failure> {
    let list = [
        "--global",
        "list-unit-files",
        "--state=enabled",
        "--no-legend",
        "--plain",
    ];
    let enabled = chroot.run("systemctl", list)?;
    let is_on = |unit: &&str| {
        let mut names = enabled.lines().filter_map(|line| line.split(' ').next());
        names.any(|name| name == *unit)
    };
    let on: Vec<_> = PIPEWIRE_UNITS.into_iter().filter(is_on).collect();
    if on.is_empty() {
        return Ok(());
    }
    let disable = ["--global", "disable", "--"];
    chroot
        .run("systemctl", disable.into_iter().chain(on))
        .map(|_| ())
}

/// Sets up low-latency sound, and what starts sound where the server doesn't start by itself.
pub(in crate::exec) fn configure_audio(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    // Gentoo's package starts it itself on desktops that read `/etc/xdg/autostart`.
    if resolved.target.distro == DistroName::Alpine && sound_program(resolved).is_some() {
        let programs = "/etc/pipewire/pipewire.conf.d/10-tuxsculpt.conf";
        chroot.write(programs, "0644", PIPEWIRE_PROGRAMS)?;
        let start = "/etc/xdg/autostart/tuxsculpt-sound.desktop";
        chroot.write(start, "0644", SOUND_START)?;
    }
    let audio = resolved.config.audio.as_ref();
    let has_pipewire = audio.is_some_and(|audio| audio.server == Some(AudioServer::Pipewire));
    // Other distros' packages turn them on.
    if resolved.target.distro == DistroName::Gentoo
        && resolved.init == Init::Systemd
        && has_pipewire
    {
        let enable = ["--global", "enable", "--"];
        chroot.run("systemctl", enable.into_iter().chain(PIPEWIRE_UNITS))?;
    }
    if audio.is_none_or(|audio| audio.pro_audio != Some(true)) {
        return Ok(());
    }
    let group = realtime_group(resolved.target.distro);
    for account in home::accounts(resolved) {
        let args = ["--append", "--groups", group, "--"];
        chroot.run("usermod", args.into_iter().chain([account.name.as_str()]))?;
    }
    Ok(())
}

/// Sets how text is drawn, for every app that uses fontconfig.
pub(in crate::exec) fn configure_fonts(
    chroot: Chroot,
    rendering: &FontRendering,
) -> Result<(), Failure> {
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
    let settings = format!(
        "<?xml version=\"1.0\"?>\n\
         <!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n\
         <!-- Written by tuxsculpt. -->\n\
         <fontconfig>\n  <match target=\"font\">\n{edits}  </match>\n</fontconfig>\n"
    );
    chroot.write(FONT_SETTINGS, "0644", settings)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn run(runner: Recorder, changes: &Value) -> Recorder {
        configure(Chroot { runner: &runner }, &resolved(changes)).unwrap();
        runner
    }

    #[test]
    fn hyprland_keeps_its_key_bindings() {
        let runner = Recorder::default().answer(HYPRLAND_DEFAULT, "hl.bind(1)\n");
        let runner = run(
            runner,
            &json!({
                "desktop": { "environments": ["hyprland"] },
                "locale": { "keyboard_layouts": ["pt", "us"] },
                "shell": { "desktop_shell": "waybar" },
                "themes": { "theme": "nord" },
            }),
        );
        let settings = runner.find("/home/ana/.config/hypr/hyprland.lua");
        for expected in [
            "hl.bind(1)\n",
            "kb_layout = \"pt,us\"",
            "\"waybar\"",
            "swaybg",
            "rgb(88c0d0)",
        ] {
            assert!(settings.has_input(expected), "{expected}");
        }
        assert!(!settings.has_input("{{"));
    }

    #[test]
    fn sway_only_replaces_its_bar_with_another() {
        let sway = json!({ "desktop": { "environments": ["sway"] } });
        let settings = run(Recorder::default(), &sway).find("60-tuxsculpt.conf");
        assert!(!settings.has_input("invisible") && !settings.has_input("{{"));
        let mut with_bar = sway;
        json_patch::merge(
            &mut with_bar,
            &json!({ "shell": { "desktop_shell": "waybar" } }),
        );
        let settings = run(Recorder::default(), &with_bar).find("60-tuxsculpt.conf");
        assert!(settings.has_input("exec waybar\nbar bar-0 mode invisible\n"));
    }

    #[test]
    fn programs_that_sway_starts_on_gentoo_wait_for_its_display() {
        for (init, share) in [
            ("openrc", "dbus-update-activation-environment "),
            ("systemd", "dbus-update-activation-environment --systemd "),
        ] {
            let settings = run(
                Recorder::default(),
                &json!({
                    "distro": { "name": "gentoo" },
                    "init": init,
                    "desktop": { "environments": ["sway"] },
                    "shell": { "desktop_shell": "waybar" },
                }),
            )
            .find("60-tuxsculpt.conf");
            // The quotes keep Sway from reading what follows ";" as its own command.
            let line = format!(
                "exec \"{share}DISPLAY WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP; \
                 /usr/libexec/polkit-mate-authentication-agent-1 & waybar\"\n"
            );
            assert!(settings.has_input(&line), "{init}");
        }
    }

    #[test]
    fn sway_replaces_its_own_wallpaper() {
        let themed = json!({
            "desktop": { "environments": ["sway"] },
            "themes": { "theme": "nord" },
        });
        let settings = run(Recorder::default(), &themed).find("60-tuxsculpt.conf");
        assert!(settings.has_input("output * bg /usr/share/backgrounds/tuxsculpt.svg fill\n"));
        assert!(!settings.has_input("exec swaybg"));
    }

    #[test]
    fn niri_starts_the_chosen_bar() {
        let default = "input {\n    keyboard {\n        xkb {\n        }\n    }\n}\nspawn-at-startup \"waybar\"\n";
        let with = |changes: Value| {
            let mut config = json!({ "desktop": { "environments": ["niri"] } });
            json_patch::merge(&mut config, &changes);
            run(Recorder::default().answer(NIRI_DEFAULT, default), &config)
                .find(".config/niri/config.kdl")
        };
        assert!(!with(json!({})).has_input("waybar"));
        let chosen = with(json!({ "shell": { "desktop_shell": "eww" } }));
        assert!(chosen.has_input("spawn-at-startup \"eww\" \"open\" \"bar\"\n"));
        assert!(chosen.has_input("layout \"us\""));
    }

    #[test]
    fn niri_starts_programs_without_a_bar_line_to_replace() {
        let niri = json!({ "desktop": { "environments": ["niri"] } });
        let runner = Recorder::default().answer(NIRI_DEFAULT, "input {\n}\n");
        let settings = run(runner, &niri).find(".config/niri/config.kdl");
        assert!(settings.has_input("polkit-gnome-authentication-agent-1\"\n"));
    }

    #[test]
    fn greetd_gets_a_sign_in_screen() {
        let greetd =
            json!({ "desktop": { "environments": ["sway"], "display_manager": "greetd" } });
        let runner = run(Recorder::default(), &greetd);
        assert!(
            runner
                .find("/etc/greetd/config.toml")
                .has_input("command = \"tuigreet")
        );
    }

    #[test]
    fn each_distro_gets_its_own_greeter_and_password_prompt() {
        for (distro, greeter, terminal, prompt) in [
            ("arch", "greeter", 1, "/usr/lib/polkit-gnome/"),
            ("debian", "_greetd", 7, "/usr/libexec/polkit-mate-"),
            ("ubuntu", "_greetd", 7, "/usr/libexec/polkit-mate-"),
            ("fedora", "greetd", 1, "/usr/libexec/polkit-mate-"),
            ("alpine", "greetd", 7, "/usr/libexec/polkit-mate-"),
        ] {
            let desktop = json!({ "environments": ["sway"], "display_manager": "greetd" });
            let runner = run(
                Recorder::default(),
                &json!({ "distro": { "name": distro }, "desktop": desktop }),
            );
            let settings = runner.find("/etc/greetd/config.toml");
            assert!(
                settings.has_input(&format!("user = \"{greeter}\"")),
                "{distro}"
            );
            // Its package keeps the sign-in prompt of the console off this one.
            assert!(
                settings.has_input(&format!("vt = {terminal}\n")),
                "{distro}"
            );
            runner.find(&format!("--owner {greeter} --group {greeter}"));
            assert!(
                runner.find("60-tuxsculpt.conf").has_input(prompt),
                "{distro}"
            );
        }
    }

    #[test]
    fn river_reads_each_package_s_example() {
        let river =
            json!({ "distro": { "name": "fedora" }, "desktop": { "environments": ["river"] } });
        let runner = Recorder::default().answer("/usr/share/river/init.example", "riverctl x\n");
        let settings = run(runner, &river).find(".config/river/init");
        assert!(settings.has_input("riverctl x\n"));
    }

    #[test]
    fn low_latency_sound_uses_pipewire_s_group_outside_arch() {
        let runner = Recorder::default();
        let changes = json!({
            "distro": { "name": "debian" },
            "audio": { "server": "pipewire", "pro_audio": true },
        });
        configure_audio(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
        runner.find("usermod --append --groups pipewire -- ana");
    }

    #[test]
    fn gentoo_starts_sound_with_its_own_program_or_with_systemd() {
        let sound = |init: &str| {
            let runner = Recorder::default();
            let resolved = resolved(&json!({
                "distro": { "name": "gentoo" },
                "init": init,
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["sway"] },
            }));
            configure_audio(Chroot { runner: &runner }, &resolved).unwrap();
            // With OpenRC, its package starts sound on desktops that read `/etc/xdg/autostart`.
            let units = "pipewire.socket pipewire-pulse.socket wireplumber.service";
            let enabled = format!("systemctl --global enable -- {units}");
            let is_enabled = runner.lines().iter().any(|line| line.contains(&enabled));
            assert_eq!(is_enabled, init == "systemd", "{init}");
            configure(Chroot { runner: &runner }, &resolved).unwrap();
            let sway = runner.find("60-tuxsculpt.conf");
            sway.has_input("gentoo-pipewire-launcher")
        };
        assert!(sound("openrc"));
        assert!(!sound("systemd"));
    }

    #[test]
    fn gentoo_without_systemd_is_told_which_sign_in_screen_to_start() {
        for (init, screen, name) in [
            ("openrc", "sddm", Some("sddm")),
            ("openrc", "greetd", Some("greetd")),
            ("systemd", "sddm", None),
        ] {
            let desktop = json!({ "environments": ["sway"], "display_manager": screen });
            let changes =
                json!({ "distro": { "name": "gentoo" }, "init": init, "desktop": desktop });
            let runner = run(Recorder::default(), &changes);
            let lines = runner.lines();
            let is_told = lines
                .iter()
                .any(|line| line.contains("/etc/conf.d/display-manager"));
            assert_eq!(is_told, name.is_some(), "{init} {screen}");
            if let Some(name) = name {
                let settings = runner.find("/etc/conf.d/display-manager");
                assert!(settings.has_input(&format!("CHECKVT=7\nDISPLAYMANAGER=\"{name}\"\n")));
            }
        }
    }

    #[test]
    fn alpine_starts_sound_with_the_desktop() {
        let sound = |distro: &str, server: &str| {
            let runner = Recorder::default();
            let changes = json!({
                "distro": { "name": distro },
                "audio": { "server": server },
                "desktop": { "environments": ["sway"] },
            });
            let resolved = resolved(&changes);
            configure_audio(Chroot { runner: &runner }, &resolved).unwrap();
            configure(Chroot { runner: &runner }, &resolved).unwrap();
            runner
        };
        let alpine = sound("alpine", "pipewire");
        let programs = alpine.find("/etc/pipewire/pipewire.conf.d/10-tuxsculpt.conf");
        assert!(programs.has_input("path = \"/usr/bin/wireplumber\""));
        assert!(programs.has_input("args = \"-c pipewire-pulse.conf\""));
        let start = alpine.find("/etc/xdg/autostart/tuxsculpt-sound.desktop");
        assert!(start.has_input("Exec=pipewire\n"));
        // Sway doesn't read that folder.
        assert!(
            alpine
                .find("60-tuxsculpt.conf")
                .has_input("exec pipewire\n")
        );

        for other in [sound("debian", "pipewire"), sound("alpine", "pulseaudio")] {
            assert!(!other.lines().concat().contains("pipewire.conf.d"));
            assert!(!other.find("60-tuxsculpt.conf").has_input("exec pipewire"));
        }
    }

    #[test]
    fn a_theme_without_a_wallpaper_does_not_point_to_one() {
        let config = json!({
            "distro": { "name": "ubuntu" },
            "desktop": { "environments": ["sway"] },
            "themes": { "theme": "yaru" },
        });
        let resolved = resolved(&config);
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &resolved).unwrap();
        let sway = runner.find("/etc/sway/config.d/60-tuxsculpt.conf");
        assert!(!sway.has_input(WALLPAPER));
        assert_eq!(wallpaper(&resolved), None);
    }

    #[test]
    fn gdm_starts_the_chosen_desktop_instead_of_gnome() {
        let with = |environments: &[&str], runner: &Recorder| {
            let config = json!({
                "desktop": { "environments": environments, "display_manager": "gdm" },
                "users": { "accounts": [{ "name": "ana", "password": { "secret": "ana" } }] },
            });
            configure(Chroot { runner }, &resolved(&config)).unwrap();
        };
        let file = "/dev/stdin /var/lib/AccountsService/users/ana";
        let runner = Recorder::default().fail("test -e");
        with(&["cosmic", "kde"], &runner);
        assert!(runner.find(file).has_input("[User]\nSession=cosmic\n"));
        let runner = Recorder::default().fail("test -e");
        with(&["cosmic", "gnome"], &runner);
        assert!(!runner.lines().concat().contains(file));
        // The user picked another one since.
        let runner = Recorder::default();
        with(&["cosmic"], &runner);
        assert!(!runner.lines().concat().contains(file));
    }

    #[test]
    fn only_plasma_changes_the_look_of_sddm() {
        let with = |environment| {
            let desktop = json!({ "environments": [environment], "display_manager": "sddm" });
            run(Recorder::default(), &json!({ "desktop": desktop }))
        };
        let settings = with("kde").find("/etc/sddm.conf.d/10-tuxsculpt.conf");
        assert!(settings.has_input("Current=breeze"));
        assert!(!with("lxqt").lines().concat().contains("sddm.conf.d"));
    }

    #[test]
    fn low_latency_sound_is_for_every_user() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "audio": { "server": "pipewire", "pro_audio": true } }));
        configure_audio(Chroot { runner: &runner }, &resolved).unwrap();
        runner.find("usermod --append --groups realtime -- ana");
    }

    #[test]
    fn only_chosen_font_settings_are_written() {
        let runner = Recorder::default();
        let rendering =
            serde_json::from_value(json!({ "hinting": "slight", "antialiasing": true })).unwrap();
        configure_fonts(Chroot { runner: &runner }, &rendering).unwrap();
        let settings = runner.find(FONT_SETTINGS);
        assert!(settings.has_input("<const>hintslight</const>"));
        assert!(settings.has_input("<bool>true</bool>"));
        assert!(!settings.has_input("rgba"));
    }
}
