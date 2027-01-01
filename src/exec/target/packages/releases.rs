//! Releases that projects publish on their own site, in the version that the catalog pins.

use std::{collections::BTreeSet, ffi::OsStr, path::Path, slice};

use crate::{
    catalog::{Catalog, PinnedRelease},
    config::system::DistroName,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        succeeded,
        target::{
            boot::limine,
            chroot::Chroot,
            distros::{apt, fedora, inventory},
            packages::mainline,
        },
    },
    readiness::support::MAINLINE,
};

/// Where a release is downloaded to on the new system. This computer may only have memory to keep
/// it in, and Proton-GE takes 600 MB.
const FOLDER: &str = "/var/lib/tuxsculpt";
/// The start of the file's name. The end says what kind of file it is, which the package managers
/// need.
const DOWNLOAD: &str = "/var/lib/tuxsculpt/download";
const PROGRAMS: &str = "/usr/local/bin";
const LOCAL: &str = "/usr/local";
/// Where Steam finds it as a compatibility tool, for every user. The name stays the same in every
/// version, so that a newer one replaces it.
const PROTON: &str = "/usr/share/steam/compatibilitytools.d/tuxsculpt-proton-ge";

const NEOVIM: &str = "/usr/local/lib/neovim";
const AIMP: &str = "/opt/aimp";
/// Where packages add their menu entries. Apps are installed before the desktop, so nothing may have
/// made it yet, and AIMP's package fails without it.
const MENU: &str = "/usr/share/applications";

/// What to do with a release.
enum Layout {
    /// Unpack it into a folder of its own, without the folder it's packed in.
    Folder {
        folder: &'static str,
        /// Only this file, instead of everything.
        member: Option<&'static str>,
    },
    /// Unpack it into a folder of its own, and link to its program in [`PROGRAMS`]. For programs that
    /// find their other files next to themselves.
    Linked {
        folder: &'static str,
        program: &'static str,
    },
    /// Unpack fonts, which aren't packed in a folder, into a folder of their own where every app finds
    /// them.
    Fonts(&'static str),
    /// Take programs out of it, by their paths in it, for every user.
    Programs(&'static [&'static str]),
    /// It's a program itself, and gets this name.
    Program(&'static str),
    /// Unpack it into [`LOCAL`], where it only has these paths.
    Local(&'static [&'static str]),
    /// Install it as a package.
    Package {
        name: &'static str,
        /// Its folder, when everyone could change the programs in it.
        writable: Option<&'static str>,
    },
}

/// Returns the pinned release from the project at `homepage`, and what to do with it. `None` when it
/// can't be installed yet.
fn known(homepage: &str) -> Option<(&'static PinnedRelease, Layout)> {
    let package = |name| Layout::Package {
        name,
        writable: None,
    };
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
        "apps.catalog.aimp" => Layout::Package {
            name: "aimp",
            writable: Some(AIMP),
        },
        "apps.catalog.deadbeef" => package("deadbeef-static"),
        "apps.catalog.helm" => Layout::Programs(&["linux-amd64/helm"]),
        "apps.catalog.k9s" => Layout::Programs(&["k9s"]),
        "apps.catalog.kind" => Layout::Program("kind"),
        "apps.catalog.kubectl" => Layout::Program("kubectl"),
        "apps.catalog.lazydocker" => Layout::Programs(&["lazydocker"]),
        "apps.catalog.lazygit" => Layout::Programs(&["lazygit"]),
        "apps.catalog.ollama" => Layout::Local(&["bin/ollama", "lib/ollama"]),
        "apps.catalog.neovim" => Layout::Linked {
            folder: NEOVIM,
            program: "bin/nvim",
        },
        "apps.catalog.yazi" => Layout::Programs(&[
            "yazi-x86_64-unknown-linux-musl/ya",
            "yazi-x86_64-unknown-linux-musl/yazi",
        ]),
        "apps.catalog.zellij" => Layout::Programs(&["zellij"]),
        "apps.catalog.docker-desktop" => package("docker-desktop"),
        "desktop.file_managers.sigma-file-manager" => package("sigma-file-manager"),
        "fonts.families.cascadia-code-nerd" => {
            Layout::Fonts("/usr/local/share/fonts/cascadia-code-nerd")
        }
        "fonts.families.fira-code-nerd" => Layout::Fonts("/usr/local/share/fonts/fira-code-nerd"),
        "fonts.families.hack-nerd" => Layout::Fonts("/usr/local/share/fonts/hack-nerd"),
        "fonts.families.jetbrains-mono-nerd" => {
            Layout::Fonts("/usr/local/share/fonts/jetbrains-mono-nerd")
        }
        "fonts.families.meslo-nerd" => Layout::Fonts("/usr/local/share/fonts/meslo-nerd"),
        "fonts.families.nerd-symbols" => Layout::Fonts("/usr/local/share/fonts/nerd-symbols"),
        _ => return None,
    };
    Some((release, layout))
}

