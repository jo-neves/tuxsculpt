# Using tuxsculpt from scripts and AI agents

This is the contract for programs that run `tuxsculpt`. It follows semantic versioning, like the config format: it only breaks in a new major version.

> `apply` doesn't exist yet. Today you can check configs and plan installs. Both change nothing.

## Rules

- **Add `--json` to any command.** Results and problems go to standard output as JSON. Notes go to standard error.
- **Nothing waits for input.** Every command finishes or fails on its own.
- **No root access is needed** for any command available today, so they run in an ordinary container.
- **Branch on `code`, not on `message`.** Codes are stable. Messages are for people and may change.

| Exit code | Meaning |
|---|---|
| 0 | Success. Warnings don't change it. |
| 2 | The config or the command is wrong. |
| 4 | The command failed while it ran, such as when its output couldn't be written. |
| 7 | The command doesn't work on this operating system. |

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
  "extends": "fedora-kde",
  "disk": { "target": "/dev/disk/by-id/nvme-Example" },
  "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "my_password" } }] },
  "apps": { "catalog": ["neovim", "vscode"] }
}
```

**3. Check it.** Repeat until `valid` is `true`.

```sh
tuxsculpt validate -c my.json --json
```

`runs_code` lists the code from outside the distro that the config runs or installs. Show it to the user.

**4. Plan it.**

```sh
tuxsculpt plan -c my.json --json
```

| Field | What to do with it |
|---|---|
| `plan_id` | Keep it. It changes if the config, the catalog, the disks or the steps do. |
| `erases_data`, `disks` | Show the user which disks and partitions change. `fate` is `erase`, `keep` or `shrink`. |
| `steps` | What happens, in order. `destroys_data` marks the steps that change existing data. |
| `runs_code` | The same list as in `validate`. |
| `needs` | What to provide before installing. See below. |
| `warnings` | Problems that don't stop the install. |

Partitions that are in use can't be changed, so a plan that changes one fails with `disk_in_use`.

Building a disk image over an existing file counts as erasing data.

`disks` is empty when the target isn't in the computer. `erases_data` is then `true` unless the plan leaves existing data alone, because the disk may hold data.

**5. Get what it needs.** Each item in `needs` has a `kind`, a `reason` and, if there's a way to provide it, `provide_with`:

- `confirmation`: a flag, such as `--i-understand-data-risk`. **Ask the user first.** Never add it on your own.
  - `--allow-scripts` is for `post_install.scripts`, and for dotfiles whose `method` is `auto` (the default), `chezmoi`, `yadm` or `script`. With `stow`, `bare` or `copy`, dotfiles don't need it.
- `secret`: an environment variable, such as `tuxsculpt_my_password`. Without `provide_with`, the config has to name a secret at `path`.

## Planning for another computer

Hardware decides drivers, firmware and which data is at risk. On the computer to install, from any Linux live system, so its partitions aren't in use:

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
