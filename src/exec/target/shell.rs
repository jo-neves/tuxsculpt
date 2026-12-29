//! Ready-made terminal shells and desktop bars.

use super::{
    chroot::Chroot,
    home::{self, Home},
    palette::Palette,
    user_tools,
    users::shell_path,
};
use crate::{
    config::{
        desktop::{DesktopShell, ShellProfile},
        security::{Account, LoginShell},
        system::DistroName,
    },
    exec::Failure,
    resolve::Resolved,
};

const BASH: &str = include_str!("../../../assets/shell/bashrc");
/// Bash only reads `.bashrc` by itself in shells that nobody signed in to.
const BASH_LOGIN: &str = "# Written by tuxsculpt.\n[[ -r ~/.bashrc ]] && . ~/.bashrc\n";
const ZSH: &str = include_str!("../../../assets/shell/zshrc");
const FISH: &str = include_str!("../../../assets/shell/config.fish");
const NUSHELL: &str = include_str!("../../../assets/shell/config.nu");
const PROMPT: &str = include_str!("../../../assets/shell/starship.toml");
const WAYBAR: &str = include_str!("../../../assets/bar/waybar.jsonc");
const WAYBAR_STYLE: &str = include_str!("../../../assets/bar/waybar.css");
const QUICKSHELL: &str = include_str!("../../../assets/bar/quickshell.qml");
const EWW: &str = include_str!("../../../assets/bar/eww.yuck");
const EWW_STYLE: &str = include_str!("../../../assets/bar/eww.scss");

/// Writes the settings of the chosen shell and bar for every user.
pub(in crate::exec) fn configure(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    let Some(shell) = &resolved.config.shell else {
        return Ok(());
    };
    let palette = Palette::of(resolved.config.themes.as_ref());
    if let Some(profile) = shell.profile {
        for account in home::accounts(resolved) {
            let user = account.name.as_str();
            let home = Home { chroot, user };
            write_profile(home, profile, palette, resolved.target.distro)?;
            // The profile is of no use in another shell, but the user's own choice comes first.
            if account.login_shell.is_none() {
                let path = shell_path(login_shell(profile), resolved.target.distro);
                chroot.run("usermod", ["--shell", path, "--", user])?;
                user_tools::update_shell(chroot, resolved, account)?;
            }
        }
    }
    for home in home::homes(chroot, resolved) {
        for (path, template) in bar_files(shell.desktop_shell) {
            home.write(path, palette.fill_in(template, &[]))?;
        }
    }
    Ok(())
}

/// Writes a shell's settings, and the prompt's when it uses one.
fn write_profile(
    home: Home,
    profile: ShellProfile,
    palette: &Palette,
    distro: DistroName,
) -> Result<(), Failure> {
    let (path, settings) = match profile {
        ShellProfile::Minimal => {
            // The other distros give new users a file like this.
            if distro == DistroName::Alpine {
                home.write(".bash_profile", BASH_LOGIN)?;
            }
            return home.write(".bashrc", BASH);
        }
        ShellProfile::ModernZsh => (".zshrc", ZSH),
        ShellProfile::FishFriendly => (".config/fish/config.fish", FISH),
        ShellProfile::Nushell => (".config/nushell/config.nu", NUSHELL),
    };
    let values = [("bat", bat(distro)), ("zsh_plugins", zsh_plugins(distro))];
    home.write(path, palette.fill_in(settings, &values))?;
    home.write(".config/starship.toml", palette.fill_in(PROMPT, &[]))
}

/// Returns the name of bat's program. Debian's is `batcat`, because another package had `bat`.
fn bat(distro: DistroName) -> &'static str {
    if distro.uses_apt() { "batcat" } else { "bat" }
}

/// Returns the folder that has a folder for each zsh plugin.
fn zsh_plugins(distro: DistroName) -> &'static str {
    match distro {
        DistroName::Arch | DistroName::Alpine => "/usr/share/zsh/plugins",
        _ => "/usr/share",
    }
}

/// Returns the shell that an account signs in with: its own choice, or else the profile's. `None` when
/// the distro decides.
pub(super) fn shell_of(resolved: &Resolved, account: &Account) -> Option<LoginShell> {
    let profile = resolved.config.shell.as_ref();
    let profile = profile.and_then(|shell| shell.profile);
    account.login_shell.or_else(|| profile.map(login_shell))
}

/// Returns the shell that a profile is for.
fn login_shell(profile: ShellProfile) -> LoginShell {
    match profile {
        ShellProfile::Minimal => LoginShell::Bash,
        ShellProfile::ModernZsh => LoginShell::Zsh,
        ShellProfile::FishFriendly => LoginShell::Fish,
        ShellProfile::Nushell => LoginShell::Nushell,
    }
}

