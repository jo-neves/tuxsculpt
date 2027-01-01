# Using tuxsculpt from scripts and AI agents

This is the contract for programs that run `tuxsculpt`. It follows semantic versioning, like the config format: it only breaks in a new major version.

> So far `apply` installs Arch, Debian, Ubuntu and Fedora with systemd, Debian servers with OpenRC or runit, Alpine with OpenRC, and Gentoo with OpenRC or systemd. It can keep Windows on the same disk (`disk.scheme` set to `dual-boot`). It can also keep macOS on an Intel Mac. It can keep folders such as `/home` when it reinstalls (`disk.keep`), change partitions one by one (`disk.scheme` set to `manual`), and combine disks (`disk.raid`). It can be started from Windows and Intel Macs too. It refuses everything else with `not_supported_yet`, before it changes anything.

## Rules

- **Add `--json` to any command.** Results and problems go to standard output as JSON. Notes go to standard error.
- **Nothing waits for input.** Every command finishes or fails on its own. The exception is the wizard, which is for people: don't run `tuxsculpt wizard`, `tuxsculpt manage`, `tuxsculpt continue`, or `tuxsculpt` without a command, which opens one of them in a terminal. `tuxsculpt apple-silicon-prepare` starts Asahi's installer, which asks questions too.
- **Only `apply` needs root access** (an administrator in Windows), `make-usb`, `prepare-dualboot`, `preflight` to check everything next to Windows, `report` when it reads the logs of an install, `rescue`, `self-update` when the program is in a system folder, and everything about an installed system (see "Changing an installed system"). The other commands run in an ordinary container.
- **Branch on `code`, not on `message`.** Codes are stable. Messages are for people and may change.

| Exit code | Meaning |
|---|---|
| 0 | Success. Warnings don't change it. |
| 2 | The config or the command is wrong. |
| 3 | This computer isn't ready, the plan changed, or the config can't be installed yet. Nothing was changed on the disks. |
| 4 | The command failed while it ran. An install can be continued with `--resume`. |
| 5 | The user has to agree to something, or a secret is missing. `problems` lists everything that's needed. |
| 6 | `tuxsculpt` was updated, and this system has to follow first. Run `tuxsculpt migrate`. Nothing was changed. |
| 7 | The command doesn't work on this operating system. |
| 8 | The install was cancelled. Continue it with `--resume`. |
| 9 | Another `tuxsculpt` is installing or changing a system. |
| 10 | `tuxsculpt` crashed. This is a bug in `tuxsculpt`, not in the config. |

## Problems

Every command reports problems in the same format:

```text
{
  "problems": [
    {
      "severity": "error",
      "code": "unavailable",
      "path": "init",
      "message": "\"systemd\" isn't available on Alpine.",
      "fix": "Choose something else, or use a distro that has it: Arch, Debian, Ubuntu, Fedora."
    }
  ]
}
```

- `severity` is `error` or `warning`. Only errors stop an install.
- `path` is the config field, and `file` is the config file it's in. They're left out when they don't apply.
- `fix` says what to change.
- `log` is a file with the details. Only a `crash` and an install that stopped have it.

## When something goes wrong

- `--verbose` prints what `tuxsculpt` does to standard error, without secrets.
- `tuxsculpt report --json` saves an archive for a bug report, with the log and config of the last install. Without an install, add `-c my.json`, and `--crash <log>` after a crash. It returns its `path`, the `files` in it, what's `missing`, and where to send it (`send_to`). Nothing is uploaded.
- `tuxsculpt report --from <disk>` reads the logs of an installed system that doesn't start. If the disk is encrypted, set `tuxsculpt_disk_passphrase`.
- **Ask the user before you send a report anywhere.** Secrets and known personal details are replaced with labels, but some can't be recognized.

## From a config to a reviewed plan

**1. Find out what you can set.**

```sh
tuxsculpt schema                                  # every field, as JSON Schema
tuxsculpt explain disk.filesystem --json          # 1 option and its values
tuxsculpt catalog search editor --distro fedora --json
```

**2. Write a config.** Never put a password in it. Name a secret instead:

```json
{
  "extends": "endeavouros-like",
  "disk": { "target": "/dev/disk/by-id/nvme-Example" },
  "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "my_password" } }] },
  "apps": { "catalog": ["neovim", "vscode"] }
}
```

