//! Installs desktops and graphics drivers in virtual machines, and checks that people can use them.

use std::{
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    e2e::{
        AGREE, LABEL, PASSWORD, SHARED, USER, build, contains, folder, is_unmounted, new_disk,
        prepare, secrets, share_login, step, write,
    },
    vm::{Firmware, Setup, Vm},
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
    config: Value,
    /// Makes the sign-in screen sign the user in, because nobody is there to type.
    sign_in: &'static str,
    /// The program that draws the desktop.
    process: &'static str,
    /// Commands that have to work on the installed system, as the user.
    checks: &'static [&'static str],
}

fn desktops() -> [Desktop; 3] {
    [
        Desktop {
            name: "kde",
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
                "! test -e ~/.config/autostart/tuxsculpt-theme.desktop",
                // From the dotfiles.
                "test -f ~/.aliases",
                "flatpak remotes --system | grep flathub",
                "grep -q 'LayoutList=pt,us' /etc/xdg/kxkbrc",
                "nvim --headless '+lua io.write(string.format(\"%06x\", vim.api.nvim_get_hl(0, {name=\"Normal\"}).bg))' +qa 2>&1 | grep 1e1e2e",
            ],
        },
        Desktop {
            name: "gnome",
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

/// Returns a desktop's config, with what every installed system needs to be checked.
fn config_for(desktop: &Desktop) -> Value {
    let mut config = desktop.config.clone();
    let common = json!({
        "disk": { "target": format!("/dev/disk/by-id/virtio-{}", desktop.name) },
        "boot": {
            "loader": "systemd-boot",
            "timeout_seconds": 1,
            "kernel_parameters": ["console=tty0", "console=ttyS0"],
        },
        "locale": { "language": "en_US", "timezone": "UTC", "keyboard_layouts": ["pt", "us"] },
        "users": { "accounts": [{
            "name": USER,
            "admin": true,
            "password": { "secret": "e2e_user" },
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
    let mut disks = vec![disk(&root, IMAGES)];
    for desktop in chosen() {
        let config = format!("{:#}\n", config_for(desktop));
        write(&shared.join(format!("{}.json", desktop.name)), &config)?;
        disks.push(disk(&root, desktop.name));
    }
    for (kernel, _) in NVIDIA_KERNELS {
        let config = format!("{:#}\n", nvidia(kernel));
        write(&shared.join(format!("nvidia-{kernel}.json")), &config)?;
    }
    for disk in &disks {
        new_disk(disk, DISK_BYTES)?;
    }
    let setup = Setup {
        name: LIVE,
        firmware: Firmware::Uefi,
        same_computer_as: None,
        iso: Some(iso),
        shared: Some((&shared, LABEL)),
        disks: &disks,
        has_graphics: false,
        memory: MEMORY,
    };
    step("Starting the live system");
    let mut live = Vm::start(&root, &setup)?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    let install = |live: &mut Vm, name: &str| {
        step(&format!("Installing: {name}"));
        let result = live.run(&format!(
            "{} tuxsculpt apply -c {name}.json {AGREE}",
            secrets()
        ));
        // The folder is a read-only copy, so this goes to the console's log instead.
        if result.is_err() {
            live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
                .map(|log| step(&log))?;
        }
        result?;
        is_unmounted(live)
    };
    if is_chosen("nvidia", names) {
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
    }
    for desktop in chosen() {
        install(&mut live, desktop.name)?;
    }
    live.power_off()?;
    check(names)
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
        same_computer_as: Some(LIVE),
        iso: None,
        shared: None,
        disks: &[disk(root, name)],
        has_graphics: true,
        memory: MEMORY,
    };
    let mut vm = Vm::start(root, &setup)?;
    vm.log_in(USER, Some(PASSWORD))?;
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))?;
    let state = vm.run("sudo systemctl is-system-running --wait || systemctl --failed")?;
    contains(&state, "running")?;
    vm.run("systemctl is-active graphical.target display-manager")?;
    thread::sleep(DRAWING);
    vm.screenshot(&root.join(format!("{name}-sign-in.png")))?;

    vm.run(&format!(
        "sudo sh -c \"{}\"",
        desktop.sign_in.replace('"', "\\\"")
    ))?;
    vm.run("sudo systemctl restart display-manager")?;
    let process = desktop.process;
    vm.run(&format!(
        "timeout 120 sh -c 'until pgrep -u {USER} -x {process}; do sleep 1; done'"
    ))?;
    thread::sleep(DRAWING);
    vm.screenshot(&root.join(format!("{name}.png")))?;
    // It's still the same one, so it didn't crash and start again.
    vm.run(&format!(
        "test \"$(ps -o etimes= -p \"$(pgrep -u {USER} -x {process} | head -1)\")\" -ge 20"
    ))?;
    vm.run("systemctl --user is-active pipewire.socket")?;
    for check in desktop.checks {
        vm.run(check)?;
    }
    vm.power_off()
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
    fn shared_settings_keep_the_ones_of_each_desktop() {
        for desktop in desktops() {
            let config = config_for(&desktop);
            assert_eq!(config["users"]["accounts"][0]["name"], USER);
            assert_eq!(config["locale"]["keyboard_layouts"], json!(["pt", "us"]));
            for section in desktop.config.as_object().unwrap().keys() {
                assert!(!config[section].is_null(), "{}: {section}", desktop.name);
            }
        }
    }
}
