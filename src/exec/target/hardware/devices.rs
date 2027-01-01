//! Touchpads, monitors and fingerprint readers.

use std::fmt::Write as _;

use crate::{
    config::{
        desktop::DesktopEnvironment,
        hardware::{Monitor, Touchpad},
        system::DistroName,
    },
    exec::{
        Failure, succeeded,
        target::{chroot::Chroot, desktop::theme::write_defaults},
    },
    resolve::Resolved,
};

const WRITTEN_BY: &str = "# Written by tuxsculpt.\n";
/// Asks for a finger before the password. `-` keeps sign-in working when the module is gone.
const FINGERPRINT: &str = "-auth sufficient pam_fprintd.so";
/// The desktops that keep the touchpad's settings in dconf.
const IN_DCONF: [&str; 3] = ["gnome", "cinnamon", "mate"];

/// Sets up devices for every desktop that reads the system's own settings. Window managers that only
/// have a config for each user get [`touchpad`] and [`monitors`] in it.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    if resolved
        .config
        .hardware
        .as_ref()
        .is_some_and(|hardware| hardware.fingerprint == Some(true))
    {
        use_fingerprint(chroot, resolved.target.distro)?;
    }
    let environments = environments(resolved);
    if environments.is_empty() {
        return Ok(());
    }
    if let Some(touchpad) = touchpad(resolved) {
        chroot.write(
            "/etc/X11/xorg.conf.d/40-tuxsculpt-touchpad.conf",
            "0644",
            xorg_touchpad(touchpad),
        )?;
        if environments.contains(&DesktopEnvironment::Kde) {
            chroot.write("/etc/xdg/kcminputrc", "0644", plasma_touchpad(touchpad))?;
        }
        if environments
            .iter()
            .any(|environment| uses_dconf(*environment))
        {
            write_defaults(
                chroot,
                "/etc/dconf/db/local.d/20-tuxsculpt-touchpad",
                &dconf_touchpad(touchpad),
            )?;
        }
    }
    let monitors = monitors(resolved);
    if !monitors.is_empty() {
        chroot.write(
            "/etc/X11/xorg.conf.d/40-tuxsculpt-monitors.conf",
            "0644",
            xorg_monitors(monitors),
        )?;
    }
    if environments.contains(&DesktopEnvironment::Sway) {
        let settings = sway(touchpad(resolved), monitors);
        if !settings.is_empty() {
            let settings = format!("{WRITTEN_BY}{settings}");
            chroot.write(
                "/etc/sway/config.d/70-tuxsculpt-devices.conf",
                "0644",
                settings,
            )?;
        }
    }
    Ok(())
}

fn environments(resolved: &Resolved) -> &[DesktopEnvironment] {
    let desktop = resolved.config.desktop.as_ref();
    desktop
        .and_then(|desktop| desktop.environments.as_deref())
        .unwrap_or_default()
}

fn uses_dconf(environment: DesktopEnvironment) -> bool {
    matches!(
        environment,
        DesktopEnvironment::Gnome
            | DesktopEnvironment::Cinnamon
            | DesktopEnvironment::Mate
            | DesktopEnvironment::Budgie
    )
}

pub(in crate::exec::target) fn touchpad(resolved: &Resolved) -> Option<&Touchpad> {
    resolved.config.hardware.as_ref()?.touchpad.as_ref()
}

pub(in crate::exec::target) fn monitors(resolved: &Resolved) -> &[Monitor] {
    let hardware = resolved.config.hardware.as_ref();
    hardware
        .and_then(|hardware| hardware.monitors.as_deref())
        .unwrap_or_default()
}

/// Lets a finger sign in and run commands as an administrator. Debian's package does it by itself.
fn use_fingerprint(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    match distro {
        DistroName::Debian | DistroName::Ubuntu | DistroName::Alpine => Ok(()),
        DistroName::Fedora => {
            let args = ["enable-feature", "with-fingerprint"];
            chroot.run("authselect", args).map(|_| ())
        }
        DistroName::Arch | DistroName::Gentoo => {
            // The sign-in screens of desktops have their own prompt for it, or read the first file.
            for service in ["system-local-login", "sudo", "doas"] {
                let path = format!("/etc/pam.d/{service}");
                // The config chooses between sudo and doas.
                if succeeded(chroot.run("test", ["-e", &path]))? {
                    ask_for_finger(chroot, &path)?;
                }
            }
            Ok(())
        }
    }
}