**3. Check it.** Repeat until `valid` is `true`.

```sh
tuxsculpt validate -c my.json --json
```

Exit code 3 with `not_supported_yet` means that the config is right, but `apply` can't install it yet. `plan` and `validate` both report it, and `valid` is `false`. `message` says what does work.

`runs_code` lists the code from outside the distro that the config runs or installs. Show it to the user. `user` says who it runs as: tools for programming run as each user, never as `root`.

**4. Plan it.**

```sh
tuxsculpt plan -c my.json --json
```

| Field | What to do with it |
|---|---|
| `plan_id` | Keep it. It changes if the config, the catalog, the disks or the steps do. |
| `erases_data`, `disks` | Show the user which disks and partitions change. `fate` is `erase`, `keep` or `shrink`. `keeps` lists the folders on it that stay. When its `fate` is `erase`, everything else on it is lost. |
| `steps` | What happens, in order. `destroys_data` marks the steps that change existing data. |
| `runs_code` | The same list as in `validate`. |
| `needs` | What to provide before installing. See below. |
| `warnings` | Problems that don't stop the install. |

Partitions that are in use can't be changed, so a plan that changes one fails with `disk_in_use`.

Building a disk image over an existing file counts as erasing data.

`disks` is empty when the target isn't in the computer. `erases_data` is then `true` unless the plan leaves existing data alone, because the disk may hold data.

**5. Get what it needs.** Each item in `needs` has a `kind`, a `reason` and, if there's a way to provide it, `provide_with`:

- `confirmation`: a flag, such as `--i-understand-data-risk`. **Ask the user first.** Never add it on your own.
  - `--allow-risky-changes` and `--overwrite-edited-files` are only for installed systems.
  - `--allow-scripts` is for `post_install.scripts`, and for dotfiles whose `method` is `auto` (the default), `chezmoi`, `yadm` or `script`. With `stow`, `bare` or `copy`, dotfiles don't need it.
- `secret`: an environment variable, such as `tuxsculpt_my_password`. Without `provide_with`, the config has to name a secret at `path`.

## Installing

Run this on the computer to install, as root, from a Linux live system:

```sh
tuxsculpt preflight -c my.json --json
tuxsculpt apply -c my.json --plan-id <id> --yes --json
```

- `preflight` checks the tools, the network, the battery and Secure Boot. Next to Windows, it also checks that there's room and that Windows was shut down completely, but only as root, because it has to read the disk. With `--auto-install-tools`, both commands install missing programs, but only on a live system.
- `--plan-id` stops with exit code 3 if the plan isn't the one the user reviewed.
- `--yes` agrees to install, not to lose data. **Ask the user before you add any of these flags.**
- Secrets come from environment variables, or from `--secrets-file <file>`, a JSON object like `{ "my_password": "…" }`.
- `--log-format json` prints a `step_started`, `step_done` or `error` event on each line of standard error.
- **To continue an install** that failed, crashed or was cancelled, run the same command with `--resume`. After a restart, it reads what was done from the disk, so keep `-c my.json`. A config with a `password_hash` always needs it. When the `fix` of a problem says to change the config, start again without `--resume`: the plan changes with the config.
- Ctrl+C or SIGTERM stops after the current step. A second one stops the step too, unless that would leave it half done, like while packages are being installed.

For a disk image, set `disk.target` to `image`. The result has its path in `image`.

**Keeping folders** (`disk.keep`, such as `["/home"]`) only works on the computer to reinstall, as root, from a Linux live system. `validate` and `plan` need root too, because they look for the folders on the disk. For an encrypted disk, set the secret in `encryption.passphrase` before `plan`. **Ask the user to back up first,** and show them the disks in the plan: every other partition on the disk is deleted.

| Code | Exit code | Meaning |
|---|---|---|
| `kept_folders_unknown` | 2 | Nothing looked for the folders. Run it as root on that computer, without `--hardware`. |
| `folder_not_kept` | 2 | The folder isn't there, or can't stay. `message` says why. |
| `keep_needs_auto_layout` | 2 | `disk.keep` doesn't work with `manual`, `dual-boot`, RAID or images. |
| `needs_encryption`, `other_filesystem` | 2 | The new system has to use what the kept folder has. |
| `kept_not_encrypted` | 2 or 0 | The kept folder isn't encrypted, and the new system is. As a warning, only the folder stays unencrypted. |
| `dotfiles_replace_files` | 0 | A warning. The dotfiles replace files in the kept `/home`. **Tell the user.** |
| `missing_secret` | 5 | The disk is encrypted, and its passphrase is missing. |
| `extended_partition_changes` | 3 | On an MBR disk, a partition to keep is inside an extended partition that would change. Also with `manual`. |

