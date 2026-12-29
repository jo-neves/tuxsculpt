//! Releases that projects publish on their own site, in the version that the catalog pins.

use std::{collections::BTreeSet, ffi::OsStr, path::Path, slice};

use super::{apt, boot::limine, chroot::Chroot, fedora, inventory};
use crate::{
    catalog::{Catalog, PinnedRelease},
    config::system::DistroName,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        succeeded,
    },
};

/// Where a release is downloaded to on the new system. This computer may only have memory to keep
/// it in, and Proton-GE takes 600 MB.
const FOLDER: &str = "/var/lib/tuxsculpt";
/// The start of the file's name. The end says what kind of file it is, which the package managers
/// need.
const DOWNLOAD: &str = "/var/lib/tuxsculpt/download";
const PROGRAMS: &str = "/usr/local/bin";
/// Where Steam finds it as a compatibility tool, for every user. The name stays the same in every
/// version, so that a newer one replaces it.
const PROTON: &str = "/usr/share/steam/compatibilitytools.d/tuxsculpt-proton-ge";

/// What to do with a release.
enum Layout {
    /// Unpack it into a folder of its own, without the folder it's packed in.
    Folder {
        folder: &'static str,
        /// Only this file, instead of everything.
        member: Option<&'static str>,
    },
    /// Take programs out of it, by their paths in it, for every user.
    Programs(&'static [&'static str]),
    /// Install it as a package with this name.
    Package(&'static str),
}

/// Returns the pinned release from the project at `homepage`, and what to do with it. `None` when it
/// can't be installed yet.
fn known(homepage: &str) -> Option<(&'static PinnedRelease, Layout)> {
    let (path, release) = Catalog::get().pinned_from(homepage)?;
    let layout = match path {
        "boot.loader.limine" => Layout::Folder {
            folder: limine::FILES,
            member: Some("limine-binary/BOOTX64.EFI"),
        },
        "gaming.proton_ge" => Layout::Folder {
            folder: PROTON,
            member: None,
        },
        "apps.catalog.lazydocker" => Layout::Programs(&["lazydocker"]),
        "apps.catalog.lazygit" => Layout::Programs(&["lazygit"]),
        "apps.catalog.yazi" => Layout::Programs(&[
            "yazi-x86_64-unknown-linux-musl/ya",
            "yazi-x86_64-unknown-linux-musl/yazi",
        ]),
        "apps.catalog.zellij" => Layout::Programs(&["zellij"]),
        "apps.catalog.docker-desktop" => Layout::Package("docker-desktop"),
        "desktop.file_managers.sigma-file-manager" => Layout::Package("sigma-file-manager"),
        _ => return None,
    };
    Some((release, layout))
}

/// Downloads the pinned release of the project at `homepage`, checks it, and installs it.
pub(super) fn install(chroot: Chroot, distro: DistroName, homepage: &str) -> Result<(), Failure> {
    let known = known(homepage).and_then(|(release, layout)| {
        let file = release.file(distro)?;
        Some((release.url(file), file, layout))
    });
    let (url, file, layout) = known.ok_or_else(|| {
        let message = format!("There's no known release of {homepage}.");
        Failure::problem("no_release", message)
    })?;
    chroot.run("mkdir", ["--parents", "--", FOLDER])?;
    let extension = file.name.rsplit('.').next().unwrap_or_default();
    let path = format!("{DOWNLOAD}.{extension}");
    let installed = download(chroot, &url, &file.sha256, &path).and_then(|()| match layout {
        Layout::Folder { folder, member } => unpack(chroot, &path, folder, member),
        Layout::Programs(programs) => take_programs(chroot, &path, programs),
        Layout::Package(_) if distro.uses_apt() => {
            apt::install_packages(chroot, slice::from_ref(&path))
        }
        Layout::Package(_) => fedora::install_packages(chroot, slice::from_ref(&path)),
    });
    // Also after a failure, because it's large.
    let removed = chroot.run("rm", ["--force", "--", &path]);
    installed?;
    removed.map(|_| ())
}

/// Removes what [`install`] installed.
pub(in crate::exec) fn remove(
    chroot: Chroot,
    distro: DistroName,
    homepage: &str,
) -> Result<(), Failure> {
    let Some((_, layout)) = known(homepage) else {
        return Ok(());
    };
    match layout {
        Layout::Folder { folder, .. } => chroot
            .run("rm", ["--recursive", "--force", "--", folder])
            .map(|_| ()),
        Layout::Programs(programs) => {
            let paths: Vec<_> = programs
                .iter()
                .map(|program| installed_at(program))
                .collect();
            let args = ["--force", "--"].into_iter();
            chroot
                .run("rm", args.chain(paths.iter().map(String::as_str)))
                .map(|_| ())
        }
        Layout::Package(name) => {
            inventory::remove(chroot, distro, &[name.to_owned()], &BTreeSet::new())
        }
    }
}

/// Downloads a release to `path` on the new system, and refuses it when it isn't the pinned one.
fn download(chroot: Chroot, url: &str, sha256: &str, path: &str) -> Result<(), Failure> {
    let file = format!("{TARGET}{path}");
    let args = [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--output",
        &file,
        "--",
        url,
    ];
    // With this computer's curl, because the new system may not have one.
    run_with_retries(chroot.runner, &Cmd::new("curl", args))?;
    let checksum = format!("{sha256}  {path}\n");
    let check = Chroot::command("sha256sum", ["-c", "-"]).input(checksum);
    if succeeded(chroot.runner.run(&check))? {
        return Ok(());
    }
    Err(Failure::problem(
        "unexpected_download",
        format!("The file at {url} isn't the one that tuxsculpt knows, so it wasn't used."),
    ))
}