/// Adds the fingerprint reader before the other ways to sign in.
fn ask_for_finger(chroot: Chroot, path: &str) -> Result<(), Failure> {
    let current = chroot.run("cat", ["--", path])?;
    if current.lines().any(|line| line == FINGERPRINT) {
        return Ok(());
    }
    let mut lines: Vec<_> = current.lines().collect();
    let first = lines
        .iter()
        .position(|line| line.trim_start_matches('-').starts_with("auth"));
    lines.insert(first.unwrap_or(lines.len()), FINGERPRINT);
    chroot.write(path, "0644", lines.join("\n") + "\n")
}

/// Returns the settings that are in the config, with what each desktop calls them.
fn options<'n>(
    touchpad: &Touchpad,
    tap: &'n str,
    natural: &'n str,
) -> impl Iterator<Item = (&'n str, bool)> {
    [
        (tap, touchpad.tap_to_click),
        (natural, touchpad.natural_scrolling),
    ]
    .into_iter()
    .filter_map(|(name, is_on)| Some((name, is_on?)))
}

fn xorg_touchpad(touchpad: &Touchpad) -> String {
    let mut text = format!(
        "{WRITTEN_BY}Section \"InputClass\"\n    Identifier \"tuxsculpt touchpad\"\n    MatchIsTouchpad \"on\"\n"
    );
    for (name, is_on) in options(touchpad, "Tapping", "NaturalScrolling") {
        let _ = writeln!(text, "    Option \"{name}\" \"{is_on}\"");
    }
    text + "EndSection\n"
}

fn plasma_touchpad(touchpad: &Touchpad) -> String {
    let start = format!("{WRITTEN_BY}[Libinput][Defaults][Touchpad]\n");
    options(touchpad, "TapToClick", "NaturalScroll").fold(start, |mut text, (name, is_on)| {
        let _ = writeln!(text, "{name}={is_on}");
        text
    })
}

fn dconf_touchpad(touchpad: &Touchpad) -> String {
    let mut text = WRITTEN_BY.to_owned();
    for desktop in IN_DCONF {
        let _ = write!(text, "\n[org/{desktop}/desktop/peripherals/touchpad]\n");
        for (name, is_on) in options(touchpad, "tap-to-click", "natural-scroll") {
            let _ = writeln!(text, "{name}={is_on}");
        }
    }
    text
}

/// Describes each monitor by its connector, which Xorg also accepts as its name.
fn xorg_monitors(monitors: &[Monitor]) -> String {
    let mut text = WRITTEN_BY.to_owned();
    for monitor in monitors {
        let _ = write!(
            text,
            "Section \"Monitor\"\n    Identifier \"{}\"\n",
            monitor.name
        );
        if let Some(resolution) = &monitor.resolution {
            let _ = writeln!(
                text,
                "    Option \"PreferredMode\" \"{}\"",
                resolution.as_str()
            );
        }
        if let Some(position) = &monitor.position {
            let _ = writeln!(
                text,
                "    Option \"Position\" \"{} {}\"",
                position.x, position.y
            );
        }
        if monitor.primary == Some(true) {
            text += "    Option \"Primary\" \"true\"\n";
        }
        text += "EndSection\n";
    }
    text
}

fn sway(touchpad: Option<&Touchpad>, monitors: &[Monitor]) -> String {
    let mut text = String::new();
    for (name, is_on) in touchpad
        .into_iter()
        .flat_map(|it| options(it, "tap", "natural_scroll"))
    {
        let answer = if is_on { "enabled" } else { "disabled" };
        let _ = writeln!(text, "input type:touchpad {name} {answer}");
    }
    for monitor in monitors {
        let _ = write!(text, "output \"{}\"", monitor.name);
        if let Some(mode) = mode(monitor, "Hz") {
            let _ = write!(text, " mode {mode}");
        }
        if let Some(scale) = monitor.scale {
            let _ = write!(text, " scale {}", scale.get());
        }
        if let Some(position) = &monitor.position {
            let _ = write!(text, " position {} {}", position.x, position.y);
        }
        text.push('\n');
        if monitor.primary == Some(true) {
            let _ = writeln!(text, "workspace 1 output \"{}\"", monitor.name);
        }
    }
    text
}

/// Returns a monitor's mode, such as `2560x1440@144`. Window managers can only choose a rate together
/// with a resolution.
fn mode(monitor: &Monitor, unit: &str) -> Option<String> {
    let resolution = monitor.resolution.as_ref()?.as_str();
    Some(match monitor.refresh_hz {
        Some(rate) => format!("{resolution}@{}{unit}", rate.get()),
        None => resolution.to_owned(),
    })
}