**Encryption:** with `encryption.recovery_key`, the result has `recovery_key`. It unlocks the disk, and it's nowhere else. **Show it to the user, and ask them to write it down.** Don't save it in a file or a log. With `fido2` in `encryption.unlock`, someone has to touch the security key at the end of the install.

| Code | Exit code | Meaning |
|---|---|---|
| `hibernation_needs_swap` | 2 | Hibernation needs a swap partition. |
| `hibernation_needs_lvm` | 2 | On an encrypted disk, it also needs `disk.lvm`. |
| `needs_setup_mode` | 3 | With `boot.secure_boot` set to `sbctl`, the user has to clear the Secure Boot keys in the computer's firmware settings first. |

**Network, devices and protection:**

| Code | Exit code | Meaning |
|---|---|---|
| `invalid_address`, `invalid_name`, `duplicate_name` | 2 | The option at `path` under `network` can't be used. |
| `needs_network_manager` | 2 | The option needs another `network.manager`, or one at all. |
| `no_network_manager` | 0 | A warning. Nothing connects the system to a network. |
| `proxy_password_readable`, `trusts_certificate` | 0 | Warnings about `network.proxy`. **Tell the user.** |
| `monitor_option_unused` | 0 | A warning. The desktop doesn't use this setting of a monitor. |
| `blocks_usb_devices` | 0 | A warning. With `security.usbguard`, only what's plugged in during the install works. **Tell the user before you start.** |

Homebrew on a system with `musl` is refused with `needs_glibc`, and a `kernel.version` that Ubuntu doesn't offer with `invalid_version`. Both exit with 2.

**RAID** (`disk.raid`):

| Code | Exit code | Meaning |
|---|---|---|
| `raid_needs_grub`, `native_raid_not_encrypted`, `swap_file_on_native_raid` | 2 | These options don't work together. |
| `raid0_has_no_copy`, `native_raid_needs_every_disk` | 0 | Warnings about losing files, or not starting, when a disk fails. **Tell the user.** |

**Git:** with `apps.git`, the result has `git`, also after a change:

- `public_key` is the public half of the new SSH key. It's left out when there's none.
- `add_key_with` lists commands that add the key to the user's account. **Let the user run them,** because they have to sign in.
- `ssh_key_missing` is `true` when the key was made earlier and is gone. Changing other Git settings or undoing a change doesn't make a new one. **Tell the user,** because signing and signing in with it fail until they make one with `ssh-keygen`.
- `has_own_settings` is `true` when the user's dotfiles have their own `~/.config/git/config`. The settings in the config weren't used then.

Codes about programming environments and Git:

| Code | Exit code | Meaning |
|---|---|---|
| `invalid_version` | 2 | The version at `path` can't be used. |
| `conflict` | 2 | 2 options don't work together, such as 2 managers for Java. |
| `passphrase_too_short` | 5 | The passphrase of the new SSH key needs at least 5 characters. |
| `unexpected_download` | 4 | A downloaded release isn't the one that `tuxsculpt` knows. **Don't work around it.** Tell the user. |
| `version_not_used` | 0 | A warning. The distro decides the version. |
| `needs_user` | 0 | A warning. What's at `path` is installed for each user, and there are none. |
| `no_language_server` | 0 | A warning. A language has no language server on this distro. |
| `tools_kept`, `ssh_key_kept` | 0 | Warnings for installed systems. Files in home folders are never removed. |

**Apps in the browser:** some entries of `apps.catalog`, such as `netflix`, only add a menu entry that opens a site. When the config has no browser, the warning is `needs_browser`, with exit code 0.

**Kubernetes:** `kind` in `apps.catalog` runs its clusters in containers. When the config has no Docker or Podman, the warning is `needs_container_engine`, with exit code 0.

**Fonts:** `fonts.monospace` only accepts fonts whose letters all have the same width. For others, the code is `not_monospaced`, with exit code 2.

