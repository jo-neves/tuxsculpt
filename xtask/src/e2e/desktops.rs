//! Installs desktops and graphics drivers in virtual machines, and checks that people can use them.

use std::{
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    AGREE, INSTALL_LIMIT, LABEL, PASSWORD, SHARED, USER, build, contains, folder, is_unmounted,
    new_disk, prepare, secrets, share_login, step,
    vm::{CONSOLE_PARAMETERS, Firmware, LOOKS_UP_NAMES, Setup, Vm, WAITS_FOR_TOR},
    write,
};

const LIVE: &str = "live-desktops";
/// Where images are built. It's a disk, because they don't fit in memory.
const IMAGES: &str = "desktop-images";
/// Desktops need this much. The disks only take up what's written to them.
const DISK_BYTES: u64 = 40 * 1024 * 1024 * 1024;
const MEMORY: &str = "5G";
/// How long a desktop gets to draw everything.
const DRAWING: Duration = Duration::from_secs(25);

/// A desktop to install and start.
struct Desktop {
    name: &'static str,
    distro: &'static str,
    config: Value,
    /// Makes the sign-in screen sign the user in, because nobody is there to type.
    sign_in: &'static str,
    /// The program that draws the desktop.
    process: &'static str,
    /// Commands that have to work on the installed system, as the user.
    checks: &'static [&'static str],
}

impl Desktop {
    /// Returns whether `OpenRC` starts it.
    fn has_openrc(&self) -> bool {
        self.distro == "alpine" || self.config["init"] == "openrc"
    }
}

/// Returns every desktop the tests install.
fn desktops() -> Vec<Desktop> {
    [
        arch(),
        debian(),
        ubuntu_and_fedora(),
        presets_on_arch_and_fedora(),
        presets_on_ubuntu(),
        presets_on_debian(),
        alpine(),
        alpine_x11(),
        gentoo(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Desktops on Arch.
fn arch() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "kde",
            distro: "arch",
            config: json!({
                "extends": "manjaro-kde-like",
                "apps": { "custom": { "aur": ["downgrade"] }, "catalog": ["neovim"] },
                "themes": { "theme": "catppuccin", "flavor": "mocha" },
                "dotfiles": {
                    "repo": "https://github.com/mathiasbynens/dotfiles",
                    "method": "copy",
                    "user": USER,
                },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "pacman -Q paru downgrade",
                "test \"$(getent passwd plantedana | cut -d: -f7)\" = /usr/bin/zsh",
                "zsh -i -c 'whence -w prompt_starship_precmd && alias ls' | grep eza",
                "grep -x ColorScheme=Tuxsculpt ~/.config/kdeglobals",
                "grep tuxsculpt.svg ~/.config/plasma-org.kde.plasma.desktop-appletsrc && ! test -e ~/.config/autostart/tuxsculpt-theme.desktop",
                // From the dotfiles.
                "test -f ~/.aliases",
                "flatpak remotes --system | grep flathub",
                "grep -q 'LayoutList=pt,us' /etc/xdg/kxkbrc",
                "nvim --headless '+lua io.write(string.format(\"%06x\", vim.api.nvim_get_hl(0, {name=\"Normal\"}).bg))' +qa 2>&1 | grep 1e1e2e",
            ],
        },
        Desktop {
            name: "gnome",
            distro: "arch",
            config: json!({
                "distro": { "name": "arch" },
                "network": { "manager": "networkmanager" },
                "graphics": { "policy": "auto", "lib32": true },
                "audio": { "server": "pipewire", "pro_audio": true },
                "desktop": { "environments": ["gnome"] },
                "shell": { "profile": "fish-friendly" },
                "themes": { "theme": "nord" },
                "fonts": { "families": ["noto"], "rendering": { "hinting": "slight", "subpixel": "rgb" } },
                "apps": { "custom": { "flatpak": ["org.gnome.clocks"] } },
            }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm/custom.conf",
            process: "gnome-shell",
            checks: &[
                "pacman -Q lib32-mesa",
                "flatpak info --system org.gnome.clocks",
                "id -nG | grep -w realtime",
                "fish -i -c 'functions -q fish_prompt; and alias' | grep eza",
                "gsettings get org.gnome.desktop.interface color-scheme | grep prefer-dark",
                "fc-match --verbose sans | grep 'hintstyle: 1'",
            ],
        },
        Desktop {
            name: "hyprland",
            distro: "arch",
            config: json!({ "extends": "omarchy-like" }),
            sign_in: "rm -f /run/greetd.run; printf '\\n[initial_session]\\ncommand = \"start-hyprland\"\\nuser = \"plantedana\"\\n' >> /etc/greetd/config.toml",
            process: "Hyprland",
            checks: &[
                "pacman -Q yay",
                "pgrep -x waybar && pgrep -x swaybg",
                "hyprctl -i 0 getoption input:kb_layout | grep pt,us",
                "test -f ~/.config/nvim/lua/config/lazy.lua && ! test -e ~/.config/nvim/.git",
            ],
        },
    ]
}

/// Desktops on Debian. Its packages, paths and users differ from Arch's, and so do Ubuntu's and
/// Fedora's.
fn debian() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "debian-kde",
            distro: "debian",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["kde"], "display_manager": "sddm" },
                "shell": { "profile": "modern-zsh" },
                "themes": { "theme": "catppuccin", "flavor": "mocha" },
                "apps": { "catalog": ["neovim"] },
                "dotfiles": {
                    "repo": "https://github.com/mathiasbynens/dotfiles",
                    "method": "copy",
                    "user": USER,
                },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "dpkg -s kde-plasma-desktop sddm-theme-breeze",
                "grep -qx Current=breeze /etc/sddm.conf.d/10-tuxsculpt.conf",
                "getent passwd plantedana | cut -d: -f7 | grep '/zsh$'",
                "zsh -i -c 'whence -w prompt_starship_precmd && alias ls' | grep eza",
                "zsh -i -c 'alias cat' | grep batcat",
                "grep -x ColorScheme=Tuxsculpt ~/.config/kdeglobals",
                "grep tuxsculpt.svg ~/.config/plasma-org.kde.plasma.desktop-appletsrc && ! test -e ~/.config/autostart/tuxsculpt-theme.desktop",
                "test -f ~/.aliases",
                "grep -q 'LayoutList=pt,us' /etc/xdg/kxkbrc",
                "nvim --headless '+lua io.write(string.format(\"%06x\", vim.api.nvim_get_hl(0, {name=\"Normal\"}).bg))' +qa 2>&1 | grep 1e1e2e",
            ],
        },
        Desktop {
            name: "debian-i3",
            distro: "debian",
            config: json!({
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["i3"], "display_manager": "greetd" },
            }),
            // tuigreet starts X11 desktops the same way.
            sign_in: "rm -f /run/greetd.run; printf '\\n[initial_session]\\ncommand = \"startx /usr/bin/env i3\"\\nuser = \"plantedana\"\\n' >> /etc/greetd/config.toml",
            process: "i3",
            checks: &[
                "dpkg -s greetd tuigreet i3-wm xinit",
                "test \"$(stat -c %U /var/cache/tuigreet)\" = _greetd",
            ],
        },
    ]
}

