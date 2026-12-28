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
- Kernel: precompiled, with a choice of variants.
- Full-disk encryption: LUKS2, unlocked with a passphrase.
- Bootloaders: GRUB, systemd-boot and Limine. Limine on BIOS computers only works with Arch and Alpine so far.
- Windows dual-boot, on a disk with free space or by making Windows' partition smaller.
- Graphics drivers: open-source, or NVIDIA's own on Arch, Debian, Ubuntu and Fedora. GPU computing with CUDA, ROCm, oneAPI or OpenCL, where each distro packages them.
- Desktops, shells, themes and dotfiles, with what each distro packages.
- Apps from the catalog, with vendors' own repos and extra kernels on Debian, Ubuntu and Fedora.
- Privacy: Tor for chosen apps or for all traffic, bridges, random MAC addresses and computer names, and sessions that are forgotten.
- 16 presets: distro-like desktops on Arch, Debian, Ubuntu and Fedora, servers on Debian and Alpine, one for games, and one for privacy.
- Printing, with printers on the network found automatically. ufw as a firewall, and AppArmor or SELinux where the distro uses it.
- Snapshots with Timeshift.
- Ansible, with a playbook of what was installed, and Nix with Home Manager.
- Manage mode for systems installed with tuxsculpt: see what changed, apply a new config, and undo it, with Snapper on btrfs or without snapshots.
- Agents and CI: JSON output, stable exit codes, reviewed plans, disk images and cloud-init.
- Licensed under AGPL-3.0-or-later.

### Planned

- Kernels compiled from source, with a fallback kernel.
- Runs on Windows and macOS. Install from a running Linux, from Windows (by restarting into the installer, or with WSL2 to a second disk), from macOS (by restarting on Intel, through Asahi on Apple Silicon), or from a USB stick created on any of them.
- Desktops on Debian without systemd.
- Other init systems: runit, s6 or dinit on more distros, where the distro supports it.
- Unlocking encrypted disks with a TPM2 chip or FIDO2 key.
- rEFInd and EFI stub as bootloaders.
- macOS dual-boot on Apple machines (Intel/T2, and Apple Silicon through Asahi).
- Git setup (identity, SSH key, signing), and programming environments with optional version management (mise, native tools or distro packages).
- Rescue, distro release upgrades, and reinstalling without losing `/home`.
- Network boot.
- Automatic migrations of a system's recorded config after tuxsculpt updates.
- Install with `cargo install`, `npx` or `pip`, or download the binary or live ISO.