**From an installed Linux** to another disk, add `--via direct`. It downloads the toolbox of this version, about 700 MB, and checks its signature. The toolbox has every program an install needs, so nothing is installed on this system. To use a file instead, add `--toolbox toolbox.squashfs`. Without `--via direct`, `apply` uses this system's own programs. Combine `--resume` with the same options.

When one of these downloads fails, the exit code is 3 for `apply`, because no disk was changed, and 4 for `apple-silicon-prepare`:

| Code | Meaning |
|---|---|
| `download_failed` | A file of the release couldn't be downloaded. |
| `wrong_signature` | A downloaded file isn't the one that was released. **Don't work around it.** Tell the user. |
| `no_release` | This `tuxsculpt` isn't from a release, so there's nothing to download. Use `--toolbox`, or `--linux-program` on a Mac. |

**A kernel compiled from source** (`kernel.build` set to `source`) can take hours, and `apply` only returns when it's done. The `compiles_kernel` warning says about how long. **Tell the user before you start.**

| Code | Exit code | Meaning |
|---|---|---|
| `invalid_version`, `invalid_source` | 2 | There's no kernel to compile with this `version` or `from`. |
| `needs_this_computer` | 2 | `localmodconfig` only works on the computer to install. |
| `compiles_kernel`, `little_memory`, `only_drivers_in_use`, `no_fallback_kernel` | 0 | Warnings about time and space, memory, missing drivers, and having no other kernel to start. |
| `file_not_found` | 3 | A patch or file with options isn't there. |
| `not_enough_free_space` | 3 | An installed system has too little room to compile. |
| `kernel_not_downloaded` | 4 | The source code couldn't be downloaded. |
| `wrong_signature` | 4 | The kernel's maintainers didn't sign the source code. **Don't work around it.** Tell the user. |
| `patch_failed`, `kernel_option_missing`, `kernel_not_compiled` | 4 | A patch doesn't fit this version, the options leave out what the system needs to start, or compiling failed. |

**Gentoo** (`distro.name` set to `gentoo`, with its own options in `gentoo`):

| Code | Exit code | Meaning |
|---|---|---|
| `license_not_accepted` | 2 | Packages aren't free software. `message` has the licenses to add to `gentoo.accept_licenses`. **Ask the user first.** |
| `needs_testing_version` | 2 | Gentoo is still testing the package. `fix` says what to add to `gentoo.testing_packages`. |
| `needs_glibc` | 2 | The option at `path` doesn't work with `musl`. |
| `only_on_gentoo` | 2 | `gentoo` is set for another distro. |
| `compiles_packages` | 0 | A warning. Installing can take hours, and `apply` only returns when it's done. **Tell the user before you start.** |
| `cflags_not_for_all` | 0 | A warning. Ready-made packages don't use `gentoo.cflags`. |

A second Ctrl+C or SIGTERM also stops Portage while it compiles. `--resume` keeps the packages that are finished. Conflicts between packages only show up after the disk is erased.

**Secure Boot:** when it's on, the config can only have what the distro signed: Debian, Ubuntu or Fedora with GRUB and the distro's own kernel. Otherwise the problem is `not_signed`, with the option at `path`, or `secure_boot_on`. Setting `boot.secure_boot` to `none` installs it anyway, but the system only starts after someone turns Secure Boot off. **Ask the user first.**

**Without anyone there:** a computer that starts the toolbox over the network installs the config in its boot options, `tuxsculpt.config=<https URL>` and `tuxsculpt.config_sha256=<hash>`. `tuxsculpt.i_understand_data_risk` and `tuxsculpt.allow_scripts` are the flags with the same names. It runs `tuxsculpt apply --from-boot-options`, which is only for this and refuses those flags. The code `missing_boot_option` means that one is missing.

## From Windows or macOS

`detect`, `validate` and `plan` work there too. `host` in `detect` is `windows` or `macos`. In Windows, disks are named `/dev/PhysicalDrive0`, or `/dev/tuxsculpt/<id>`, which stays the same after a restart.

```sh
tuxsculpt apply -c my.json --plan-id <id> --yes --i-understand-data-risk --json
```