/// Desktops on Ubuntu and Fedora.
fn ubuntu_and_fedora() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "ubuntu-gnome",
            distro: "ubuntu",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire", "pro_audio": true },
                "desktop": { "environments": ["gnome"], "display_manager": "gdm" },
                "shell": { "profile": "fish-friendly" },
                "themes": { "theme": "nord" },
                "fonts": { "families": ["noto"], "rendering": { "hinting": "slight", "subpixel": "rgb" } },
                "apps": { "custom": { "flatpak": ["org.gnome.clocks"] } },
            }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm3/custom.conf",
            process: "gnome-shell",
            checks: &[
                "dpkg -s gnome-core gdm3",
                "flatpak info --system org.gnome.clocks",
                "id -nG | grep -w pipewire",
                "fish -i -c 'functions -q fish_prompt; and alias' | grep eza",
                "fish -i -c alias | grep batcat",
                "gsettings get org.gnome.desktop.interface color-scheme | grep prefer-dark",
                "fc-match --verbose sans | grep 'hintstyle: 1'",
            ],
        },
        Desktop {
            name: "fedora-kde",
            distro: "fedora",
            config: json!({
                "extends": "fedora-kde",
                "apps": { "catalog": ["firefox", "neovim"] },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "rpm -q plasma-desktop sddm-breeze firefox neovim",
                "grep -qx Current=breeze /etc/sddm.conf.d/10-tuxsculpt.conf",
                "test \"$(getenforce)\" = Enforcing",
                "systemctl is-active firewalld",
                "flatpak remotes --system | grep flathub",
                "lpstat -r | grep 'is running'",
                "sudo firewall-cmd --list-rich-rules | grep mdns",
            ],
        },
        Desktop {
            name: "fedora-sway",
            distro: "fedora",
            config: json!({
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["sway"], "display_manager": "greetd" },
                "shell": { "desktop_shell": "waybar" },
                "themes": { "theme": "tokyo-night" },
            }),
            sign_in: "rm -f /run/greetd.run; printf '\\n[initial_session]\\ncommand = \"sway\"\\nuser = \"plantedana\"\\n' >> /etc/greetd/config.toml",
            process: "sway",
            checks: &[
                "rpm -q greetd tuigreet sway mate-polkit",
                "test \"$(stat -c %U /var/cache/tuigreet)\" = greetd",
                "pgrep -f polkit-mate-authentication-agent-1 && pgrep -x waybar",
                // Sway's own wallpaper would hide it.
                "test \"$(pgrep -x swaybg | wc -l)\" = 1 && pgrep -f 'swaybg.*tuxsculpt.svg'",
                "SWAYSOCK=\"$(ls /run/user/$(id -u)/sway-ipc.*.sock)\" swaymsg -t get_inputs | grep Portuguese",
            ],
        },
    ]
}

