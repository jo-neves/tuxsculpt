# tuxsculpt

> **Status: early development.** You can check configs, see what an install would do, and install Arch, Debian, Ubuntu, Fedora, Alpine or Gentoo, with or without a desktop, to a disk or a disk image. Only try it on a virtual machine or a computer without data you need.

**Describe the Linux system you want. `tuxsculpt` installs it on Arch, Debian, Ubuntu, Fedora, Alpine or Gentoo, and helps you change it later.**

It isn't a distro: you get the real one, with its own packages and updates. One config format works for all 6, and you can review the plan before anything changes. It's like Terraform, but for the Linux system on your computer.

Use the interactive terminal wizard, or give it a JSON config for automation, CI/CD and AI agents. `tuxsculpt` is a single Rust program that runs on Linux, Windows and macOS.

## Why

Setting up Linux usually means juggling many tools: a partitioner, `cryptsetup`, `pacstrap`/`debootstrap`, a bootloader installer, dotfile managers and post-install scripts. `tuxsculpt` runs all of them for you. It installs any missing tools, runs them in the right order and reports progress in one place. You only use `tuxsculpt`.

## Features (planned)

- **6 base distros:** Arch, Debian, Ubuntu, Fedora, Alpine, Gentoo.
- **Build your own system:** start small with Gentoo, and choose the init, C library, extra protection, features of each package, and whether to compile everything. See [Build your own](#build-your-own).
- **Everything configurable, everything optional:**
  - Kernel: precompiled (variant and version), or compiled from source with your own config and patches.
  - Init system: systemd, OpenRC, runit, s6 or dinit, where the distro supports it.
  - Filesystem, encryption, bootloader.
  - Graphics drivers: open-source (Mesa, Nouveau) or NVIDIA's own, chosen per GPU, with hybrid laptop support. NVIDIA's driver and Nouveau can't be mixed on one computer.
  - Hardware: monitors, keyboards, audio, network, printing.
  - Desktop or window manager: KDE Plasma, GNOME, Xfce, LXQt, Cinnamon, COSMIC, Hyprland, Sway, and more. Or none, for servers.
  - File manager: Dolphin, Nautilus, Nemo, Thunar, Sigma File Manager.
  - Shell, fonts, themes, security, gaming.
- **Apps:** browsers, office, editors (VS Code, Zed, Neovim with NvChad, LazyVim, LunarVim or AstroNvim, Neovide), terminals (WezTerm, Alacritty, Ghostty, Rio), Yazi, Zellij, Git with GitHub and GitLab tools, lazygit, lazydocker, Docker (Engine, Compose, Desktop), Kubernetes tools (kubectl, Helm, k9s, kind), OBS Studio, GIMP, Inkscape, Okular, Obsidian, Signal, Bitwarden, 1Password, and AI coding agents (OpenCode, Claude Code, Codex).
- **Git setup:** name, email, SSH key, commit signing and credential helper, ready on first login. See [Git](#git).
- **Programming environments:** Node.js, Bun, Deno, PHP with Laravel or Symfony, Python, Rust, Go, Java, Kotlin, Scala, Clojure, Elixir with Phoenix, .NET, OCaml, Zig, C/C++ (gcc and clang), Lua, Ruby, Haskell. Optional version management with mise (recommended), each language's own tool, or distro packages. See [programming environments](#programming-environments).
- **Presets:** start from a distro-like setup and customise it. Examples: Fedora KDE, Linux Mint, Pop!_OS, Manjaro KDE, Omarchy, CachyOS, servers, gaming, privacy.
- **No USB stick needed:** install from a running Linux, or straight from Windows or macOS.
- **Windows dual-boot:** safe shrink, existing EFI partition reused, Windows stays bootable.
- **Apple machines:** Intel Macs, including T2 models through t2linux, and Apple Silicon M1/M2 (M3 experimental) through Fedora Asahi Remix. macOS can stay installed alongside Linux.
- **Bootloaders:** GRUB by default; systemd-boot, Limine, rEFInd or EFI stub as options.
- **Encryption:** the whole disk with LUKS2, unlocked with a passphrase, TPM2 chip, FIDO2 key or a file on a USB stick, or only home folders.
- **Privacy:** optional Tor, from simply installing Tor Browser up to routing all traffic through Tor, Tails-style.
- **Dotfiles:** use your own repo (stow, chezmoi, yadm, or a plain copy), or a built-in shell profile and theme.
- **Manage mode:** run `tuxsculpt` again on an installed system to see and change its config, or undo a change. After a `tuxsculpt` update, it migrates the system's recorded config automatically, and shows you the changes first.
- **Rescue:** repair a system that doesn't start.
- **Keep your files:** reinstall without touching `/home`.
- **Several disks:** `/home` on a second disk, or RAID 0, 1 and 10. A mirror starts with either disk removed.
- **Agents and CI:** JSON output everywhere, no hidden prompts, stable exit codes, disk images, cloud-init and network boot.
- **Built-in explanations:** press `?` in the wizard, or run `tuxsculpt explain <option>`. Choices that can't be changed after install are marked with a warning.

## Presets

Start from one of these with `extends`, or in the wizard, and change what you like. Names that end in `-like` borrow the look and choices of another distro. They install its base distro, not that distro itself.

| Preset | What you get |
|---|---|
| `endeavouros-like`, `manjaro-kde-like` | Arch with KDE Plasma |
| `omarchy-like` | Arch with Hyprland |
| `cachyos-like` | Arch with KDE Plasma, Steam and CachyOS' kernel and settings |
| `fedora-workstation`, `fedora-kde` | Fedora with GNOME or KDE Plasma |
| `ubuntu-desktop`, `kubuntu-like` | Ubuntu with GNOME or KDE Plasma, without snap |
| `linuxmint-cinnamon-like` | Ubuntu 26.04 with Cinnamon, Mint's theme and Timeshift |
| `lmde-like` | The same on Debian 13 |
| `popos-like` | Ubuntu 26.04 with COSMIC |
| `debian-xfce` | Debian with Xfce |
| `debian-server`, `alpine-server` | A server with SSH and a firewall |
| `build-your-own` | Gentoo that starts small, to [build your own system](#build-your-own) |
| `gaming` | Steam, Proton-GE, GameMode and MangoHud, to combine with another preset or your own config |
| `dev-workstation` | Neovim, VS Code, Docker, Node.js, Python, Go, Rust and C/C++ with language servers, to combine with another preset or your own config |
| `privacy-tor` | Debian with Xfce, all traffic through Tor, and a user whose files are forgotten. Read [its limits](#privacy-and-tor) first |

- **Some packages come from the other distro's repo:** CachyOS' kernel, Mint's theme, and COSMIC from Pop!_OS. These repos only add what the base distro doesn't have.
- **`gaming` on Fedora** needs RPM Fusion: add `"package_management": { "third_party_repos": ["rpmfusion"] }`. It can't be used on Alpine, which doesn't have Steam, or on Gentoo, which doesn't package MangoHud.
- **Firefox on Ubuntu** comes from Flathub, because Ubuntu's own package installs a snap.
- **SSH on the server presets** accepts your password, but `root` can't sign in.

## Install

> There's no release yet. Until then, build it with `cargo install --locked --git https://github.com/jo-neves/tuxsculpt tuxsculpt`.

```sh
cargo binstall tuxsculpt   # or build it: cargo install --locked tuxsculpt
npx tuxsculpt              # with Node.js
uvx tuxsculpt              # with uv, or: pip install tuxsculpt
```

Or download it from [the releases](https://github.com/jo-neves/tuxsculpt/releases), for Linux, Windows and macOS, on x86-64 and ARM. The live ISO is there too.

**To check a download,** compare it with `checksums.txt`. That list is signed: `minisign -Vm checksums.txt -p src/release/release.pub`, with [the key from this repo](src/release/release.pub).

### What works on each OS

| | Linux | Windows | macOS |
|---|---|---|---|
| Wizard, `validate`, `plan`, `explain` | ✅ | ✅ | ✅ |
| `make-usb` (bootable USB with your config) | ✅ | ✅ | ✅ |
| `prepare-dualboot` (make room for Linux safely) | — | ✅ | ✅ |
| `apply`: install a system | ✅ (root) | ✅ (administrator) | ✅ (administrator) |
| `apply`: manage an installed system | ✅ (root) | ❌ | ❌ |

**From Windows**, pick how to install in the wizard:
- **Restart and install** (default): works on any internal disk, including the one Windows is on. Your PC restarts into the installer once.
- **Install with WSL2:** installs to a second internal disk while Windows keeps running.
- **USB stick:** run `tuxsculpt make-usb`, then start from it.

See [From Windows or macOS](#from-windows-or-macos) for how to do it.

**From macOS:**
- **Intel Macs:** `tuxsculpt` prepares the installer on your disk. Restart, hold Option (⌥) and pick "EFI Boot". Or use a USB stick.
- **Apple Silicon:** the Asahi installer runs from macOS. No USB stick needed.

**From Linux**, install to another disk or to free space without rebooting. To replace the system you're running, use a USB stick. `tuxsculpt` doesn't change partitions that are in use.

## Usage

These work today. They change nothing and need no root access, except that `report` needs it to read the logs of an install:

```sh
tuxsculpt                          # the wizard, when run in a terminal
tuxsculpt wizard --from my.json    # change a config in the wizard
tuxsculpt wizard --plain           # 1 question per line, for screen readers
tuxsculpt wizard --beginner        # keep help open, and list recommended choices first
tuxsculpt detect                   # this computer's hardware
tuxsculpt presets list
tuxsculpt catalog search editor --distro fedora
tuxsculpt explain audio.pro_audio  # what does this option do?
tuxsculpt validate -c my.json
tuxsculpt plan -c my.json          # show every step
tuxsculpt report -c my.json        # save a problem report
```

In the wizard, pick a preset or start from scratch, press `?` for help, and save with `s`. New to Linux? Press F3 for beginner mode: help stays open, and lists start with what we recommend. The last step shows what will happen. **Install** asks for passwords, then asks you to agree before anything changes. Run it with `sudo` to install.

Installing needs root access and a Linux live system, [tuxsculpt's toolbox](#ways-to-install), or a disk image as the target. So far it installs Arch, Debian, Ubuntu and Fedora with systemd, Debian servers with OpenRC or runit, Alpine with OpenRC, and [Gentoo](#build-your-own) with OpenRC or systemd, all with optional [disk encryption](#encrypt-the-disk). Debian without systemd has no desktops, sound, cloud-init or compressed swap in memory (zram) yet. Alpine can't use systemd-boot. Its desktops are KDE, GNOME, Xfce, LXQt, MATE and Sway, and it has no cloud-init yet. It can only be installed from a live system that packages `apk`, such as Arch or Fedora, or with the toolbox. Without `network.manager`, Alpine connects the first wired port (`eth0`) with DHCP, and Gentoo connects every wired port, with dhcpcd or, with systemd, systemd-networkd. Adding or removing `network.manager` later switches between them. A `password_hash` for Alpine has to be an older type, such as the one from `openssl passwd -6`, because Alpine can't check yescrypt. Arch, Debian, Ubuntu and Fedora can use GRUB or systemd-boot, except a Debian or Ubuntu disk image, which can't use systemd-boot: their package would add the image to the firmware of the computer that builds it. Limine works on all of them except Gentoo with UEFI, and with BIOS on Arch and Alpine. Debian needs systemd for it. Debian, Ubuntu and Fedora don't package Limine, so tuxsculpt downloads a fixed version from its project and only uses it if its checksum matches; updates of the system don't update it. Desktops, shells, themes and dotfiles work on all 6, with what each distro packages: Debian and Ubuntu have no Hyprland that tuxsculpt can set up, niri or river, and Fedora has no Hyprland. Debian 12 and Ubuntu 24.04 can't use the `modern-zsh` and `fish-friendly` profiles or greetd. Fedora can't use those profiles yet: it doesn't package Starship, and its install script isn't supported yet. NVIDIA's own driver and 32-bit graphics libraries work on Arch, Debian, Ubuntu and Fedora, and NVIDIA's driver on Gentoo with glibc. On Debian, RTX 20 to 40 cards get the closed kernel module, because Debian's open one doesn't compile. On Fedora, NVIDIA's driver comes from RPM Fusion, which you have to allow with `package_management.third_party_repos`. GPU computing works on the first 4, except oneAPI on Debian, which doesn't package Intel's driver for it. Fedora's CUDA only runs CUDA apps: Fedora doesn't package CUDA's compiler. Debian 12 and Ubuntu 24.04 don't package ROCm's OpenCL, so add `opencl` there to use Mesa's. On Debian, Ubuntu and Fedora, apps such as Docker, Chrome, Brave, VS Code, 1Password and Signal come from their vendors' own repos, and precompiled kernels from Debian's backports, XanMod, Liquorix and Fedora's kernel-vanilla. XanMod's kernel is built for each processor level: tuxsculpt installs the x86-64-v3 build where the processor runs it, and v2 on older processors or when the computer isn't known, such as for a disk image. Processors older than v2 can't use it. Each repo's key is downloaded while installing and only used if its fingerprint is one that tuxsculpt knows. If a repo's key has changed, the install stops at that step. tuxsculpt refuses anything else it can't install yet before it changes the disk.

```sh
export tuxsculpt_my_password='…'
tuxsculpt preflight -c my.json     # is this computer ready? next to Windows, run it with sudo
sudo --preserve-env tuxsculpt apply -c my.json --yes --i-understand-data-risk
```

- **Continue an install** that failed or was cancelled: run the same command with `--resume`. If the fix is to change the config, start again without it.
- **Nothing is asked.** If something is missing, such as a password, `apply` lists it and stops.
- **Combine configs:** repeat `-c`, or change 1 value with `--set kernel.variant=lts`. Later values win. A config can be a file, a preset, `-` for standard input, or an HTTPS address ending in `#sha256=<hash>`.
- **Plan for another computer:** run `tuxsculpt detect --json > pc.json` on it, then add `--hardware pc.json`. The report includes disk serial numbers.
- **Report a problem:** `tuxsculpt report` saves your config, the plan and your hardware to 1 archive, and replaces secrets and personal details with labels. It uploads nothing. Read the files before you share them. After a crash, `tuxsculpt` prints the exact command to run.
- **See what it does:** add `--verbose` to any command.
- **Use it from scripts and AI agents:** add `--json` to any command. See [AGENTS.md](AGENTS.md).

### Ways to install

The toolbox is a small Debian system with every program that installing any of the 6 distros needs. Each release has these files. Until the first one, build them yourself with `cargo xtask toolbox --release`, which needs [Podman](https://podman.io) and writes them to `target/toolbox`:

| File | What it's for |
|---|---|
| `tuxsculpt.iso` | Start a computer from a USB stick. The wizard opens by itself |
| `toolbox.squashfs` | Install to another disk from a running Linux |
| `toolbox-wsl.tar.gz` | Install to another disk from Windows, with WSL2 |
| `vmlinuz`, `initrd.img` | Start computers over the network, together with `toolbox.squashfs` |

Macs with a T2 chip need another ISO: `tuxsculpt-t2.iso`, or `cargo xtask toolbox --release --t2`, which writes it to `target/toolbox-t2`. It has t2linux's kernel, and only starts with Secure Boot off.

**From a USB stick,** which you can make on Linux, Windows and macOS. This erases the stick:

```sh
tuxsculpt make-usb                 # lists your USB sticks
sudo tuxsculpt make-usb -c my.json --device /dev/sdX --yes --i-understand-data-risk
```

It downloads the ISO, writes it and checks what was written. With `-c`, the wizard starts with your answers. Passwords stay out, so the wizard asks for them, unless you add `--include-secrets`. For a Mac with a T2 chip, add `--t2`, unless your config already has its kernel. Other programs that write ISO files work too, but can't add your config. In the boot menu, press `s` for speech and braille, or `b` for basic graphics if the screen stays black.

**From a running Linux,** to another disk. Nothing is installed on the system you're using:

```sh
sudo --preserve-env tuxsculpt apply -c my.json --via direct --yes --i-understand-data-risk
```

This downloads the toolbox of your version, about 700 MB, checks its signature, and keeps it in `/var/cache/tuxsculpt`. To use your own, add `--toolbox toolbox.squashfs`.

#### From Windows or macOS

**We've only tested this with Windows Server 2025 in a virtual machine, and not on a real computer or Mac yet.** Back up your files first.

Open the wizard with `tuxsculpt`, or use a config. In Windows, run it as an administrator, and in macOS with `sudo`:

```sh
tuxsculpt detect                   # the names of your disks
tuxsculpt plan -c my.json
tuxsculpt apply -c my.json --yes --i-understand-data-risk             # restart into the installer
tuxsculpt apply -c my.json --via wsl --yes --i-understand-data-risk   # to a second disk, in Windows
```

**Restarting into the installer:**

- It makes the partition of Windows or macOS about 1 GB smaller for the installer, and by `dual_boot.linux_size` for Linux. Then it says to restart. Nothing else changes before that.
- **In Windows,** only the next start uses the installer. If it doesn't start, the one after it is Windows again. Fast Startup is turned off, and BitLocker is paused until Windows starts again. It needs UEFI.
- **On an Intel Mac,** hold Option (⌥) while it starts, and choose "EFI Boot". With a T2 chip, first allow it in [Startup Security Utility](#on-a-mac).
- After the restart, it installs without questions, except for passwords and Wi-Fi. With `--include-secrets`, it doesn't ask for passwords either. They're then on the disk, unencrypted, until it installs.
- **Changed your mind?** `tuxsculpt prepare-dualboot --undo --yes` removes the installer and gives the room back.

**With WSL2:** run `wsl --install --no-distribution` first if you don't have it. It can't use USB disks, the disk that Windows is on, or ZFS. A new disk without partitions has to be initialized as GPT in Disk Management first.

**To only make room for Linux,** for example before you install from a USB stick: `tuxsculpt prepare-dualboot --linux-size 100G --yes --i-understand-data-risk`.

A config with files from your computer, such as a wallpaper, can't be installed this way, because the installer can't read them. Add them on the new system.

#### Over the network

**Without questions.** Start the kernel with iPXE, and give it the address of a config and its SHA-256 hash:

```text
#!ipxe
kernel http://192.0.2.1/vmlinuz initrd=initrd.img boot=live fetch=http://192.0.2.1/toolbox.squashfs tuxsculpt.config=https://example.com/server.json tuxsculpt.config_sha256=<hash> tuxsculpt.i_understand_data_risk
initrd http://192.0.2.1/initrd.img
boot
```

- The config's address has to be HTTPS. Without `tuxsculpt.i_understand_data_risk`, a disk with data is left alone. Configs that run your own scripts also need `tuxsculpt.allow_scripts`.
- Use `password_hash` in the config, because nobody is there to type a password. The computer restarts when it's done.
- Use a network you trust: the kernel and `toolbox.squashfs` are downloaded without a check.

**Secure Boot** can stay on while you install from the ISO. Debian, Ubuntu and Fedora also start with it on, with GRUB and the distro's own kernel, and NVIDIA's own driver only on Ubuntu. For everything else, `validate` says what isn't signed. Set `"boot": { "secure_boot": "none" }` to install it anyway, then turn Secure Boot off in the firmware settings before you start it.

### Repair a system that doesn't start

Start the ISO, or another Linux, and run:

```sh
sudo tuxsculpt rescue                                   # list the installed systems and their problems
sudo tuxsculpt rescue --fix bootloader --fix initramfs --yes
sudo tuxsculpt rescue --shell                           # repair it by hand
```

- Without `--fix` or `--shell`, nothing is changed.
- It finds a missing kernel, initramfs, bootloader or NVIDIA driver, and disks in `/etc/fstab` that aren't there. It also repairs systems that tuxsculpt didn't install, if they're Arch, Debian, Ubuntu, Fedora, Alpine or Gentoo with GRUB or systemd-boot.
- `--fix undo` undoes the last change, `--fix open-source-graphics` replaces NVIDIA's driver, and `--fix fallback-kernel` replaces a kernel compiled from source with the distro's own. They only work on systems that tuxsculpt installed.
- For an encrypted disk, set `tuxsculpt_disk_passphrase` and add `--preserve-env` after `sudo`. Systems on LVM aren't found yet, and RAID systems only when the live system started their arrays, which most do.
- With more than 1 system, choose one with `--system`, like `--system /dev/sda2`.

### Change an installed system

On a system that tuxsculpt installed, these need root access:

```sh
sudo tuxsculpt                     # the wizard, with this system's settings
sudo tuxsculpt status              # its config, and what changed outside tuxsculpt
sudo tuxsculpt plan -c new.json    # what a new config would change
sudo tuxsculpt apply -c new.json --yes
sudo tuxsculpt kernel rebuild --version 7.3.12 --yes   # for a kernel compiled from source
sudo tuxsculpt system-upgrade --yes   # to the distro's newest release, see below
sudo tuxsculpt undo --dry-run      # what undoing the last change would do
sudo tuxsculpt undo --yes          # add a number to go back further
sudo tuxsculpt forget --yes        # delete tuxsculpt's records, and nothing else
```

- **Give the whole config,** not only what's new: an app that's missing from it is removed. Start from the one in `status --json`. Applying the same config again changes nothing.
- **Some options need a reinstall:** the disk, encryption, distro (but not its release), init system and C library. The wizard shows them as fixed, and `apply` refuses to change them.
- **Risky changes,** such as another bootloader, also need `--allow-risky-changes`.
- **Files you edited stay as they are.** If a change has to replace one, it asks for `--overwrite-edited-files` first.
- **Your own setup is set aside.** Applying other dotfiles or another Neovim setup renames the folder that's there, such as `~/.config/nvim`, so that it ends in `.before-tuxsculpt`. A new user gets the Neovim setup that's there, and everyone else keeps theirs.
- **Users stay** when they're missing from the new config, and so do their files. Passwords change only when the config names a different one.
- **If a change stops halfway,** run it again with `--resume`, or go back with `tuxsculpt undo`.
- **Undo with a snapshot** needs btrfs and `snapshots.tool` set to `snapper`, on a distro with systemd. It brings back the system files, but not `/home`, `/root`, users or logs. Only the last change can use its snapshot, and only if no packages changed since.
- **Undo without a snapshot** removes what was added and installs what was removed. Packages may come back in a newer version, and data that a removed package deleted is gone. On Debian and Ubuntu, removed packages leave their settings in `/etc`.
- Services and kernels change at the next restart.

### Upgrade the distro

```sh
sudo tuxsculpt system-upgrade --dry-run     # to the newest release, and what would change
sudo tuxsculpt system-upgrade --yes         # or add --to 26.04
```

- It uses the distro's own tools: `apt` on Debian, `do-release-upgrade` on Ubuntu, `dnf system-upgrade` on Fedora and `apk` on Alpine. Arch and Gentoo have no releases, so there it updates every package.
- **Repos from vendors come along.** If one has nothing for the new release yet, the upgrade doesn't start. A repo that's not in the config anymore is turned off instead.
- **Fedora installs the upgrade during a restart.** Restart when it asks for it, then run `sudo tuxsculpt apply --resume --yes`. To cancel, run `sudo tuxsculpt undo --yes` before the restart.
- **Back up your files first.** Undoing an upgrade needs a snapshot, so without btrfs and Snapper there's no way back once packages are installed.
- Debian goes 1 release at a time, Fedora up to 2, and Ubuntu to the next release or from one long-term release to the next. Alpine can skip releases.
- A release that gets no more updates can't be changed in any other way, only upgraded. If Ubuntu already moved its packages to the server for old releases, the upgrade gets them from there. With your own `distro.mirrors`, it stops and tells you what to edit first.

### Update tuxsculpt

```sh
tuxsculpt self-update                       # add sudo if it's in a system folder
sudo tuxsculpt status --check-updates       # only checks
sudo tuxsculpt migrate --dry-run            # what the new version changes in this system
sudo tuxsculpt migrate --yes
```

- **`self-update`** checks the signature of the new version before it uses it. If cargo, npm, pip, pipx or uv installed tuxsculpt, it shows that tool's command instead.
- **After an update,** `apply` may ask you to run `migrate` first, for example because a package has a new name. The wizard shows the same steps when it opens. The old records are kept in `/var/lib/tuxsculpt/backups`, and `undo` works as for any change.
- An older tuxsculpt refuses a system that a newer one changed.
- tuxsculpt never checks for updates by itself, and sends nothing about you.

Not possible yet: repairing what changed outside tuxsculpt, undoing a change with Timeshift, and btrfs snapshots next to a swap file.

### Ansible and Nix

`config_management` sets up tools that keep managing the system after the install. For example, `"ansible": { "install": true, "scaffold": true }` or `"nix": { "install": true, "home_manager": true }`.

- **Ansible:** `scaffold` writes a playbook with your packages, apps and services to `~/ansible`, for each administrator. AUR packages, downloaded releases and commands from `post_install` aren't in it.
- **Nix:** every user can install packages with it. `home_manager` also gives each of them a starter `~/.config/home-manager/home.nix`, and applies it. This downloads about 1 GB.
- **They're yours to change.** tuxsculpt doesn't update or remove these files later, and only writes the ones that aren't there yet. If a change to the system touches something that Ansible or Home Manager also manages, `plan` warns you, so that you can change it there too.
- Nix needs systemd, and Home Manager doesn't work on Debian 12, because its Nix is too old. Ansible works on all 6 distros.

### Privacy and Tor

For example, `"privacy": { "tor": "tor-system", "randomize_mac": true, "amnesic": { "home": "session-user" } }`.

| `privacy.tor` | What it does |
|---|---|
| `tor-available` | Installs Tor and Tor Browser. You choose when to use them |
| `tor-apps` | Also, the apps in `tor_apps` can only connect through Tor, and everything else connects directly |
| `tor-system` | Everything connects through Tor, and anything else is blocked |

- **`tor-apps` works from the menu and by command name,** and apps from packages or Flathub can be chosen. Add `tuxsculpt-tor` before any other command to run it through Tor, like `tuxsculpt-tor curl https://example.com`. Close an app before you open it through Tor, or it may only open another window without it.
- **With `tor-system`, some things stop working:** video calls, games and everything else that uses UDP, `ping`, IPv6, and devices on your network, such as printers. Updates are slower. The clock isn't set over the network, and Tor needs it to be about right.
- **Onion sites** open in Tor Browser. Most other programs refuse their names.
- **If Tor stops, nothing connects** until it runs again. Apps that must use Tor never fall back to a direct connection.
- **Networks with a sign-in page,** such as in hotels, don't work with `tor-system`.
- **Tor blocked on your network?** Set `tor_bridges.transport` to `snowflake`, or to `obfs4` with your bridge `lines`. Snowflake only works with `tor-apps` and `tor-system` on Debian, Arch and Alpine, and not with systemd-networkd.
- **`amnesic.home`:** `session-user` adds a user called `amnesic`, without a password, whose files are gone after signing out. With LightDM, type that name, press Enter, and choose **Log In**. `tmpfs` forgets every change in `/home` at the next restart. Files that apps save elsewhere stay. So do the logs from before you turned on `amnesic.volatile_journal` on an installed system: delete `/var/log/journal` yourself.
- **Limits:** on Alpine, `tor_apps`, `randomize_hostname` and `amnesic` don't work. Debian without systemd has none of these options.

`--yes` never agrees to erasing existing data. That also needs `--i-understand-data-risk`.

Minimal config:

```json
{
  "$schema": "https://raw.githubusercontent.com/jo-neves/tuxsculpt/v1.0.0/schema/tuxsculpt.schema.json",
  "extends": "fedora-kde",
  "disk": { "target": "/dev/nvme0n1", "filesystem": "btrfs" },
  "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "my_password" } }] },
  "encryption": { "luks": true, "unlock": ["passphrase", "tpm2"] },
  "apps": { "catalog": ["neovim", "lazyvim", "alacritty", "docker"] },
  "dev_envs": { "version_manager": "mise", "envs": { "rust": {}, "node": { "version": "lts" } } }
}
```

Passwords never go in the config. This one names a secret, `my_password`. Installing reads it from the `tuxsculpt_my_password` environment variable, or from `--secrets-file`.

The JSON Schema is at [`schema/tuxsculpt.schema.json`](schema/tuxsculpt.schema.json). Editors that support JSON Schema use it to check and complete your config. More configs are in [`examples/`](examples).

### Build your own

Gentoo lets you decide what your system is made of. Start from the `build-your-own` preset, or choose **Build your own** in the wizard:

```json
{
  "extends": "build-your-own",
  "init": "openrc",
  "system_libs": { "libc": "glibc" },
  "gentoo": {
    "packages": "prebuilt",
    "use": ["-bluetooth"],
    "package_use": { "media-video/mpv": ["pipewire"] },
    "accept_licenses": ["linux-fw-redistributable"]
  }
}
```

| Option | What you choose |
|---|---|
| `init` | `openrc` (default) or `systemd` |
| `system_libs.libc` | `glibc` (default) or `musl` |
| `gentoo.hardened` | More protection against attacks, in every program |
| `gentoo.packages` | `prebuilt` (default) uses the packages that Gentoo compiled, and `compile` compiles all of them here, except the kernel. For that, see [Compile the kernel](#compile-the-kernel) |
| `gentoo.use`, `gentoo.package_use` | Features to add or leave out, in every package or in one. Gentoo calls them USE flags |
| `gentoo.testing`, `gentoo.testing_packages` | Newer versions that Gentoo is still testing |
| `gentoo.cflags`, `gentoo.jobs` | Options for the compiler, and how much to compile at once |
| `gentoo.accept_licenses` | Licenses of packages that aren't free software, such as the firmware of most computers |

- **Every package and service file is Gentoo's.** tuxsculpt only asks what you want and runs Gentoo's package manager, Portage.
- **Some choices take hours.** Gentoo only has ready-made packages for the usual choices. With `musl`, `hardened`, `compile` or your own features, Portage compiles what's missing. `validate` and `plan` say so first.
- **It needs 4 GB of memory,** because some packages are always compiled. With less, `validate` and `plan` warn you that the install may fail.
- **Stopped halfway?** `--resume` doesn't compile finished packages again.
- **Conflicts show up late.** Portage only works out which packages fit together after the disk is erased. If it can't, the install stops and says why.
- **A mirror (RAID 1) that lost a disk** shows an empty screen for about 2 minutes the first time it starts.
- **Can't change later:** the init, C library and `hardened`.
- **Desktops:** KDE, GNOME, Xfce, LXQt, MATE and Sway. Only KDE and Sway have been installed and started in tests so far.
- **Not possible yet:** desktops with `musl` or `hardened`, Limine, Snapper, mise, Nix, cloud-init, AppArmor or SELinux, NVIDIA's driver with a kernel compiled from source, and packages from outside Gentoo's own repo. systemd-boot needs systemd.

### Programming environments

`dev_envs.version_manager` decides where languages come from:

| Value | What installs them |
|---|---|
| `mise` | [mise](https://mise.jdx.dev), which keeps several versions side by side. Its settings are in `~/.config/mise/conf.d/tuxsculpt.toml`, so your own `config.toml` wins |
| `native` | Each language's own tool, such as rustup, uv, SDKMAN!, GHCup, opam and Coursier. This is the default |
| `none` | The distro's packages |

- **1 language can differ:** set its `manager`, for example `"node": { "manager": "distro" }`.
- **mise doesn't install everything.** Rust always comes from rustup, and Elixir, PHP, C/C++ and Lua from the distro, because mise would compile them or doesn't have them. On Alpine, more languages come from the distro, because their downloads don't work there.
- **`language_servers`** adds a language server for each language that has one.
- **They're installed for each user,** in their home folder and never as `root`. A user that you add later gets them too.
- **Removing a language** from the config of an installed system removes what mise installed. Files from the other tools stay in home folders, and the plan says which.

### Apps

```json
{ "apps": { "catalog": ["firefox", "thunderbird", "slack", "steam", "netflix"] } }
```

`tuxsculpt catalog search <word> --distro <distro>` finds apps, and `tuxsculpt explain apps.catalog.<app>` says more about one.

- **Where they come from:** mostly the distro's packages, the vendor's own repo, or Flathub. AIMP (on Debian, Ubuntu and Fedora), DeaDBeeF and Ollama (on Debian and Ubuntu) are downloads with a known checksum. Updates of the system don't update those.
- **Neovim setups:** `lazyvim`, `nvchad` and `astronvim` come with the JetBrains Mono Nerd Font. Set [`fonts.monospace`](#fonts) to use it in your terminal. On Debian and Ubuntu they also get a newer Neovim than the distro has. Both are downloads with a known checksum, except where the distro has the font. Alpine 3.22 has a Neovim that's too old for LazyVim and AstroNvim, and 3.23 one that's too old for AstroNvim.
- **Kubernetes:** `kubectl`, `helm` and `k9s` control a cluster, and `kind` runs one for testing. `kind` needs `docker` or `podman` too. What your distro doesn't package is a download with a known checksum, which updates of the system don't update: on Debian and Ubuntu, `helm`, `k9s` and, depending on the release, `kubectl` and `kind`, and on Gentoo, `kind`.
- **Rufus** only runs on Windows. `impression` writes disk images to USB sticks instead.
- **Without an app for Linux:** Netflix, Canva, CapCut, Figma, Google Meet, Google Gemini and DeepSeek get a menu entry that opens them in your browser, and so does ChatGPT on Alpine and Gentoo. Add a browser too. Netflix needs Firefox or Chrome.
- **Unofficial apps:** `whatsapp` is ZapZap, and `teams` is Portal for Teams.
- **`steam`** is the same as `steam` in `gaming.launchers`. On Fedora, it and DeaDBeeF need RPM Fusion.
- **`aimp`** is the test version for Linux on Arch, and the Windows version with Wine on Debian, Ubuntu and Fedora.
- **`ollama`** starts with the system, except on Alpine and on Debian without systemd: run `ollama serve` there. On Gentoo, it needs `sci-ml/ollama` in `gentoo.testing_packages`.
- **Not everywhere:** PDFsam is only on Arch, Debian and Ubuntu, and AIMP isn't on Alpine or Gentoo. Slack, Spotify, Discord, Zoom, Plex, Steam and AIMP don't run on Macs with Apple's own processor.

### Fonts

```json
{ "fonts": { "families": ["noto", "noto-emoji"], "monospace": "fira-code-nerd" } }
```

- **`families`** lists the fonts to install. `tuxsculpt explain fonts.families` shows all of them.
- **`monospace`** installs a font and makes it the default in terminals and editors, for every user. GNOME, Cinnamon, Budgie and KDE get it in their own settings too. An app with a font setting of its own keeps that one.
- **Nerd Fonts** add the icons that tools like Yazi and Neovim setups use: `jetbrains-mono-nerd`, `fira-code-nerd`, `cascadia-code-nerd`, `hack-nerd` and `meslo-nerd`. `nerd-symbols` only has the icons, to go with any other font. On Debian, Ubuntu, Fedora and Gentoo they're downloads with a known checksum, so updates of the system don't update them.
- **`fira-code`** is available everywhere except Alpine, which only has `fira-code-nerd`.

### Git

```json
{ "apps": { "git": { "user": "me", "name": "Your Name", "email": "you@example.com", "ssh_key": "generate", "signing": "ssh" } } }
```

- Settings go in `~/.config/git/config`, so your own `~/.gitconfig` wins. If your dotfiles have that file, it's left alone.
- The new SSH key is made on the new system. Its private half never leaves it. Set `ssh_key_passphrase` to a secret, or to `none`.
- If you delete the key later, changing other Git settings doesn't make a new one. `tuxsculpt` tells you how to make it yourself.
- After the install, `tuxsculpt` shows the public key and the command that adds it to GitHub or GitLab. It never signs in or uploads anything.

### Compile the kernel

```json
{
  "kernel": {
    "build": "source",
    "version": "7.3.11",
    "config": { "base": "distro", "fragments": ["./my.config"] },
    "patches": ["./patches/*.patch"]
  }
}
```

- **Any release from 6.12 on works.** tuxsculpt downloads it from [kernel.org](https://www.kernel.org) and only uses it if one of the kernel's maintainers signed it. Release candidates aren't signed. For those and other forks, set `from` to the HTTPS address of a Git repository, and `version` to its tag or branch. That code isn't checked.
- **`base` is where the options come from:** `distro` for the ones of the distro's own kernel, `defconfig` for the kernel's defaults, `localmodconfig` for only the drivers in use now, or a path to your own `.config`. `localmodconfig` is much faster to compile, but devices that aren't connected may not work later. tuxsculpt adds what an installed system needs, and your `fragments` come last. If they turn off something that the system needs to start, nothing is compiled.
- **It takes a while:** from about 10 minutes to several hours, and 10 to 25 GB of space while it runs. `validate` estimates it for your computer. `jobs` limits how many files are compiled at once, and each can take 1 GB of memory.
- **The distro's own kernel stays in the boot menu,** in case the compiled one doesn't start, unless you set `fallback_kernel` to `false`. The compiled one starts by default, and its name ends in `-tuxsculpt`.
- **System updates don't update it.** Run `sudo tuxsculpt kernel rebuild --version <version> --yes` for each new version. It uses the same options and patches, of which the system keeps copies. Without `--version`, it compiles the same version again.
- It can't start with Secure Boot on.

### Reinstall and keep your files

```json
{ "disk": { "target": "/dev/disk/by-id/nvme-Example", "keep": ["/home"] } }
```

This replaces the system on the disk and leaves `/home` alone, whether it's a partition or a btrfs subvolume. Run `plan` with `sudo` on that computer, from a live system, because it looks for the folder on the disk:

```sh
sudo tuxsculpt plan -c my.json
```

- **Back up your files first.** Every other partition on the disk is deleted, also ones of another system.
- **Give your users the names they had.** They get their old user IDs, so their files are theirs again.
- **Your settings win:** a file you already have, such as `~/.zshrc`, isn't replaced by the one of a shell profile or theme. Dotfiles do replace files, and a warning says so.
- **An encrypted `/home`** needs `encryption.luks` and the passphrase it has now. The new system uses the same one.
- It doesn't work when `/home` is a plain folder on the old system's partition, or on LVM or RAID. `tuxsculpt` says so before it changes anything.

**To choose for each partition,** set `disk.scheme` to `manual`. Only partitions in the list change:

```json
{
  "disk": {
    "target": "/dev/disk/by-id/nvme-Example",
    "scheme": "manual",
    "partitions": [
      { "action": "keep", "device": "/dev/disk/by-id/nvme-Example-part1", "mount": "/boot/efi" },
      { "action": "format", "device": "/dev/disk/by-id/nvme-Example-part2", "mount": "/", "filesystem": "ext4" },
      { "action": "create", "disk": "/dev/disk/by-id/ata-Second", "mount": "/home", "filesystem": "ext4" }
    ]
  }
}
```

### Encrypt the disk

```json
{
  "disk": { "lvm": true, "swap": { "type": "partition" } },
  "encryption": {
    "luks": true,
    "unlock": ["passphrase", "tpm2"],
    "recovery_key": true,
    "hibernation": true
  }
}
```

| `unlock` | What happens when the computer starts | Works on |
|---|---|---|
| `passphrase` | You type it. It always has to be one of the ways. | All 6 distros |
| `tpm2` | The computer's own chip unlocks the disk. The first start still asks for the passphrase, and sets up the chip. | Arch, Fedora |
| `keyfile` | A USB stick unlocks it. If it isn't there after 10 seconds, you type the passphrase. | Arch, Fedora |
| `fido2` | You touch a security key. Plug it in before you install, and touch it at the end when it blinks. **Not tested with a real key yet.** | Arch, Fedora |

- **For `keyfile`:** name the USB stick `TUXSCULPT`, and save the secret in `keyfile` on it as `tuxsculpt.key`, without an empty line at the end: `printf %s "$tuxsculpt_disk_key" > tuxsculpt.key`. Format it as FAT.
- **`recovery_key`** creates a key that also unlocks the disk. It's shown once, at the end of the install, and isn't saved anywhere. Write it down.
- **`hibernation`** needs a swap partition, and on an encrypted disk also `disk.lvm`, which puts swap inside the encryption. It works on Arch, Debian, Ubuntu and Fedora with systemd, but not with Secure Boot's `shim`, because Linux refuses it then.
- **`disk.lvm`** works on the same 4 distros, with the `auto` and `dual-boot` layouts.
- **`encrypted_boot`** also encrypts `/boot`. It needs Arch with GRUB, which asks for the passphrase with a US keyboard layout and takes longer to unlock.
- **`"home": "fscrypt"`** encrypts only home folders, each with its user's password, on Arch, Debian and Ubuntu with ext4 or F2FS. Signing in with an SSH key doesn't open them. Change the password with `passwd`: if an administrator resets it, the folder stays locked.
- **Not possible yet:** ZFS, and home folders with systemd-homed.

### Choose how it starts

- **rEFInd** (`boot.loader` set to `refind`) works on Arch, Debian, Ubuntu and Fedora with UEFI, and finds other systems by itself.
- **No bootloader** (`efi-stub`): the computer's firmware starts Linux. It works on Arch and Alpine, whose kernels keep their names. It doesn't work next to another system yet.
- **Secure Boot with your own keys** (`boot.secure_boot` set to `sbctl`) works on Arch with systemd-boot, rEFInd or `efi-stub`. First clear the keys in the computer's firmware settings, often called "setup mode". Microsoft's keys are added too, because some graphics cards need them. Turn Secure Boot on in the firmware settings afterwards, if it isn't yet.
- **A splash screen** (`boot.splash`) hides the messages while the computer starts. It needs systemd.
- **Snapshots in the boot menu** (`snapshots.boot_entries`) need Arch with GRUB, btrfs and Snapper.

### Set up the network and devices

```json
{
  "network": {
    "manager": "networkmanager",
    "interfaces": [{ "name": "enp5s0", "dhcp": false, "addresses": ["192.168.1.10/24"], "gateway": "192.168.1.1" }],
    "wifi": [{ "ssid": "Home", "passphrase": { "secret": "wifi_home" } }]
  },
  "hardware": {
    "monitors": [{ "name": "DP-1", "resolution": "2560x1440", "refresh_hz": 143.9, "scale": 1.25 }],
    "touchpad": { "tap_to_click": true, "natural_scrolling": true }
  }
}
```

- **Network:** `network.vpn` and `network.proxy` set up VPNs and proxies. Passwords are always [secrets](#usage). Without `network.manager`, you get a warning when nothing would connect the system.
- **Monitors** can't be set up for GNOME, Budgie, COSMIC and river yet, and touchpads for COSMIC and river. Use the desktop's own settings there.
- **Laptops and tablets:** `hardware.fingerprint`, `hardware.mobile_broadband` and `hardware.surface` add what they need. These and the monitor settings aren't tested on real hardware yet.
- **Chinese, Japanese and Korean:** `locale.input_method` adds Fcitx 5 or IBus.
- **More packages:** `package_management.snap` and `package_management.homebrew`.
- **Protection:** `security.fail2ban` blocks addresses that guess passwords, `security.hardened_sysctls` makes the kernel stricter, and `security.usbguard` blocks USB devices that weren't plugged in during the install, **also keyboards**.

`tuxsculpt validate` says when your distro can't use one of these.

### Combine disks with RAID

```json
{
  "disk": {
    "target": "/dev/disk/by-id/nvme-First",
    "raid": { "level": "raid1", "disks": ["/dev/disk/by-id/nvme-First", "/dev/disk/by-id/nvme-Second"] }
  }
}
```

- **Levels:** `raid1` keeps a copy on each disk, `raid10` needs at least 4 disks, and `raid0` has no copy at all.
- **With `raid1`, either disk starts the system.** Each one has its own bootloader, which is updated with the first. This needs GRUB.
- **`backend`** is `mdadm` by default. `native` uses btrfs' own RAID, which doesn't start by itself with a disk missing, and can't be encrypted.
- To check it, run `cat /proc/mdstat`: `[UU]` means that both disks work. After you replace a disk, partition it like the other one and add it with `mdadm`.
- RAID isn't a backup: a deleted file is gone from every disk.

### Next to Windows

Set `disk.scheme` to `dual-boot` and `dual_boot.system` to `windows`. Linux then goes on the same disk, and Windows is in the menu of GRUB, systemd-boot or Limine. **Back up your files first.**

- With `dual_boot.linux_size`, tuxsculpt makes the disk's largest partition smaller, which has to be Windows'. Without it, Linux uses the largest free space on the disk.
- Before it changes the disk, it checks that Windows was shut down completely, that its files fit, and that there's room for the new partitions. Windows checks its smaller disk the next time it starts, and may restart once.
- A partition encrypted with BitLocker can't be made smaller from Linux. Run `tuxsculpt prepare-dualboot` in Windows first, or [install from Windows](#from-windows-or-macos). Have your recovery key ready, because Windows can ask for it after the bootloader changes.
- Windows' EFI partition is shared and never formatted. Windows' files there stay as they are.
- Secure Boot can stay on with GRUB on Debian, Ubuntu and Fedora, but we haven't tested that next to Windows yet. Turning it off is safer for now.
- If Windows starts with UEFI, which it does on almost every computer since 2012, start the live system in UEFI mode too.
- On older computers with BIOS, the disk holds up to 4 partitions, and Windows often uses 3. GRUB needs 1 more, and Limine needs 2.
- Windows reads the computer's clock as local time. Set `dual_boot.clock` to `local` to do the same in Linux.

### On a Mac

**We haven't tested this on real Macs yet.** Back up your files first. If you try it, the [checklist](docs/mac-checklist.md) shows what to look for.

| Mac | Distros | What's different |
|---|---|---|
| Intel, without a T2 chip | All 6 | Wi-Fi often needs Broadcom's driver. On Fedora, allow `rpmfusion` for it |
| Intel, with a T2 chip (2018–2020) | Arch, Debian, Ubuntu, Fedora | Needs a kernel from the [t2linux](https://t2linux.org) project |
| M1, M2, and M3 as an experiment | Fedora | Asahi's installer runs in macOS |

M3 Ultra, M4 and newer don't run Linux yet. An M3 has no graphics acceleration, and needs `"apple": { "experimental": true }`.

`tuxsculpt` finds out which Mac it is, and adds the drivers it needs. You can turn each one off, such as `"apple": { "fan_control": false }`.

**On an Intel Mac,** macOS stays unless you set `disk.scheme` to `auto`:

1. Make room in macOS, with `sudo tuxsculpt prepare-dualboot --linux-size 100G --yes --i-understand-data-risk`. Linux can't make its partition smaller.
2. With a T2 chip, start macOS Recovery (hold ⌘R). In **Startup Security Utility**, choose **No Security** and allow starting from external media. Then allow the t2linux repo in your config: `"package_management": { "third_party_repos": ["t2linux"] }`, or `["arch-mact2"]` on Arch, whose packages aren't signed.
3. [Install from macOS](#from-windows-or-macos), or start from a USB stick: hold Option (⌥) while the Mac starts. With a T2 chip, the stick needs [the ISO for these Macs](#ways-to-install), or the keyboard doesn't work.

With a T2 chip, Debian and Ubuntu can't use systemd-boot, because their package writes to the chip's memory, which can crash it.

Hold Option (⌥) to choose between macOS and Linux. On a Mac with a T2 chip, Linux copies the Wi-Fi firmware from macOS the first time it starts, so Wi-Fi works after that.

**On a Mac with Apple's own processor,** run this in macOS. It downloads Asahi's official installer, which asks its own questions:

```sh
tuxsculpt apple-silicon-prepare -c my.json --yes
```

It also downloads `tuxsculpt` for Linux, checks its signature, and puts it on the new system. Until the first release, build it yourself for `aarch64-unknown-linux-musl`, and add `--linux-program <file>`. On the first start of Linux, only set a root password. Then sign in as root and run the command that `tuxsculpt` printed. It installs the rest of your config. Asahi's installer decides the disk layout, kernel, bootloader and graphics drivers, so the config can't change them.

## A note on Tor mode

An installed system with Tor enabled is **not equivalent to Tails**. Tails runs as a read-only live system and leaves no trace on the computer. If your safety depends on anonymity, use Tails. See [Privacy and Tor](#privacy-and-tor) for what each option does.

## Contributing

You need [Rust](https://rustup.rs). Run these before opening a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask schema    # after changing the config types in src/config
```

- `cargo xtask e2e <iso>` installs systems in virtual machines and starts them. It needs KVM, QEMU, OVMF and the [Arch ISO](https://archlinux.org/download/), and takes a while. Nothing on your computer is changed.
- `cargo xtask distros <iso>` installs Debian, Ubuntu, Fedora, Alpine and Gentoo from the same Arch ISO and starts them, also from the presets for servers. `gentoo-compiled` compiles every package, which takes hours, so it only runs when you name it.
- `cargo xtask desktops <iso>` does the same for desktops: KDE, GNOME and Hyprland on Arch, KDE and i3 on Debian, GNOME on Ubuntu, KDE and Sway on Fedora, every preset with a desktop, and KDE, GNOME, Xfce, LXQt, MATE and Sway on Alpine, and KDE and Sway on Gentoo. It also installs NVIDIA's driver for 3 kernels. Add names, like `kde` or `fedora-sway`, to run only some. It saves screenshots to `target/e2e`.
- `cargo xtask kernels <iso>` installs all 6 distros with a kernel compiled from source, and starts it. On Arch and Gentoo, it also compiles another version, and goes back to the distro's kernel. Add names, like `kernel-arch`, to run only some, or use `--check` instead of the ISO to skip installing again.
- `cargo xtask dual-boot <iso> <windows-iso>` installs Linux next to Windows with GRUB, systemd-boot and Limine, and starts both. It needs the [Windows Server evaluation ISO](https://www.microsoft.com/evalcenter/evaluate-windows-server-2025) and about 40 GB. Windows is only installed the first time. Add names, like `win-arch-limine`, to run only some.
- `cargo xtask windows <windows-iso> <tuxsculpt.exe>` runs `tuxsculpt` in Windows: it installs Debian next to it by restarting, starts both, and makes a USB stick and starts from it. It uses the last toolbox from `cargo xtask toolbox`, and needs about 50 GB. Add `reboot` or `usb` to run only one.
- `cargo xtask manage <iso>` installs Arch, Debian, Fedora, Alpine and Gentoo, changes their desktop and apps, undoes it, and compares the result with the start. `manage-gentoo-kde` adds KDE to a themed Sway, and replaces the sound server. Add names, like `manage-debian`, to run only some, or use `--check` instead of the ISO to skip installing again.
- `cargo xtask storage <iso>` reinstalls 5 systems and checks that the files in `/home` are the same, then installs a RAID 1 system on each distro except Ubuntu, repairs its bootloader, and starts it with each disk alone. It deletes its disks afterwards. Add names, like `mirror-debian`, to run only some.
- `cargo xtask options <iso>` installs 15 systems with other bootloaders, Secure Boot keys, ways to unlock the disk, LVM, hibernation, encrypted home folders and snapshots in the boot menu, and uses each of them. It deletes its disks afterwards. TPM2 needs [swtpm](https://github.com/stefanberger/swtpm), and USB sticks need `mtools`. Add names, like `lvm-arch`, to run only some.
- `cargo xtask privacy <iso>` installs Arch, Ubuntu and Alpine with all traffic through Tor, and Fedora with Tor for chosen apps. It checks that traffic exits through Tor, and that the machine sent nothing that Tor can't have sent, such as UDP or name lookups. It can't tell a direct TCP connection from one to Tor in what was sent. Add names, like `arch-tor`, to run only some, or use `--check` instead of the ISO to skip installing again.
- `cargo xtask toolbox` builds the toolbox and the live ISO for tests, with Podman, in about 3 minutes. `cargo xtask toolbox test` then installs all 6 distros from the ISO with Secure Boot on, breaks and repairs them, installs from a running Linux, and installs over the network. Add names, like `install` or `network`, to run only some. It also needs `python3` and `openssl`. `cargo xtask toolbox --t2` builds the one for Macs with a T2 chip, and `cargo xtask toolbox test t2` starts it.
- Virtual machines can't replace a Mac. Before each release, go through [the checklist for Macs](docs/mac-checklist.md) and [the one for Windows](docs/windows-checklist.md).
- `cargo xtask drift` checks that everything the catalog installs still exists, in containers of each distro release and on the web. It needs Docker or Podman, `curl` and `gpg`, and takes about a minute. Add names, like `debian-13` or `web`, to check only some. CI runs it when the catalog changes, and on every merge.
- Every feature PR updates `README.md`. `CHANGELOG.md` gets a new section at each release.
- [Releasing](docs/releasing.md) describes how a release is made. A pull request builds all of it, and tries the packages for `npx`, `uvx` and `cargo install` on every system.
- CI runs on pull requests and on merges into `master`.
- Commits follow [Conventional Commits](https://www.conventionalcommits.org/).
- Report security problems privately. See [SECURITY.md](SECURITY.md).

## License

[GNU Affero General Public License v3.0 or later](https://www.gnu.org/licenses/agpl-3.0.html) (`AGPL-3.0-or-later`).
