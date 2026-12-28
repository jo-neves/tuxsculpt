//! Releases that projects publish on their own site, in the version that the catalog pins.

use super::{boot::limine, chroot::Chroot};
use crate::{
    catalog::{Catalog, PinnedRelease},
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        succeeded,
    },
};

/// Where a release is downloaded to on the new system. This computer may only have memory to keep
/// it in, and Proton-GE takes 600 MB.
const FOLDER: &str = "/var/lib/tuxsculpt";
const DOWNLOAD: &str = "/var/lib/tuxsculpt/download.tar.gz";
/// Where Steam finds it as a compatibility tool, for every user. The name stays the same in every
/// version, so that a newer one replaces it.
const PROTON: &str = "/usr/share/steam/compatibilitytools.d/tuxsculpt-proton-ge";

/// How to unpack a release: the folder it gets, and what to take from it.
struct Layout {
    folder: &'static str,
    /// Only this file, instead of everything.
    member: Option<&'static str>,
}

/// Returns the pinned release from the project at `homepage`, and where it goes. `None` when it
/// can't be installed yet.
fn known(homepage: &str) -> Option<(&'static PinnedRelease, Layout)> {
    let (path, release) = Catalog::get().pinned_from(homepage)?;
    let layout = match path {
        "boot.loader.limine" => Layout {
            folder: limine::FILES,
            member: Some("limine-binary/BOOTX64.EFI"),
        },
        "gaming.proton_ge" => Layout {
            folder: PROTON,
            member: None,
        },
        _ => return None,
    };
    Some((release, layout))
}

/// Returns whether the release from the project at `homepage` can be installed.
pub(in crate::exec) fn is_known(homepage: &str) -> bool {
    known(homepage).is_some()
}

/// Downloads the pinned release of the project at `homepage`, checks it, and unpacks it.
pub(super) fn install(chroot: Chroot, homepage: &str) -> Result<(), Failure> {
    let (release, layout) = known(homepage).ok_or_else(|| {
        let message = format!("There's no known release of {homepage}.");
        Failure::problem("no_release", message)
    })?;
    chroot.run("mkdir", ["--parents", "--", FOLDER])?;
    let unpacked = download(chroot, release).and_then(|()| unpack(chroot, &layout));
    // Also after a failure, because it's large.
    let removed = chroot.run("rm", ["--force", "--", DOWNLOAD]);
    unpacked?;
    removed.map(|_| ())
}

/// Removes what [`install`] unpacked.
pub(in crate::exec) fn remove(chroot: Chroot, homepage: &str) -> Result<(), Failure> {
    let Some((_, layout)) = known(homepage) else {
        return Ok(());
    };
    chroot
        .run("rm", ["--recursive", "--force", "--", layout.folder])
        .map(|_| ())
}

/// Downloads a release, and refuses it when it isn't the pinned one.
fn download(chroot: Chroot, release: &PinnedRelease) -> Result<(), Failure> {
    let url = release.url();
    let file = format!("{TARGET}{DOWNLOAD}");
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
        &url,
    ];
    // With this computer's curl, because the new system may not have one.
    run_with_retries(chroot.runner, &Cmd::new("curl", args))?;
    let checksum = format!("{}  {DOWNLOAD}\n", release.sha256);
    let check = Chroot::command("sha256sum", ["-c", "-"]).input(checksum);
    if succeeded(chroot.runner.run(&check))? {
        return Ok(());
    }
    Err(Failure::problem(
        "unexpected_download",
        format!("The file at {url} isn't the one that tuxsculpt knows, so it wasn't used."),
    ))
}

fn unpack(chroot: Chroot, layout: &Layout) -> Result<(), Failure> {
    let folder = layout.folder;
    // An older version may have files that this one doesn't.
    chroot.run("rm", ["--recursive", "--force", "--", folder])?;
    chroot.run("mkdir", ["--parents", "--", folder])?;
    // Short options, because Alpine's tar only knows those.
    let args = ["-xzf", DOWNLOAD, "-C", folder, "-o", "--strip-components=1"];
    chroot
        .run("tar", args.into_iter().chain(layout.member))
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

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
            install(Chroot { runner: &runner }, homepage).unwrap();
            let (release, _) = known(homepage).unwrap();
            runner.find(&release.url());
            let checksum = format!("{}  {DOWNLOAD}\n", release.sha256);
            assert!(runner.find("sha256sum").has_input(&checksum));
            runner.find(&format!("tar -xzf {DOWNLOAD} -C {folder}"));

            let runner = Recorder::default().fail("sha256sum");
            let failure = install(Chroot { runner: &runner }, homepage);
            let Err(Failure::Problem(problem)) = failure else {
                panic!("it should fail");
            };
            assert_eq!(problem.code, "unexpected_download");
            assert!(!runner.lines().concat().contains("tar "));
            // It isn't left behind.
            runner.find(&format!("rm --force -- {DOWNLOAD}"));
        }
    }

    #[test]
    fn a_release_that_is_not_wanted_anymore_is_removed() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        remove(chroot, PROTON_GE).unwrap();
        remove(chroot, "https://github.com/someone/else").unwrap();
        assert_eq!(runner.lines().len(), 1);
        runner.find(&format!("rm --recursive --force -- {PROTON}"));
    }

    #[test]
    fn releases_that_nobody_checked_are_not_installed() {
        assert!(is_known(LIMINE) && is_known(PROTON_GE));
        assert!(!is_known("https://github.com/someone/else"));
    }

    #[test]
    fn a_release_can_have_its_own_name() {
        let url = |homepage| known(homepage).unwrap().0.url();
        assert!(url(LIMINE).contains("/releases/download/v"));
        assert!(url(PROTON_GE).contains("/releases/download/GE-Proton"));
    }
}