/// The presets that no other desktop here starts from. Those of servers are tested with the servers.
fn presets_on_arch_and_fedora() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "endeavouros-like",
            distro: "arch",
            config: json!({ "extends": "endeavouros-like" }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &["sudo pacman -Syu --noconfirm"],
        },
        Desktop {
            name: "cachyos-like",
            distro: "arch",
            config: json!({ "extends": "cachyos-like" }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "uname -r | grep cachyos",
                "pacman -Q cachyos-settings steam gamemode mangohud lib32-mesa",
                "test -f /usr/share/steam/compatibilitytools.d/tuxsculpt-proton-ge/compatibilitytool.vdf",
                "sudo ufw status | grep 'Status: active'",
                "sudo pacman -Syu --noconfirm",
            ],
        },
        Desktop {
            name: "fedora-workstation",
            distro: "fedora",
            config: json!({ "extends": "fedora-workstation", "config_management": { "nix": { "install": true, "home_manager": true } } }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm/custom.conf",
            process: "gnome-shell",
            checks: &[
                "rpm -q firefox nautilus ptyxis",
                "test \"$(getenforce)\" = Enforcing",
                "sudo firewall-cmd --list-rich-rules | grep mdns",
                "flatpak remotes --system | grep flathub",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
                "nix store info",
                "~/.nix-profile/bin/home-manager generations | grep -w id",
            ],
        },
    ]
}

/// The same on Ubuntu.
fn presets_on_ubuntu() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "ubuntu-desktop",
            distro: "ubuntu",
            config: json!({ "extends": "ubuntu-desktop" }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm3/custom.conf",
            process: "gnome-shell",
            checks: &[
                "gsettings get org.gnome.desktop.interface gtk-theme | grep Yaru",
                "! dpkg -s snapd",
                "flatpak info --system org.mozilla.firefox",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
                "systemctl is-enabled unattended-upgrades",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
            ],
        },
        Desktop {
            name: "kubuntu-like",
            distro: "ubuntu",
            config: json!({ "extends": "kubuntu-like" }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "dpkg -s dolphin konsole",
                "flatpak info --system org.mozilla.firefox",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
                "systemctl is-enabled unattended-upgrades",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
            ],
        },
        Desktop {
            name: "mint-cinnamon",
            distro: "ubuntu",
            config: json!({ "extends": "linuxmint-cinnamon-like" }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=cinnamon/' /etc/lightdm/lightdm.conf",
            process: "cinnamon",
            checks: &[
                "dpkg -s mint-themes slick-greeter gnome-terminal",
                "gsettings get org.cinnamon.desktop.interface gtk-theme | grep Mint-Y-Aqua",
                "gsettings get org.cinnamon.theme name | grep Mint-Y-Dark-Aqua",
                "grep Mint-Y-Aqua /etc/lightdm/slick-greeter.conf",
                "sudo timeshift --create --scripted --comments e2e",
                "sudo timeshift --list | grep e2e",
                "systemctl is-active cron && test -f /etc/cron.d/timeshift-hourly",
                "flatpak info --system org.mozilla.firefox",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
                "! dpkg -s snapd",
            ],
        },
        Desktop {
            name: "popos-like",
            distro: "ubuntu",
            config: json!({ "extends": "popos-like", "boot": { "loader": "systemd-boot" } }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm3/custom.conf",
            process: "cosmic-comp",
            checks: &[
                "pgrep -x cosmic-panel",
                "apt-cache policy systemd | grep -A1 '\\*\\*\\*' | grep ubuntu.com",
                "sudo bootctl status | grep -i 'product: systemd-boot'",
                "! dpkg -s snapd",
                "flatpak info --system org.mozilla.firefox",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
            ],
        },
    ]
}