/// Returns each file of a bar, with its template.
fn bar_files(bar: Option<DesktopShell>) -> &'static [(&'static str, &'static str)] {
    match bar {
        None | Some(DesktopShell::None) => &[],
        Some(DesktopShell::Waybar) => &[
            (".config/waybar/config.jsonc", WAYBAR),
            (".config/waybar/style.css", WAYBAR_STYLE),
        ],
        Some(DesktopShell::Quickshell) => &[(".config/quickshell/shell.qml", QUICKSHELL)],
        Some(DesktopShell::Eww) => &[
            (".config/eww/eww.yuck", EWW),
            (".config/eww/eww.scss", EWW_STYLE),
        ],
    }
}

/// Returns the command that starts the bar.
pub(super) fn bar_command(resolved: &Resolved) -> Option<&'static str> {
    let shell = resolved.config.shell.as_ref()?;
    match shell.desktop_shell? {
        DesktopShell::None => None,
        DesktopShell::Waybar => Some("waybar"),
        DesktopShell::Quickshell => Some("quickshell"),
        DesktopShell::Eww => Some("eww open bar"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn run(changes: &Value) -> Recorder {
        let runner = Recorder::default();
        configure(Chroot { runner: &runner }, &resolved(changes)).unwrap();
        runner
    }

    #[test]
    fn a_profile_belongs_to_each_user_and_becomes_their_shell() {
        let users = json!([{ "name": "ana" }, { "name": "rui", "login_shell": "fish" }]);
        let runner =
            run(&json!({ "users": { "accounts": users }, "shell": { "profile": "modern-zsh" } }));
        runner.find("--owner ana --group ana --mode 0644 -- /dev/stdin /home/ana/.zshrc");
        runner.find("--owner rui --group rui --mode 0644 -- /dev/stdin /home/rui/.zshrc");
        runner.find("usermod --shell /usr/bin/zsh -- ana");
        assert!(!runner.lines().concat().contains("-- rui"));
    }

    #[test]
    fn every_file_is_filled_in_completely() {
        for profile in ["minimal", "modern-zsh", "fish-friendly", "nushell"] {
            for bar in ["waybar", "quickshell", "eww"] {
                let runner = run(&json!({ "shell": { "profile": profile, "desktop_shell": bar } }));
                for command in runner.commands.borrow().iter() {
                    assert!(!command.has_input("{{"), "{command}");
                }
            }
        }
    }

    #[test]
    fn the_tools_have_each_distro_s_names() {
        let zsh = |distro: &str| {
            let changes = json!({
                "distro": { "name": distro },
                "shell": { "profile": "modern-zsh" },
            });
            run(&changes).find(".zshrc")
        };
        let arch = zsh("arch");
        assert!(arch.has_input("alias cat='bat "));
        assert!(arch.has_input("source /usr/share/zsh/plugins/zsh-autosuggestions/"));
        let alpine = zsh("alpine");
        assert!(alpine.has_input("alias cat='bat "));
        assert!(alpine.has_input("source /usr/share/zsh/plugins/zsh-autosuggestions/"));
        let debian = zsh("debian");
        assert!(debian.has_input("alias cat='batcat "));
        assert!(debian.has_input("source /usr/share/zsh-syntax-highlighting/"));
        let fedora = zsh("fedora");
        assert!(fedora.has_input("alias cat='bat "));
        assert!(fedora.has_input("source /usr/share/zsh-autosuggestions/"));
    }

    #[test]
    fn signing_in_on_alpine_reads_the_bash_settings() {
        let minimal = |distro: &str| {
            run(&json!({ "distro": { "name": distro }, "shell": { "profile": "minimal" } }))
        };
        let alpine = minimal("alpine");
        alpine.find("/home/ana/.bashrc");
        assert!(alpine.find(".bash_profile").has_input(". ~/.bashrc\n"));
        assert!(!minimal("debian").lines().concat().contains(".bash_profile"));
    }

    #[test]
    fn the_prompt_and_the_bar_use_the_theme() {
        let runner = run(&json!({
            "shell": { "profile": "fish-friendly", "desktop_shell": "waybar" },
            "themes": { "theme": "nord" },
        }));
        assert!(runner.find("starship.toml").has_input("blue = \"#81a1c1\""));
        assert!(
            runner
                .find("waybar/style.css")
                .has_input("background: #272c36")
        );
    }
}