- **`--via reboot`** (the default) makes room, and prepares a restart into the installer. **Exit code 0 means that the restart is ready, not that Linux is installed.** The result has `reboot_required: true`, and `--log-format json` prints a `reboot_required` event. Restart the computer yourself, after you ask the user.
  - If `choose_at_start` is `true`, the user has to hold Option (⌥) while the Mac starts, and choose "EFI Boot".
  - It always needs `--i-understand-data-risk`, because it makes the running system's partition smaller. **Ask the user first.**
  - Secrets can be left out: the installer asks for them on its screen. With `--include-secrets`, it doesn't ask, but they're on the disk, unencrypted, until then. **Ask the user first.**
  - `--resume` doesn't work here. Running it again starts over, and keeps the room that `prepare-dualboot` made.
- **`--via wsl`** installs to a second internal disk while Windows runs, and only returns when it's done. It needs every secret. When it fails, standard error says where the log is.
- **`--toolbox`** takes a file instead of downloading it: `tuxsculpt.iso` for `reboot`, and `toolbox-wsl.tar.gz` for `wsl`.

To only make room, or to go back:

```sh
tuxsculpt prepare-dualboot --linux-size 100G --yes --i-understand-data-risk --json
tuxsculpt prepare-dualboot --undo --yes --json
```

`--undo` also removes a prepared restart. `changed` says whether there was something to undo. `kept_room` is `true` when the room couldn't be given back, for example because Linux uses it.

**A USB stick,** on Linux, Windows and macOS:

```sh
tuxsculpt make-usb --json        # lists the USB sticks in "fix"
tuxsculpt make-usb -c my.json --device <disk> --yes --i-understand-data-risk --json
```

It erases the stick, so **ask the user which one.** It refuses disks that aren't removable. The installer then opens the wizard, which needs a person.

| Code | Exit code | Meaning |
|---|---|---|
| `local_file` | 2 | The option at `path` names a file on this computer, which the installer can't read. |
| `choose_usb_stick`, `not_a_usb_stick` | 2 | Choose a USB stick with `--device`. |
| `disk_without_table` | 2 | The disk is empty, so it has no name that stays the same after a restart. |
| `needs_uefi`, `needs_gpt` | 3 | The computer starts in an older way. Use a USB stick. |
| `needs_wsl`, `not_in_wsl` | 3 | WSL is missing, or can't do this. Use `--via reboot`. |
| `needs_root` | 3 | Run it as an administrator, or with `sudo` in macOS. |
| `cannot_shrink` | 4 | Windows or macOS can't give that much room. As an error in the config, it's 2. |
| `windows_failed`, `macos_failed`, `wsl_failed` | 4 | A program of the system failed. `message` has what it said. Prepared changes were undone. |
| `invalid_iso`, `toolbox_not_copied`, `usb_stick_failed` | 4 | The ISO isn't this version's, or writing failed. |
| `unsupported_host` | 7 | This option doesn't work on this operating system. |
| `no_boot_entry` | 0 | A warning. Linux is installed, but the user has to choose its disk in the computer's boot menu. |

## Macs

**Intel:** the same as other computers. `detect` reports `apple_t2`, `broadcom_wifi` and `facetime_camera`, and the plan adds the drivers that the config's repos allow.

**Apple's own processor:** `apply` can't install there. Only Asahi's installer can, and it runs in macOS and needs a person:

```sh
tuxsculpt apple-silicon-prepare -c my.json --json
```

- **Without `--yes`, nothing starts.** It checks the config, and exits with 5 and what the user has to agree to. **Ask the user before you add `--yes` or `--allow-experimental-mac`.**
- **Let the user run it with `--yes`,** in a terminal, because the installer asks for a password and turns the Mac off.
- It also downloads `tuxsculpt` for Linux on ARM, for the new system. To use a file instead, add `--linux-program <file>`.
- `then_run` in the result is the command that finishes the setup on the new system, as root. `needs` lists what it needs, as in a plan. After that, the system can be changed like any other.
- To plan for such a Mac, add its `--hardware`. `mode` is `manage`, because the plan only adds to what Asahi installed.