/// The same on Debian.
fn presets_on_debian() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "lmde-like",
            distro: "debian",
            config: json!({ "extends": "lmde-like" }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=cinnamon/' /etc/lightdm/lightdm.conf",
            process: "cinnamon",
            checks: &[
                "dpkg -s mint-themes slick-greeter gnome-terminal",
                "gsettings get org.cinnamon.desktop.interface gtk-theme | grep Mint-Y-Aqua",
                "gsettings get org.cinnamon.theme name | grep Mint-Y-Dark-Aqua",
                "grep Mint-Y-Aqua /etc/lightdm/slick-greeter.conf",
                "sudo timeshift --create --scripted --comments e2e",
                "sudo timeshift --list | grep e2e",
                "systemctl is-active cron && test -f /etc/cron.d/timeshift-hourly",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
                "lpstat -r | grep 'is running'",
                "systemctl is-active avahi-daemon",
                "grep '^hosts:.*mdns' /etc/nsswitch.conf",
            ],
        },
        Desktop {
            name: "debian-xfce",
            distro: "debian",
            config: json!({ "extends": "debian-xfce" }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=xfce/' /etc/lightdm/lightdm.conf",
            process: "xfce4-panel",
            checks: &[
                "dpkg -s xfce4-terminal firefox-esr",
                "sudo ufw status | grep 'Status: active'",
                "sudo aa-status --enabled",
            ],
        },
        Desktop {
            name: "privacy-tor",
            distro: "debian",
            config: json!({ "extends": "privacy-tor" }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=xfce/' /etc/lightdm/lightdm.conf",
            process: "xfce4-panel",
            checks: &[
                // Updates go through Tor too.
                "sudo apt-get update && sudo apt-get install --yes curl",
                WAITS_FOR_TOR,
                "su - amnesic -c true < /dev/null",
                "curl --silent --max-time 60 https://check.torproject.org/api/ip | grep '\"IsTor\":true'",
                "! ping -c 1 -W 3 9.9.9.9",
                "cat /proc/sys/kernel/hostname | grep '^desktop-'",
                "sudo aa-status --enabled",
                "! sudo find /var/log/journal -name '*.journal*' | grep .",
                // A real session, as when they sign in.
                "sudo systemd-run --quiet --wait --pipe --property PAMName=login --uid amnesic findmnt /home/amnesic | grep tmpfs",
            ],
        },
        Desktop {
            name: "gaming",
            distro: "debian",
            config: json!({
                "extends": "gaming",
                "distro": { "name": "debian" },
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["xfce"], "display_manager": "lightdm" },
            }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=xfce/' /etc/lightdm/lightdm.conf",
            process: "xfce4-panel",
            checks: &[
                "dpkg -s steam-installer steam-devices gamemode mangohud libgl1-mesa-dri:i386",
                "test -f /usr/share/steam/compatibilitytools.d/tuxsculpt-proton-ge/compatibilitytool.vdf",
                "gamemoded --version",
            ],
        },
    ]
}

/// Desktops on Alpine, which has no systemd to start the session, its message bus and sound.
fn alpine() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "alpine-kde",
            distro: "alpine",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["kde"], "display_manager": "sddm" },
                "shell": { "profile": "modern-zsh" },
                "themes": { "theme": "catppuccin", "flavor": "mocha" },
                // The checks run in Bash, which zsh doesn't bring on Alpine.
                "apps": { "catalog": ["neovim", "lazyvim"], "custom": { "apk": ["bash"] } },
                "dotfiles": {
                    "repo": "https://github.com/mathiasbynens/dotfiles",
                    "method": "copy",
                    "user": USER,
                },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "getent passwd plantedana | cut -d: -f7 | grep -x /bin/zsh",
                "zsh -i -c 'whence -w prompt_starship_precmd && alias ls' | grep eza",
                "grep -x ColorScheme=Tuxsculpt ~/.config/kdeglobals",
                "grep tuxsculpt.svg ~/.config/plasma-org.kde.plasma.desktop-appletsrc && ! test -e ~/.config/autostart/tuxsculpt-theme.desktop",
                "test -f ~/.aliases",
                "test -f ~/.config/nvim/lua/config/lazy.lua && ! test -e ~/.config/nvim/.git",
            ],
        },
        Desktop {
            name: "alpine-gnome",
            distro: "alpine",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire", "pro_audio": true },
                "desktop": { "environments": ["gnome"], "display_manager": "gdm" },
                "shell": { "profile": "fish-friendly" },
                "themes": { "theme": "nord" },
                "apps": { "custom": { "apk": ["bash"] } },
            }),
            sign_in: "printf '[daemon]\\nAutomaticLoginEnable=True\\nAutomaticLogin=plantedana\\n' > /etc/gdm/custom.conf",
            process: "gnome-shell",
            checks: &[
                "id -nG | grep -w pipewire",
                "fish -i -c 'functions -q fish_prompt; and alias' | grep eza",
                "gsettings get org.gnome.desktop.interface color-scheme | grep prefer-dark",
            ],
        },
        Desktop {
            name: "alpine-sway",
            distro: "alpine",
            config: json!({
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["sway"], "display_manager": "greetd" },
                "shell": { "desktop_shell": "waybar" },
                "themes": { "theme": "tokyo-night" },
            }),
            // tuigreet starts it the same way.
            sign_in: "rm -f /run/greetd.run; printf '\\n[initial_session]\\ncommand = \"dbus-run-session sway\"\\nuser = \"plantedana\"\\n' >> /etc/greetd/config.toml",
            process: "sway",
            checks: &[
                "test \"$(stat -c %U /var/cache/tuigreet)\" = greetd",
                "pgrep -f polkit-mate-authentication-agent-1 && pgrep -x waybar",
                // Sway's own wallpaper would hide it.
                "test \"$(pgrep -x swaybg | wc -l)\" = 1 && pgrep -f 'swaybg.*tuxsculpt.svg'",
                "SWAYSOCK=\"$(ls /run/user/$(id -u)/sway-ipc.*.sock)\" swaymsg -t get_inputs | grep Portuguese",
            ],
        },
    ]
}