/// Downloads the pinned release of the project at `homepage`, checks it, and installs it.
pub(in crate::exec::target) fn install(
    chroot: Chroot,
    distro: DistroName,
    homepage: &str,
) -> Result<(), Failure> {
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
        Layout::Linked { folder, program } => unpack(chroot, &path, folder, None).and_then(|()| {
            chroot.run("mkdir", ["--parents", "--", PROGRAMS])?;
            let program_path = format!("{folder}/{program}");
            let link = installed_at(program);
            let args = ["--symbolic", "--force", "--", &program_path, &link];
            chroot.run("ln", args).map(|_| ())
        }),
        Layout::Fonts(folder) => unpack_fonts(chroot, &path, folder),
        Layout::Programs(programs) => take_programs(chroot, &path, programs),
        Layout::Program(name) => install_program(chroot, &path, name),
        Layout::Local(paths) => unpack_local(chroot, &path, paths),
        Layout::Package { writable, .. } => install_package(chroot, distro, &path, writable),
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
    if homepage == MAINLINE {
        return mainline::remove(chroot, distro, None);
    }
    let Some((_, layout)) = known(homepage) else {
        return Ok(());
    };
    match layout {
        Layout::Folder { folder, .. } | Layout::Fonts(folder) => chroot
            .run("rm", ["--recursive", "--force", "--", folder])
            .map(|_| ()),
        Layout::Linked { folder, program } => {
            let link = installed_at(program);
            let args = ["--recursive", "--force", "--", folder, &link];
            chroot.run("rm", args).map(|_| ())
        }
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
        Layout::Program(name) => chroot
            .run("rm", ["--force", "--", &installed_at(name)])
            .map(|_| ()),
        Layout::Local(paths) => remove_local(chroot, paths),
        Layout::Package { name, .. } => {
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
    empty(chroot, folder)?;
    // Short options, because Alpine's tar only knows those.
    let args = ["-xzf", archive, "-C", folder, "-o", "--strip-components=1"];
    chroot
        .run("tar", args.into_iter().chain(member))
        .map(|_| ())
}

/// Unpacks fonts packed with xz.
fn unpack_fonts(chroot: Chroot, archive: &str, folder: &str) -> Result<(), Failure> {
    empty(chroot, folder)?;
    chroot
        .run("tar", ["-xJf", archive, "-C", folder, "-o"])
        .map(|_| ())
}

/// Makes an empty folder, because an older version may have files that a newer one doesn't.
fn empty(chroot: Chroot, folder: &str) -> Result<(), Failure> {
    chroot.run("rm", ["--recursive", "--force", "--", folder])?;
    chroot.run("mkdir", ["--parents", "--", folder]).map(|_| ())
}

/// Unpacks an archive packed with zstd into [`LOCAL`].
fn unpack_local(chroot: Chroot, archive: &str, paths: &[&str]) -> Result<(), Failure> {
    // An older version may have files that this one doesn't.
    remove_local(chroot, paths)?;
    let args = ["--zstd", "-xf", archive, "-C", LOCAL, "-o"];
    chroot.run("tar", args).map(|_| ())
}

/// Removes what [`unpack_local`] unpacked.
fn remove_local(chroot: Chroot, paths: &[&str]) -> Result<(), Failure> {
    let paths: Vec<_> = paths.iter().map(|path| format!("{LOCAL}/{path}")).collect();
    let args = ["--recursive", "--force", "--"].into_iter();
    chroot
        .run("rm", args.chain(paths.iter().map(String::as_str)))
        .map(|_| ())
}

/// Installs a package file. Only root can change what's in the folder `writable` afterwards.
fn install_package(
    chroot: Chroot,
    distro: DistroName,
    file: &str,
    writable: Option<&str>,
) -> Result<(), Failure> {
    chroot.run("mkdir", ["--parents", "--", MENU])?;
    let file = file.to_owned();
    if distro.uses_apt() {
        apt::install_packages(chroot, slice::from_ref(&file))?;
    } else {
        fedora::install_packages(chroot, slice::from_ref(&file))?;
    }
    let Some(folder) = writable else {
        return Ok(());
    };
    chroot
        .run("chmod", ["--recursive", "go-w", "--", folder])
        .map(|_| ())
}

/// Installs a downloaded program for every user.
fn install_program(chroot: Chroot, file: &str, name: &str) -> Result<(), Failure> {
    chroot.run("mkdir", ["--parents", "--", PROGRAMS])?;
    let program = installed_at(name);
    // Short options, because Alpine's install only knows those.
    let args = ["-o", "root", "-g", "root", "-m", "0755", file, &program];
    chroot.run("install", args).map(|_| ())
}

/// Unpacks only the programs of an archive, without their folders.
fn take_programs(chroot: Chroot, archive: &str, programs: &[&str]) -> Result<(), Failure> {
    chroot.run("mkdir", ["--parents", "--", PROGRAMS])?;
    let depth = programs.first().map_or(0, |path| path.matches('/').count());
    let strip = format!("--strip-components={depth}");
    let programs = programs.iter().copied();
    if Path::new(archive).extension() == Some(OsStr::new("zip")) {
        let args = ["-q", "-o", "-j", archive].into_iter().chain(programs);
        return chroot
            .run("unzip", args.chain(["-d", PROGRAMS]))
            .map(|_| ());
    }
    let args = ["-xzf", archive, "-C", PROGRAMS, "-o", &strip];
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
            "tar -xzf {DOWNLOAD}.gz -C /usr/local/bin -o --strip-components=0 lazygit"
        ));
        install("https://github.com/helm/helm");
        runner.find("-o --strip-components=1 linux-amd64/helm");
        install("https://github.com/sxyazi/yazi");
        let yazi = runner.find("unzip").to_string();
        assert!(yazi.ends_with("/yazi -d /usr/local/bin"), "{yazi}");
        remove(chroot, DistroName::Fedora, "https://github.com/sxyazi/yazi").unwrap();
        runner.find("rm --force -- /usr/local/bin/ya /usr/local/bin/yazi");
    }

    #[test]
    fn a_release_can_be_the_program_itself() {
        const KIND: &str = "https://github.com/kubernetes-sigs/kind";
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        install(chroot, DistroName::Gentoo, KIND).unwrap();
        runner.find(&format!(
            "install -o root -g root -m 0755 {DOWNLOAD}.kind-linux-amd64 /usr/local/bin/kind"
        ));
        remove(chroot, DistroName::Gentoo, KIND).unwrap();
        runner.find("rm --force -- /usr/local/bin/kind");
    }

    #[test]
    fn a_font_goes_where_every_app_finds_it() {
        const FONT: &str =
            "https://github.com/ryanoasis/nerd-fonts/tree/master/patched-fonts/FiraCode";
        const FOLDER: &str = "/usr/local/share/fonts/fira-code-nerd";
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        install(chroot, DistroName::Gentoo, FONT).unwrap();
        // The archive has no folder to leave out.
        let unpacked = runner.find("tar ").to_string();
        let args = format!("tar -xJf {DOWNLOAD}.xz -C {FOLDER} -o");
        assert!(unpacked.ends_with(&args), "{unpacked}");
        remove(chroot, DistroName::Gentoo, FONT).unwrap();
        let removed = runner.lines().pop().unwrap();
        assert!(removed.ends_with(&format!("-- {FOLDER}")), "{removed}");
    }

    #[test]
    fn neovim_stays_with_its_own_files() {
        const HOMEPAGE: &str = "https://github.com/neovim/neovim";
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        install(chroot, DistroName::Debian, HOMEPAGE).unwrap();
        runner.find(&format!(
            "tar -xzf {DOWNLOAD}.gz -C {NEOVIM} -o --strip-components=1"
        ));
        runner.find(&format!(
            "ln --symbolic --force -- {NEOVIM}/bin/nvim /usr/local/bin/nvim"
        ));
        remove(chroot, DistroName::Debian, HOMEPAGE).unwrap();
        runner.find(&format!(
            "rm --recursive --force -- {NEOVIM} /usr/local/bin/nvim"
        ));
    }

    #[test]
    fn ollama_goes_next_to_other_local_programs_and_goes_again() {
        const OLLAMA: &str = "https://github.com/ollama/ollama";
        const REMOVE: &str =
            "rm --recursive --force -- /usr/local/bin/ollama /usr/local/lib/ollama";
        let runner = Recorder::default();
        install(Chroot { runner: &runner }, DistroName::Debian, OLLAMA).unwrap();
        runner.find(REMOVE);
        runner.find(&format!("tar --zstd -xf {DOWNLOAD}.zst -C /usr/local -o"));
        let runner = Recorder::default();
        remove(Chroot { runner: &runner }, DistroName::Debian, OLLAMA).unwrap();
        runner.find(REMOVE);
    }

    #[test]
    fn aimp_gets_the_menu_s_folder_and_only_root_can_change_it() {
        for distro in [DistroName::Debian, DistroName::Fedora] {
            let runner = Recorder::default();
            let chroot = Chroot { runner: &runner };
            install(chroot, distro, "https://www.aimp.ru/").unwrap();
            let lines = runner.lines();
            let at = |part: &str| lines.iter().position(|line| line.contains(part)).unwrap();
            let installed = at(" install --");
            assert!(at("mkdir --parents -- /usr/share/applications") < installed);
            assert!(installed < at("chmod --recursive go-w -- /opt/aimp"));
        }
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
