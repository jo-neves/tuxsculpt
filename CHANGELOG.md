# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses [Semantic Versioning](https://semver.org/).

## [1.0.0] - TBD

tuxsculpt is not released yet. The first release is planned to include everything below. Only the first list works so far.

### Works now

- Interactive terminal wizard and JSON-driven CLI, which share one config format. The JSON Schema is at `schema/tuxsculpt.schema.json`.
- Beginner mode in the wizard: help stays open, and lists start with recommended choices.
- Checking configs, planning installs, catalog search, explanations, hardware detection and problem reports.
- Installing Arch, Debian, Ubuntu and Fedora with systemd, from a Linux live system, to a disk or a disk image.
- Installing Alpine with OpenRC, from a live system that packages `apk`, such as Arch or Fedora. Its desktops are KDE, GNOME, Xfce, LXQt, MATE and Sway.
- Installing Debian servers with OpenRC or runit.
- Building your own system with Gentoo: OpenRC or systemd, glibc or musl, hardened or not, with ready-made packages or everything compiled, and USE flags for all packages or one. It has its own preset, `build-your-own`, and its own page in the wizard.
- Kernel: precompiled, with a choice of variants, or compiled from source with your own options and patches. The distro's own kernel stays next to a compiled one. `tuxsculpt kernel rebuild` compiles it again for a new version.
- Full-disk encryption: LUKS2, unlocked with a passphrase, and on Arch and Fedora also with a TPM2 chip, a file on a USB stick or a FIDO2 key. A recovery key is shown once. On Arch, GRUB can unlock an encrypted `/boot`. FIDO2 isn't tested with a real key yet.
- Encrypted home folders with fscrypt, on Arch, Debian and Ubuntu.
- LVM and hibernation, also on an encrypted disk, on Arch, Debian, Ubuntu and Fedora. Hibernation is tested on Arch and Debian in virtual machines, not on real computers.
- Reinstalling without losing `/home` or another folder, on its own partition or btrfs subvolume, also when it's encrypted. Users get their old IDs, and their own settings aren't replaced.
- Manual layouts: create, keep, format or delete partitions, also on several disks. 1 passphrase unlocks all of them.
- RAID 0, 1 and 10 with mdadm, or btrfs' own. A mirror starts with either disk removed.
- Bootloaders: GRUB, systemd-boot, Limine and rEFInd, or none with EFI stub on Arch and Alpine. A splash screen, and on Arch, Snapper's snapshots in GRUB's menu. Limine on BIOS computers only works with Arch and Alpine so far.
- Windows dual-boot, on a disk with free space or by making Windows' partition smaller.
- Intel Macs, next to macOS or instead of it. With a T2 chip, through t2linux on Arch, Debian, Ubuntu and Fedora. Not tested on real Macs yet.
- Macs with an M1 or M2, and M3 as an experiment, with Fedora: `tuxsculpt apple-silicon-prepare` runs Asahi's installer in macOS. Not tested on real Macs yet.
- Running on Windows and macOS. Installing from Windows by restarting into the installer, or with WSL2 to a second disk, and from macOS on Intel Macs by restarting. `tuxsculpt prepare-dualboot` makes room for Linux, and can give it back. Only tested with Windows in a virtual machine so far, and not on macOS yet.
- `tuxsculpt make-usb` writes the live ISO and your config to a USB stick, on Linux, Windows and macOS.
- Graphics drivers: open-source, or NVIDIA's own on Arch, Debian, Ubuntu and Fedora. GPU computing with CUDA, ROCm, oneAPI or OpenCL, where each distro packages them.
- Desktops, shells, themes and dotfiles, with what each distro packages.
- Apps from the catalog, with vendors' own repos and extra kernels on Debian, Ubuntu and Fedora.
- Live ISO that starts with Secure Boot on, with speech and braille. Installing to another disk from a running Linux, and over the network without questions.
- Secure Boot on installed Debian, Ubuntu and Fedora systems, with GRUB and the distro's own kernel, and on Arch with your own keys.
- Network: Wi-Fi, fixed addresses, VPN, proxies, iwd and ConnMan. A warning when nothing would connect the system.
- Monitors, touchpads, fingerprint readers, mobile broadband, Surface computers, and laptops with 2 graphics cards. Not tested on real hardware yet.
- Input methods for Chinese, Japanese and Korean with Fcitx 5 or IBus.
- Snap and Homebrew packages, fail2ban, USBGuard and stricter kernel settings.
- Ubuntu's mainline kernels in a fixed version.
- `validate` and `plan` say when a config can't be installed yet, instead of only `apply`.
- Rescue: finds out why a system doesn't start, and repairs its bootloader or initramfs, undoes the last change, or replaces NVIDIA's driver or a compiled kernel.
- Privacy: Tor for chosen apps or for all traffic, bridges, random MAC addresses and computer names, and sessions that are forgotten.
- 18 presets: distro-like desktops on Arch, Debian, Ubuntu and Fedora, servers on Debian and Alpine, one for games, one for programming, and one for privacy.
- Programming environments: 19 languages with their tools, frameworks and language servers, from mise, each language's own tool, or the distro.
- Git setup: identity, SSH key, commit signing and credential helper.
- Yazi, lazygit, lazydocker, Zellij, Docker Desktop and Sigma File Manager on Debian, Ubuntu and Fedora, from their projects' releases, checked against known checksums. Sigma File Manager isn't available on Fedora.
- Kubernetes tools: kubectl, Helm, k9s and kind, from the distro, or from their projects' releases, checked against known checksums.
- Fonts: Fira Code, 5 Nerd Fonts and their icons alone, and `fonts.monospace` for the default font of terminals and editors.
- LazyVim, NvChad and AstroNvim on Debian, Ubuntu, Fedora and Gentoo, with the JetBrains Mono Nerd Font. On Debian and Ubuntu, they get a newer Neovim than the distro has.
- AIMP on Debian, Ubuntu and Fedora, and DeaDBeeF and Ollama on Debian and Ubuntu, also from releases with known checksums.
- Menu entries for services without an app for Linux, such as Netflix and Canva, which open them in the browser.
- Printing, with printers on the network found automatically. ufw as a firewall, and AppArmor or SELinux where the distro uses it.
- Snapshots with Timeshift.
- Ansible, with a playbook of what was installed, and Nix with Home Manager.
- Manage mode for systems installed with tuxsculpt: see what changed, apply a new config, and undo it, with Snapper on btrfs or without snapshots.
- `tuxsculpt system-upgrade` upgrades Debian, Ubuntu, Fedora and Alpine to a newer release, with the repos of vendors, and updates every package on Arch.
- `tuxsculpt migrate` brings a system up to date after an update of tuxsculpt itself, with a backup of its records.
- `tuxsculpt self-update` installs the newest version after checking its signature. `tuxsculpt status --check-updates` only checks.
- Agents and CI: JSON output, stable exit codes, reviewed plans, disk images and cloud-init.
- Installing with `cargo binstall`, `cargo install`, `npx`, `uvx` or `pip`, or downloading the program or live ISO, from the first release. `--via direct` and `apple-silicon-prepare` download what they need themselves. Every download is signed.
- Licensed under AGPL-3.0-or-later.

### Planned

- Desktops on Debian without systemd.
- Other init systems: runit, s6 or dinit on more distros, where the distro supports it.
- TPM2, FIDO2 and keyfiles on Debian, Ubuntu and Gentoo, and encrypted `/boot` on more distros.
- ZFS, and home folders with systemd-homed.
- LVM and hibernation on Alpine and Gentoo.
- rEFInd on Alpine and Gentoo.
- Secure Boot with your own keys on more distros, and with GRUB and Limine.