/// Desktops on Gentoo, one with each init.
fn gentoo() -> Vec<Desktop> {
    let licenses = json!({ "accept_licenses": ["@BINARY-REDISTRIBUTABLE"] });
    vec![
        Desktop {
            name: "gentoo-kde",
            distro: "gentoo",
            config: json!({
                "init": "openrc",
                "gentoo": licenses,
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["kde"], "display_manager": "sddm" },
                "shell": { "profile": "fish-friendly" },
                "themes": { "theme": "catppuccin", "flavor": "mocha" },
                "apps": { "catalog": ["neovim"] },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=plasma\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "plasmashell",
            checks: &[
                "getent passwd plantedana | cut -d: -f7 | grep -x /usr/bin/fish",
                "fish -i -c 'functions -q fish_prompt; and alias' | grep eza",
                "grep -x ColorScheme=Tuxsculpt ~/.config/kdeglobals",
                "grep tuxsculpt.svg ~/.config/plasma-org.kde.plasma.desktop-appletsrc && ! test -e ~/.config/autostart/tuxsculpt-theme.desktop",
                "nvim --headless '+lua io.write(string.format(\"%06x\", vim.api.nvim_get_hl(0, {name=\"Normal\"}).bg))' +qa 2>&1 | grep 1e1e2e",
            ],
        },
        Desktop {
            name: "gentoo-sway",
            distro: "gentoo",
            config: json!({
                "init": "systemd",
                "gentoo": licenses,
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["sway"], "display_manager": "greetd" },
                "shell": { "desktop_shell": "waybar" },
                "themes": { "theme": "tokyo-night" },
            }),
            sign_in: "rm -f /run/greetd.run; printf '\\n[initial_session]\\ncommand = \"sway\"\\nuser = \"plantedana\"\\n' >> /etc/greetd/config.toml",
            process: "sway",
            checks: &[
                "pgrep -f polkit-mate-authentication-agent-1 && pgrep -x waybar",
                "test \"$(pgrep -x swaybg | wc -l)\" = 1 && pgrep -f 'swaybg.*tuxsculpt.svg'",
                "SWAYSOCK=\"$(ls /run/user/$(id -u)/sway-ipc.*.sock)\" swaymsg -t get_inputs | grep Portuguese",
            ],
        },
    ]
}