/// Returns what Hyprland's config needs, as Lua.
pub(in crate::exec::target) fn hyprland(resolved: &Resolved) -> String {
    let mut text = String::new();
    for monitor in monitors(resolved) {
        let mode = mode(monitor, "").unwrap_or_else(|| "preferred".to_owned());
        let position = monitor
            .position
            .as_ref()
            .map_or_else(|| "auto".to_owned(), |at| format!("{}x{}", at.x, at.y));
        let scale = monitor
            .scale
            .map_or_else(|| "\"auto\"".to_owned(), |scale| scale.get().to_string());
        let _ = writeln!(
            text,
            "hl.monitor({{ output = \"{}\", mode = \"{mode}\", position = \"{position}\", scale = {scale} }})",
            monitor.name
        );
        if monitor.primary == Some(true) {
            let _ = writeln!(
                text,
                "hl.workspace_rule({{ workspace = \"1\", monitor = \"{}\", default = true }})",
                monitor.name
            );
        }
    }
    let touchpad = touchpad(resolved).into_iter();
    let options = touchpad.flat_map(|it| options(it, "tap_to_click", "natural_scroll"));
    let options: Vec<_> = options
        .map(|(name, is_on)| format!("{name} = {is_on}"))
        .collect();
    if !options.is_empty() {
        let _ = writeln!(
            text,
            "hl.config({{ input = {{ touchpad = {{ {} }} }} }})",
            options.join(", ")
        );
    }
    text
}

/// Changes niri's own config, which turns both touchpad options on, and adds the monitors.
pub(in crate::exec::target) fn niri(config: &str, resolved: &Resolved) -> String {
    let mut text = config.to_owned();
    if let Some((start, rest)) = text.split_once("    touchpad {\n")
        && let Some((block, end)) = rest.split_once("\n    }\n")
    {
        let off: Vec<_> = touchpad(resolved)
            .into_iter()
            .flat_map(|it| options(it, "tap", "natural-scroll"))
            .filter_map(|(name, is_on)| (!is_on).then_some(name))
            .collect();
        let lines: Vec<_> = block
            .lines()
            .filter(|line| !off.contains(&line.trim()))
            .collect();
        text = format!(
            "{start}    touchpad {{\n{}\n    }}\n{end}",
            lines.join("\n")
        );
    }
    for monitor in monitors(resolved) {
        let _ = writeln!(text, "\noutput \"{}\" {{", monitor.name);
        if let Some(mode) = niri_mode(monitor) {
            let _ = writeln!(text, "    mode \"{mode}\"");
        }
        if let Some(scale) = monitor.scale {
            let _ = writeln!(text, "    scale {}", scale.get());
        }
        if let Some(position) = &monitor.position {
            let _ = writeln!(text, "    position x={} y={}", position.x, position.y);
        }
        if monitor.primary == Some(true) {
            text += "    focus-at-startup\n";
        }
        text += "}\n";
    }
    text
}

/// niri compares the refresh rate with 3 decimals.
fn niri_mode(monitor: &Monitor) -> Option<String> {
    let resolution = monitor.resolution.as_ref()?.as_str();
    Some(match monitor.refresh_hz {
        Some(rate) => format!("{resolution}@{:.3}", rate.get()),
        None => resolution.to_owned(),
    })
}