| Code | Exit code | Meaning |
|---|---|---|
| `macos_needs_shrinking` | 2 | There isn't enough room next to macOS. `fix` has the command to run in macOS. |
| `no_t2_support` | 2 | The distro has no kernel for Macs with a T2 chip. |
| `needs_fedora` | 2 | Macs with Apple's own processor only run Fedora. |
| `unsupported_computer` | 2 | Linux doesn't run on this processor yet. |
| `experimental_mac` | 2 | The user has to agree to `apple.experimental`. As a warning, they did. |
| `set_by_asahi` | 2 | Asahi's installer decides the option at `path`. Remove it. |
| `local_file` | 2 | The option at `path` names a file that the new system won't have. |
| `wrong_program` | 2 | `--linux-program` isn't a program for Linux on ARM. |
| `needs_asahi` | 3 | Run `apple-silicon-prepare` in macOS instead of `apply`. |
| `wrong_mac` | 3 | This Mac has an Intel processor. |
| `download_failed`, `asahi_changed`, `asahi_failed` | 4 | Asahi's installer couldn't be downloaded, isn't the one that `tuxsculpt` knows, or stopped. |

## Repairing a system that doesn't start

Run this as root from the live ISO, or another Linux:

```sh
tuxsculpt rescue --json
tuxsculpt rescue --system /dev/sda2 --fix initramfs --fix bootloader --yes --json
```

- **Without `--fix`, nothing changes.** `systems` has each installed system, with its `device`, `name`, whether tuxsculpt installed it (`managed`), its `problems` and the `fixes` that can be used. `locked` lists encrypted partitions: set `tuxsculpt_disk_passphrase` to look into them.
- **`--fix`** is `bootloader`, `initramfs`, `undo`, `open-source-graphics` or `fallback-kernel`. **Ask the user before you add `--yes`.**
- **`problems` in the result** is what's still wrong after the repair. The exit code is 0 even when something is left.
- `--shell` opens a shell inside the system. It reads commands from standard input.

| Code | Meaning |
|---|---|
| `no_kernel`, `no_initramfs`, `no_bootloader`, `no_graphics_driver`, `fstab_disk_missing` | Why a system may not start. |
| `several_systems` | Choose one with `--system`. |
| `no_system` | No installed Linux was found. |
| `fix_unavailable` | The fix can't be used on this system. |

## Changing an installed system

On a computer that `tuxsculpt` installed, `validate`, `plan` and `apply` compare the config with that system, and only do what's different. They need root access there, because the records do. `mode` in the plan is `manage` instead of `install`.

```sh
tuxsculpt status --json                              # "config" is what was applied last
tuxsculpt plan -c new.json --json
tuxsculpt apply -c new.json --plan-id <id> --yes --json
tuxsculpt undo --dry-run --json
tuxsculpt undo --plan-id <id> --yes --json
```

- **Send the whole config.** An app, service or setting that's missing from it is removed. Start from `config` in `status`. Fixed options, such as the disk, can be left out.
- **Mode:** a config whose `disk.target` is another disk or an image installs instead. Choose it yourself with `--mode install` or `--mode manage`. `--mode` can't be used with `--hardware`, which is about another computer.
- **`changed`** in the result is `false` when there was nothing to do. `change` is the number to undo it with, and `kept` lists edited files that were left alone.
- **`drift`** in `status` is what changed outside `tuxsculpt`: `packages` and `services` that were `added` or `removed`, and `files` that were edited or removed.
- **`snapshot`** steps are only in the plan when Snapper is set up. `undo` then goes back to it, and otherwise reverses the steps. Show the user its `warnings`, which say what can't come back. The result of `undo` has them too. `packages_stay_new` means that updated packages keep their newer versions.
- **`undo <number>`** also undoes every later change.
- **`managed_by_ansible` and `managed_by_nix`** in `warnings` mean that Ansible or Home Manager may undo a part of the change. tuxsculpt doesn't edit their files, so tell the user.
- **If a change stops,** the exit code is 4 or 8. Continue with the same command and `--resume`, or go back with `undo`. Other changes are refused with `unfinished_change` until then.
- **`kernel rebuild`** compiles a kernel from source again, with the options, patches and files of the install. `--version <version>` changes its version. Like `undo`, it takes `--dry-run`, `--plan-id`, `--yes` and `--overwrite-edited-files`, and returns what `apply` does. Continue it with `apply --resume`.
- **After an update of `tuxsculpt`,** `plan` and `apply` can exit with 6 and `needs_migration`. `needs_migration` in `status` says so too. Show the user the plan of `migrate --dry-run`, then run `migrate --plan-id <id> --yes`. If the saved config isn't valid anymore, add the corrected one with `-c`. `undo` and `--resume` work without it.
- **`forget --yes`** deletes the records, so the system can't be changed or undone with `tuxsculpt` anymore. Ask the user first.