/// The Alpine desktops that start an X11 session.
fn alpine_x11() -> Vec<Desktop> {
    vec![
        Desktop {
            name: "alpine-xfce",
            distro: "alpine",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["xfce"], "display_manager": "lightdm" },
                "fonts": { "families": ["noto"], "rendering": { "hinting": "slight", "subpixel": "rgb" } },
                "apps": { "custom": { "flatpak": ["org.gnome.clocks"] } },
            }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=xfce/' /etc/lightdm/lightdm.conf",
            process: "xfce4-panel",
            checks: &[
                "flatpak info --system org.gnome.clocks",
                "fc-match --verbose sans | grep 'hintstyle: 1'",
            ],
        },
        Desktop {
            name: "alpine-lxqt",
            distro: "alpine",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["lxqt"], "display_manager": "sddm" },
                "themes": { "theme": "nord" },
            }),
            sign_in: "mkdir -p /etc/sddm.conf.d && printf '[Autologin]\\nUser=plantedana\\nSession=lxqt\\n' > /etc/sddm.conf.d/e2e.conf",
            process: "lxqt-panel",
            checks: &[
                "pgrep -x openbox",
                "pgrep -x lxqt-policykit-", // Linux shortens names to 15 characters.
                "test -d /usr/share/icons/breeze",
            ],
        },
        Desktop {
            name: "alpine-mate",
            distro: "alpine",
            config: json!({
                "network": { "manager": "networkmanager" },
                "audio": { "server": "pipewire" },
                "desktop": { "environments": ["mate"], "display_manager": "lightdm" },
                "themes": { "theme": "nord" },
            }),
            sign_in: "sed -i 's/^#*autologin-user=.*/autologin-user=plantedana/; s/^#*autologin-session=.*/autologin-session=mate/' /etc/lightdm/lightdm.conf",
            process: "mate-panel",
            checks: &[
                "pgrep -x marco",
                "pgrep -f polkit-mate-authentication-agent-1",
            ],
        },
    ]
}

/// Returns a desktop's config, with what every installed system needs to be checked.
fn config_for(desktop: &Desktop) -> Value {
    let mut config = desktop.config.clone();
    let default = if desktop.distro == "arch" {
        "systemd-boot"
    } else {
        "grub"
    };
    let loader = desktop.config["boot"]["loader"].as_str().unwrap_or(default);
    // Alpine's own shell doesn't tell the console when it's ready.
    let has_profile = !desktop.config["shell"]["profile"].is_null();
    let shell = (desktop.distro == "alpine" && !has_profile).then_some("bash");
    let common = json!({
        "distro": { "name": desktop.distro },
        "disk": { "target": format!("/dev/disk/by-id/virtio-{}", desktop.name) },
        "boot": {
            "loader": loader,
            "timeout_seconds": 1,
            "kernel_parameters": CONSOLE_PARAMETERS,
        },
        "locale": { "language": "en_US", "timezone": "UTC", "keyboard_layouts": ["pt", "us"] },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
            "login_shell": shell,
        }] },
    });
    for (section, value) in common.as_object().into_iter().flatten() {
        config[section] = match (&config[section], value) {
            (Value::Object(own), Value::Object(added)) => own
                .iter()
                .chain(added)
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            _ => value.clone(),
        };
    }
    config
}

/// Kernels to install NVIDIA's driver for, and the package its module comes from. Arch has no
/// compiled module for the last one.
const NVIDIA_KERNELS: [(&str, &str); 3] = [
    ("default", "nvidia-open"),
    ("lts", "nvidia-open-lts"),
    ("zen", "nvidia-open-dkms"),
];

/// NVIDIA's driver can't run here, but the new system's kernel has to have it. It's for a disk
/// image, because this computer has no such card.
fn nvidia(kernel: &str) -> Value {
    json!({
        "distro": { "name": "arch" },
        "kernel": { "variant": kernel },
        "disk": {
            "target": "image",
            "image": { "path": format!("/root/images/nvidia-{kernel}.raw"), "format": "raw", "size": "12G" },
        },
        "graphics": {
            "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }],
            "video_acceleration": true,
            "hybrid": "offload",
        },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
        }] },
    })
}

/// Refuses a misspelled name, which would otherwise check nothing and report success.
fn known(names: &[&str]) -> Result<(), String> {
    let desktops = desktops();
    let unknown = names
        .iter()
        .find(|&&name| name != "nvidia" && !desktops.iter().any(|desktop| desktop.name == name));
    unknown.map_or(Ok(()), |name| {
        Err(format!("There's no desktop named \"{name}\"."))
    })
}

/// Returns whether `name` was asked for. No names means everything.
fn is_chosen(name: &str, names: &[&str]) -> bool {
    names.is_empty() || names.contains(&name)
}

/// Returns the path of a machine's disk.
fn disk(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}.img"))
}