fn unpack(
    chroot: Chroot,
    archive: &str,
    folder: &str,
    member: Option<&str>,
) -> Result<(), Failure> {
    // An older version may have files that this one doesn't.
    chroot.run("rm", ["--recursive", "--force", "--", folder])?;
    chroot.run("mkdir", ["--parents", "--", folder])?;
    // Short options, because Alpine's tar only knows those.
    let args = ["-xzf", archive, "-C", folder, "-o", "--strip-components=1"];
    chroot
        .run("tar", args.into_iter().chain(member))
        .map(|_| ())
}

/// Unpacks only the programs of an archive.
fn take_programs(chroot: Chroot, archive: &str, programs: &[&str]) -> Result<(), Failure> {
    chroot.run("mkdir", ["--parents", "--", PROGRAMS])?;
    let programs = programs.iter().copied();
    if Path::new(archive).extension() == Some(OsStr::new("zip")) {
        // Without their folders.
        let args = ["-q", "-o", "-j", archive].into_iter().chain(programs);
        return chroot
            .run("unzip", args.chain(["-d", PROGRAMS]))
            .map(|_| ());
    }
    let args = ["-xzf", archive, "-C", PROGRAMS, "-o"];
    chroot
        .run("tar", args.into_iter().chain(programs))
        .map(|_| ())
}

/// Returns where a program of an archive ends up.
fn installed_at(program: &str) -> String {
    let name = program.rsplit('/').next().unwrap_or(program);
    format!("{PROGRAMS}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;
    use crate::readiness::support::is_known_release;

    const LIMINE: &str = "https://github.com/limine-bootloader/limine";
    const PROTON_GE: &str = "https://github.com/GloriousEggroll/proton-ge-custom";

    #[test]
    fn only_the_pinned_release_is_unpacked() {
        for (homepage, folder) in [
            (
                LIMINE,
                "/usr/share/limine -o --strip-components=1 limine-binary/BOOTX64.EFI",
            ),
            (PROTON_GE, PROTON),
        ] {
            let runner = Recorder::default();
            install(Chroot { runner: &runner }, DistroName::Debian, homepage).unwrap();
            let (release, _) = known(homepage).unwrap();
            let file = release.file(DistroName::Debian).unwrap();
            runner.find(&release.url(file));
            let checksum = format!("{}  {DOWNLOAD}.gz\n", file.sha256);
            assert!(runner.find("sha256sum").has_input(&checksum));
            runner.find(&format!("tar -xzf {DOWNLOAD}.gz -C {folder}"));

            let runner = Recorder::default().fail("sha256sum");
            let failure = install(Chroot { runner: &runner }, DistroName::Debian, homepage);
            let Err(Failure::Problem(problem)) = failure else {
                panic!("it should fail");
            };
            assert_eq!(problem.code, "unexpected_download");
            assert!(!runner.lines().concat().contains("tar "));
            // It isn't left behind.
            runner.find(&format!("rm --force -- {DOWNLOAD}.gz"));
        }
    }

    #[test]
    fn a_release_that_is_not_wanted_anymore_is_removed() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        remove(chroot, DistroName::Debian, PROTON_GE).unwrap();
        remove(
            chroot,
            DistroName::Debian,
            "https://github.com/someone/else",
        )
        .unwrap();
        assert_eq!(runner.lines().len(), 1);
        runner.find(&format!("rm --recursive --force -- {PROTON}"));
    }

    #[test]
    fn programs_are_for_every_user() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        let install = |homepage| install(chroot, DistroName::Fedora, homepage).unwrap();
        install("https://github.com/jesseduffield/lazygit");
        runner.find(&format!(
            "tar -xzf {DOWNLOAD}.gz -C /usr/local/bin -o lazygit"
        ));
        install("https://github.com/sxyazi/yazi");
        let yazi = runner.find("unzip").to_string();
        assert!(yazi.ends_with("/yazi -d /usr/local/bin"), "{yazi}");
        remove(chroot, DistroName::Fedora, "https://github.com/sxyazi/yazi").unwrap();
        runner.find("rm --force -- /usr/local/bin/ya /usr/local/bin/yazi");
    }

    #[test]
    fn a_package_is_installed_with_the_distro_s_own_tool() {
        for (distro, tool, file) in [
            (DistroName::Debian, "apt-get", "download.deb"),
            (DistroName::Fedora, "dnf", "download.rpm"),
        ] {
            let runner = Recorder::default();
            let homepage = "https://docs.docker.com/desktop/setup/install/linux/";
            install(Chroot { runner: &runner }, distro, homepage).unwrap();
            let lines = runner.lines();
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains(tool) && line.contains(file)),
                "{lines:#?}"
            );
        }
    }

    #[test]
    fn releases_that_nobody_checked_are_not_installed() {
        assert!(is_known_release(LIMINE) && is_known_release(PROTON_GE));
        assert!(!is_known_release("https://github.com/someone/else"));
    }

    #[test]
    fn a_release_can_have_its_own_name() {
        let url = |homepage| {
            let (release, _) = known(homepage).unwrap();
            release.url(release.file(DistroName::Debian).unwrap())
        };
        assert!(url(LIMINE).contains("/releases/download/v"));
        assert!(url(PROTON_GE).contains("/releases/download/GE-Proton"));
    }
}