| Code | Exit code | Meaning |
|---|---|---|
| `fixed_after_install` | 2 | The option at `path` can only change by reinstalling. |
| `not_managed` | 3 | `tuxsculpt` didn't install this system, or its records were deleted. |
| `needs_root` | 3 | Run the command as root. |
| `newer_state` | 3 | A newer `tuxsculpt` changed this system. `message` says which version is needed. |
| `hardware_unknown` | 3 | Detecting the hardware failed, so a change could remove what it needs. |
| `needs_migration` | 6 | Run `tuxsculpt migrate` first. |
| `unfinished_change` | 3 | Continue or undo the last change first. |
| `no_compiled_kernel` | 3 | `kernel rebuild` only works when the kernel was compiled from source. |
| `nothing_to_undo`, `unknown_change` | 3 | There's no such change. |
| `plan_changed` | 3 | The plan isn't the one the user reviewed. |

### Upgrading the distro

```sh
tuxsculpt system-upgrade --dry-run --json
tuxsculpt system-upgrade --plan-id <id> --yes --json
```

- It goes to the newest release, or to the one in `--to`. `changed` is `false` when the system already has it. It includes what `migrate` would do.
- **Ask the user to back up first,** above all with the warning `no_way_back`: without snapshots, an upgrade can't be undone.
- It can take an hour, and only returns when it's done.
- **`turned_off_repos`** in the result lists repos that aren't in the config anymore and have nothing for the new release. Their packages stay, but don't get updates, so tell the user. The warning `repo_not_in_config` in the plan says which repos this can happen to.
- **`reboot_required: true`** (Fedora) means that the upgrade is ready, not installed. Restart after you ask the user, then run `apply --resume --yes`. If the result has `reboot_required` again, the upgrade failed during the restart: `sudo dnf offline log` says why. `undo` before the restart cancels it.

| Code | Exit code | Meaning |
|---|---|---|
| `unknown_release`, `older_release`, `release_ended` | 2 | The system can't be upgraded to the release in `--to`. |
| `unreachable_release` | 2 | The distro needs another release in between. `fix` says which. |
| `repo_not_ready` | 3 | A vendor's repo has nothing for the new release yet. |
| `release_moved` | 3 | Ubuntu moved the old release to another server, and the config has its own `distro.mirrors`. `fix` says what to edit. **Ask the user first.** |
| `not_enough_free_space` | 3 | The new packages don't fit. |
| `upgrade_not_installed` | 4 | The distro's tool ended without the new release. |
| `needs_snapshot` | 3 | An upgrade can't be undone without a snapshot. |

### Updating tuxsculpt

`tuxsculpt self-update --json` replaces the program with the newest release. The result has `updated`, `from` and `version`. **Ask the user first.** `tuxsculpt status --check-updates --json` only checks, and adds `newest` with a `version` and `is_newer`.

| Code | Exit code | Meaning |
|---|---|---|
| `installed_by_other_tool` | 3 | `fix` has the command of the tool that installed it. |
| `needs_root` | 3 | It's in a folder that only root can change. |
| `download_failed`, `no_release` | 3 | Nothing could be downloaded. |
| `wrong_signature` | 3 | The download isn't what was released. **Don't work around it.** Tell the user. |
| `program_not_replaced` | 4 | The old program is still there. |

## Planning for another computer

Hardware decides drivers, firmware, which data is at risk, and which build of a kernel suits the processor. On the computer to install, from Windows, macOS, or any Linux live system, so its partitions aren't in use:

```sh
tuxsculpt detect --json > pc.json
```

Then add `--hardware pc.json` to `validate` or `plan`. The report includes disk serial numbers, so treat it as private.

## Combining configs

```sh
tuxsculpt plan -c base.json -c laptop.json --set kernel.variant=lts --json
echo '{ "distro": { "name": "arch" } }' | tuxsculpt validate -c - --json
tuxsculpt plan -c "https://example.com/base.json#sha256=<hash>" --json
```

Configs are merged in order ([RFC 7396](https://www.rfc-editor.org/rfc/rfc7396)). Later values win, lists are replaced whole, and `null` removes a value. File paths in a config are relative to that config, including `disk.image.path`.