/// Installs the desktops in `names`, or all of them, and checks them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    known(names)?;
    let root = folder();
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared)
        .map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    share_login(&shared)?;
    let desktops = desktops();
    let chosen = || {
        desktops
            .iter()
            .filter(|desktop| is_chosen(desktop.name, names))
    };
    for desktop in chosen() {
        let config = format!("{:#}\n", config_for(desktop));
        write(&shared.join(format!("{}.json", desktop.name)), &config)?;
        new_disk(&disk(&root, desktop.name), DISK_BYTES)?;
    }
    for (kernel, _) in NVIDIA_KERNELS {
        let config = format!("{:#}\n", nvidia(kernel));
        write(&shared.join(format!("nvidia-{kernel}.json")), &config)?;
    }
    if is_chosen("nvidia", names) {
        let images = disk(&root, IMAGES);
        new_disk(&images, DISK_BYTES)?;
        let mut live = start_live(&root, iso, &shared, LIVE, &[images])?;
        live.run(&format!(
            "mkfs.ext4 -q /dev/disk/by-id/virtio-{IMAGES} && mkdir -p images && \
             mount /dev/disk/by-id/virtio-{IMAGES} images && test -d {SHARED}"
        ))?;
        for (kernel, package) in NVIDIA_KERNELS {
            install(&mut live, &format!("nvidia-{kernel}"))?;
            let log = "/run/tuxsculpt/tuxsculpt.log";
            live.run(&format!("grep -q 'pacman --sync .* {package} ' {log}"))?;
            live.run(&format!(
                "grep 'modinfo -k .* --field filename nvidia' {log} | grep -q 'exit status: 0'"
            ))?;
        }
        live.run("umount images")?;
        live.power_off()?;
    }
    // Each desktop gets its own computer. In a shared one, a second install of the same distro
    // would replace the first one's boot entry, and the first would only start from its fallback
    // copy, so its own entry would go unchecked.
    for desktop in chosen() {
        let name = desktop.name;
        let disks = [disk(&root, name)];
        let mut live = start_live(&root, iso, &shared, &live_name(name), &disks)?;
        install(&mut live, name)?;
        live.power_off()?;
    }
    check(names)
}

/// Returns the name of the live system that installs a desktop, whose boot entries it keeps.
fn live_name(desktop: &str) -> String {
    format!("{LIVE}-{desktop}")
}

/// Starts the live system with `disks`, and readies it to install.
fn start_live(
    root: &Path,
    iso: &Path,
    shared: &Path,
    name: &str,
    disks: &[PathBuf],
) -> Result<Vm, String> {
    let setup = Setup {
        name,
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: Some(iso),
        network_start: None,
        shared: Some((shared, LABEL)),
        disks,
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        has_graphics: false,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    };
    step("Starting the live system");
    let mut live = Vm::start(root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    Ok(live)
}

/// Installs the config `name`, and checks that nothing is left mounted.
fn install(live: &mut Vm, name: &str) -> Result<(), String> {
    step(&format!("Installing: {name}"));
    // The other distros need debootstrap or dnf, which the live system doesn't have.
    let command = format!(
        "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
        secrets()
    );
    let result = live.run_within(&command, INSTALL_LIMIT);
    // The folder is a read-only copy, so this goes to the console's log instead.
    if result.is_err() {
        // Keeps the install's own error if the log can't be read either.
        if let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log") {
            step(&log);
        }
    }
    result?;
    is_unmounted(live)
}

/// Starts the desktops that the last run installed, and checks them.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    known(names)?;
    let root = folder();
    for desktop in desktops()
        .iter()
        .filter(|desktop| is_chosen(desktop.name, names))
    {
        starts(&root, desktop)?;
    }
    Ok("Every desktop works.".to_owned())
}

