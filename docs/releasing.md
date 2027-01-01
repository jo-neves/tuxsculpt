# Releasing

A tag like `v1.2.0` on `master` builds everything, tries it, and publishes it to GitHub, crates.io, npm and PyPI, in that order. A pull request does the same without publishing. It skips the toolbox, which the label `e2e-iso` builds and tests.

## Before the first release

Do these once.

**1. Make the key that signs releases.** `tuxsculpt` only uses downloads that are signed with it.

```sh
cargo xtask release key ~/tuxsculpt-release.key
```

Commit `src/release/release.pub`. Keep a copy of the secret file somewhere safe. Anyone who has it can sign files that `tuxsculpt` accepts. If it's lost or stolen, empty `src/release/release.pub`, make a new key, and release a new version.

**2. Set up GitHub.** In the repo's settings:
- Add an environment called `release`. Only let tags like `v*` use it, and require your review if you want to confirm each publish.
- Add the secret `TUXSCULPT_RELEASE_KEY` to that environment, with the text of the secret file. Then delete the file.
- Protect tags like `v*`, so only you can create them.

**3. Let the registries trust this repo.** No tokens are stored. The registries check which workflow is publishing, but not the same one:

| Registry | Workflow to enter | Environment |
|---|---|---|
| crates.io | `release.yml` | `release` |
| npm, for each of the 7 packages | `release.yml` | `release` |
| PyPI | `release-publish.yml` | `release` |

- **PyPI** can trust a repo before the package exists. Add a "pending publisher".
- **crates.io and npm** only have this setting for packages that exist. Publish the first version by hand, from the files that the workflow built, then add the publisher. On npm, create the organization `tuxsculpt` first, and allow "npm publish".
- npm deletes a publisher that isn't used within 2 days, so add it just before a release.

For the first version, the jobs for crates.io and npm fail until that's done. Publish by hand, then choose **Re-run failed jobs**: what's already there is skipped.

```sh
cargo publish --locked --package tuxsculpt
gh run download <run> --name npm-packages --dir packages
for package in ./packages/tuxsculpt-[a-z]*.tgz ./packages/tuxsculpt-1.0.0.tgz; do
  npm publish "$package" --access public
done
```

## Each release

1. Go through the checklists for [Macs](mac-checklist.md) and [Windows](windows-checklist.md).
2. Set `version` under `[workspace.package]` in `Cargo.toml`, and run `cargo check` to update `Cargo.lock`. Every package gets its version from there.
3. Give the section in `CHANGELOG.md` its date, like `## [1.2.0] - 2027-01-31`. It becomes the text of the GitHub Release.
   - If the format of the records in `src/exec/migrate.rs` or `CATALOG_VERSION` changed since the last release, say what it changes on installed systems under a **Migration** heading. Never remove an older migration, because someone may skip many releases.
4. Merge into `master`, and wait until CI passes. It installs systems with the last release, then migrates and upgrades them.
5. Tag that commit, and push the tag:

```sh
git tag v1.2.0
git push origin v1.2.0
```

**To try a release first,** use a version like `1.2.0-rc.1`. It goes to every registry, but nobody gets it without asking for it: GitHub marks it as a pre-release, and npm gives it the tag `next`. It needs no date in the changelog.

**When a job fails,** nothing after it is published. Choose **Re-run failed jobs** if it was a network problem. Otherwise fix it and release a new version, because registries never accept the same version twice.

## Check a release

```sh
npx tuxsculpt@1.2.0 --version
uvx tuxsculpt@1.2.0 --version
cargo install tuxsculpt --version 1.2.0 --locked
cargo binstall tuxsculpt@1.2.0
```

## What's in it

| File | What it's for |
|---|---|
| `tuxsculpt-<computer>.tar.gz` or `.zip` | The program, and the licences |
| `tuxsculpt-installer.sh`, `tuxsculpt-installer.ps1` | Download the right program |
| `tuxsculpt.schema.json` | The config format |
| `tuxsculpt.iso`, `tuxsculpt-t2.iso` | The live ISO, and the one for Macs with a T2 chip |
| `toolbox.squashfs`, `vmlinuz`, `initrd.img` | The toolbox, for `--via direct` and for the network |
| `toolbox-wsl.tar.gz` | The toolbox for `--via wsl` in Windows |
| `toolbox-packages.txt`, `toolbox-t2-packages.txt` | The packages in each ISO |
| `toolbox-source.tar.*`, `toolbox-t2-source.tar.*` | Their source code, which the GPL requires. Join the parts with `cat` |
| `checksums.txt`, `checksums.txt.minisig` | The hashes of the programs, ISOs, toolbox and source code, and their signature |

The workflow is written by [dist](https://axodotdev.github.io/cargo-dist/). Change `dist-workspace.toml` and run `dist generate`, not `release.yml` itself. The other `release-*.yml` files are written by hand.