/// Returns the command that applies the monitors in Plasma, which only changes them while it runs.
pub(in crate::exec::target) fn plasma_command(resolved: &Resolved) -> Option<String> {
    let mut command = "kscreen-doctor".to_owned();
    for monitor in monitors(resolved) {
        let start = format!(" output.{}", monitor.name);
        if let Some(mode) = mode(monitor, "") {
            let _ = write!(command, "{start}.mode.{mode}");
        }
        if let Some(scale) = monitor.scale {
            let _ = write!(command, "{start}.scale.{}", scale.get());
        }
        if let Some(position) = &monitor.position {
            let _ = write!(command, "{start}.position.{},{}", position.x, position.y);
        }
        if monitor.primary == Some(true) {
            let _ = write!(command, "{start}.priority.1");
        }
    }
    (command != "kscreen-doctor").then_some(command)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn with(environment: &str, hardware: &Value) -> Resolved {
        resolved(&json!({ "desktop": { "environments": [environment] }, "hardware": hardware }))
    }

    fn run(runner: Recorder, resolved: &Resolved) -> Recorder {
        configure(Chroot { runner: &runner }, resolved).unwrap();
        runner
    }

    fn monitor() -> Value {
        json!({ "monitors": [{
            "name": "DP-1", "resolution": "2560x1440", "refresh_hz": 144, "scale": 1.25,
            "position": { "x": 1920, "y": 0 }, "primary": true,
        }] })
    }

    #[test]
    fn a_touchpad_is_set_up_for_every_kind_of_desktop() {
        let hardware = json!({ "touchpad": { "tap_to_click": true, "natural_scrolling": false } });
        let kde = run(Recorder::default(), &with("kde", &hardware));
        let plasma = "[Libinput][Defaults][Touchpad]\nTapToClick=true\nNaturalScroll=false\n";
        assert!(kde.find("/etc/xdg/kcminputrc").has_input(plasma));
        assert!(
            kde.find("touchpad.conf")
                .has_input("Option \"Tapping\" \"true\"")
        );
        let gnome = run(Recorder::default(), &with("gnome", &hardware));
        let settings =
            "[org/gnome/desktop/peripherals/touchpad]\ntap-to-click=true\nnatural-scroll=false\n";
        assert!(gnome.find("20-tuxsculpt-touchpad").has_input(settings));
        let sway = run(Recorder::default(), &with("sway", &hardware));
        assert!(
            sway.find("70-tuxsculpt-devices")
                .has_input("input type:touchpad tap enabled\n")
        );
        assert!(
            hyprland(&with("hyprland", &hardware))
                .contains("touchpad = { tap_to_click = true, natural_scroll = false }")
        );
        let default = "input {\n    touchpad {\n        tap\n        natural-scroll\n    }\n}\n";
        assert_eq!(
            niri(default, &with("niri", &hardware)),
            "input {\n    touchpad {\n        tap\n    }\n}\n"
        );
    }

    #[test]
    fn monitors_are_set_up_where_each_desktop_reads_them() {
        let sway = run(Recorder::default(), &with("sway", &monitor()));
        let line = "output \"DP-1\" mode 2560x1440@144Hz scale 1.25 position 1920 0\n";
        assert!(sway.find("70-tuxsculpt-devices").has_input(line));
        let xorg = sway.find("40-tuxsculpt-monitors");
        assert!(
            xorg.has_input("Identifier \"DP-1\"\n    Option \"PreferredMode\" \"2560x1440\"\n")
        );
        let lua = "hl.monitor({ output = \"DP-1\", mode = \"2560x1440@144\", position = \"1920x0\", scale = 1.25 })\n";
        assert!(hyprland(&with("hyprland", &monitor())).contains(lua));
        let kdl = "output \"DP-1\" {\n    mode \"2560x1440@144.000\"\n    scale 1.25\n    position x=1920 y=0\n";
        assert!(niri("", &with("niri", &monitor())).contains(kdl));
        let plasma = plasma_command(&with("kde", &monitor())).unwrap();
        assert!(
            plasma.starts_with(
                "kscreen-doctor output.DP-1.mode.2560x1440@144 output.DP-1.scale.1.25"
            )
        );
    }

    #[test]
    fn a_finger_is_asked_for_before_the_password() {
        let sudo = "#%PAM-1.0\nauth\t\tinclude\t\tsystem-auth\naccount\t\tinclude\t\tsystem-auth\n";
        let changes = json!({ "hardware": { "fingerprint": true } });
        let runner = run(
            Recorder::default().answer("cat -- ", sudo),
            &resolved(&changes),
        );
        let commands = runner.commands.borrow();
        let wrote = commands
            .iter()
            .find(|command| command.writes() == Some("/etc/pam.d/sudo"))
            .unwrap();
        assert!(wrote.has_input("#%PAM-1.0\n-auth sufficient pam_fprintd.so\nauth\t"));

        let again = sudo.replace("auth\t\t", &format!("{FINGERPRINT}\nauth\t\t"));
        let runner = run(
            Recorder::default().answer("cat -- ", &again),
            &resolved(&changes),
        );
        assert!(!runner.lines().iter().any(|line| line.contains("install")));

        let runner = run(
            Recorder::default()
                .answer("cat -- ", sudo)
                .fail("test -e /etc/pam.d/sudo"),
            &resolved(&changes),
        );
        assert!(!runner.lines().concat().contains("cat -- /etc/pam.d/sudo"));
        runner.find("cat -- /etc/pam.d/doas");
    }
}