/// Starts an installed desktop, signs in and runs its checks.
fn starts(root: &Path, desktop: &Desktop) -> Result<(), String> {
    let name = desktop.name;
    step(&format!("Checking the installed desktop: {name}"));
    let setup = Setup {
        name: &format!("start-{name}"),
        firmware: Firmware::Uefi,
        same_computer_as: Some(&live_name(name)),
        iso: None,
        network_start: None,
        shared: None,
        usb_stick: None,
        usb_disk: None,
        has_sata: false,
        disks: &[disk(root, name)],
        has_graphics: true,
        saves_traffic: false,
        tpm2: None,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let result = signs_in(root, &mut vm, desktop);
    // The disk can't be read from here, so the reasons go to the console's log.
    let reasons = if desktop.has_openrc() {
        "sudo rc-status --all; sudo tail -n 150 /var/log/messages; ps -o user,pid,args | tail -n 60; \
         sudo tail -n 40 /var/log/Xorg.0.log /var/log/lightdm/lightdm.log /var/log/sddm.log 2>/dev/null || true"
    } else {
        "sudo systemctl status --no-pager --lines 40 display-manager; \
             sudo journalctl --boot --no-pager --priority warning | tail -n 80; \
             sudo journalctl --boot --no-pager _UID=$(id -u) | grep -v -e 'platform plugin' -e 'Available platform' -e audit | tail -n 150; \
             tail -n 40 ~/.local/share/xorg/Xorg.0.log 2>/dev/null || true"
    };
    if result.is_err()
        && let Ok(log) = vm.run(reasons)
    {
        step(&log);
    }
    result?;
    vm.power_off()
}

/// Checks the sign-in screen, signs in and runs the desktop's checks.
fn signs_in(root: &Path, vm: &mut Vm, desktop: &Desktop) -> Result<(), String> {
    let name = desktop.name;
    let has_openrc = desktop.has_openrc();
    let manager = desktop.config["desktop"]["display_manager"].as_str();
    // 1 service starts every sign-in screen on Gentoo.
    let manager = if desktop.distro == "gentoo" {
        "display-manager"
    } else {
        manager.unwrap_or_default()
    };
    if has_openrc {
        // Only root's `PATH` always has these programs.
        vm.run("sudo sh -ec 'for level in sysinit boot default; do rc-status $level; done' > services.txt")?;
        vm.run("grep started services.txt && ! grep -E 'stopped|crashed|inactive' services.txt")?;
        vm.run(&format!("sudo rc-service {manager} status"))?;
    } else {
        let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
        contains(&state, "running")?;
        vm.run("systemctl is-active graphical.target display-manager")?;
    }
    vm.run(LOOKS_UP_NAMES)?;
    thread::sleep(DRAWING);
    vm.screenshot(&root.join(format!("{name}-sign-in.png")))?;

    vm.run(&format!(
        "sudo sh -c \"{}\"",
        desktop.sign_in.replace('"', "\\\"")
    ))?;
    if has_openrc {
        // SDDM's service waits for its sign-in screen, which signing in automatically skips, and
        // then reports a failure. The desktop's own process shows whether it worked.
        vm.run(&format!("sudo rc-service {manager} restart || true"))?;
    } else {
        vm.run("sudo systemctl restart display-manager")?;
    }
    let process = desktop.process;
    vm.run(&format!(
        "timeout 120 sh -c 'until pgrep -u {USER} -x {process}; do sleep 1; done'"
    ))?;
    thread::sleep(DRAWING);
    vm.screenshot(&root.join(format!("{name}.png")))?;
    // It's still the same one, so it didn't crash and start again. After its name, the 20th value is
    // when it started, in hundredths of a second. BusyBox's `ps` can't show that.
    vm.run(&format!(
        "started=$(sed 's/.*) //' /proc/$(pgrep -u {USER} -x {process} | head -1)/stat | cut -d' ' -f20); \
         test $(($(cut -d. -f1 /proc/uptime) - started / 100)) -ge 20"
    ))?;
    if has_openrc {
        // Apps made for PulseAudio connect here.
        vm.run("pgrep -x wireplumber && test -S /run/user/$(id -u)/pulse/native")?;
        vm.run("loginctl list-sessions --no-legend | grep seat0")?;
    } else {
        vm.run("systemctl --user is-active pipewire.socket")?;
    }
    for check in desktop.checks {
        vm.run(check)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert!(known(&["kde", "nvidia"]).is_ok());
        assert!(known(&["kde2"]).is_err());
    }

    #[test]
    fn every_disk_can_be_found_by_its_name() {
        // The virtual disks cut longer names off.
        for desktop in desktops() {
            assert!(desktop.name.len() <= 20, "{}", desktop.name);
        }
    }

    #[test]
    fn every_preset_is_installed_somewhere() {
        let desktops = desktops();
        let used = |name: &str| {
            let used = |desktop: &Desktop| desktop.config["extends"] == name;
            desktops.iter().any(used) || crate::e2e::distros::uses_preset(name)
        };
        let missing: Vec<_> = tuxsculpt::config::layers::preset_names()
            .filter(|name| !used(name))
            .collect();
        assert_eq!(missing, [""; 0]);
    }

    #[test]
    fn every_config_is_a_valid_one() {
        for desktop in desktops() {
            let parsed: Result<tuxsculpt::config::Config, _> =
                serde_json::from_value(config_for(&desktop));
            assert!(parsed.is_ok(), "{}: {parsed:?}", desktop.name);
        }
    }

    #[test]
    fn shared_settings_keep_the_ones_of_each_desktop() {
        for desktop in desktops() {
            let config = config_for(&desktop);
            assert_eq!(config["users"]["accounts"][0]["name"], USER);
            assert_eq!(config["locale"]["keyboard_layouts"], json!(["pt", "us"]));
            assert_eq!(config["distro"]["name"], desktop.distro);
            // A null section removes a preset's, and stays.
            for (section, own) in desktop.config.as_object().unwrap() {
                assert_eq!(
                    config[section].is_null(),
                    own.is_null(),
                    "{}: {section}",
                    desktop.name
                );
            }
        }
    }
}
