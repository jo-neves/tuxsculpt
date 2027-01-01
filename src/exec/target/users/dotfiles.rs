//! The user's own dotfiles, and ready-made Neovim setups.

use std::collections::BTreeSet;

use super::home::Home;
use crate::{
    config::desktop::DotfilesMethod,
    exec::{Failure, command::run_with_retries, succeeded, target::chroot::Chroot},
};

/// Where the repository stays, so that the user can update it later.
const FOLDER: &str = ".dotfiles";
const CHEZMOI_FOLDER: &str = ".local/share/chezmoi";
const YADM_FOLDER: &str = ".local/share/yadm/repo.git";
const SCRIPT: &str = "install.sh";
const NEOVIM_FOLDER: &str = ".config/nvim";
/// Files for Git, its hosts, Stow and editors. They say nothing about the layout. Matched by whole
/// name, so that `.gitconfig` still counts.
const NOT_DOTFILES: [&str; 11] = [
    ".gitattributes",
    ".github",
    ".gitignore",
    ".gitkeep",
    ".gitlab",
    ".gitlab-ci.yml",
    ".gitmodules",
    ".stow-local-ignore",
    ".stowrc",
    ".editorconfig",
    ".pre-commit-config.yaml",
];

/// What to apply, and how.
pub(in crate::exec) struct Dotfiles<'a> {
    pub(in crate::exec) user: &'a str,
    pub(in crate::exec) repo: &'a str,
    /// A branch, tag or commit.
    pub(in crate::exec) reference: Option<&'a str>,
    pub(in crate::exec) method: DotfilesMethod,
    /// Folders to apply, for `stow`. All of them when empty.
    pub(in crate::exec) packages: &'a [String],
}

/// Applies the dotfiles. They replace files that are already there, such as the ones of the
/// built-in shell setup.
pub(in crate::exec) fn apply(chroot: Chroot, dotfiles: &Dotfiles) -> Result<(), Failure> {
    let home = Home {
        chroot,
        user: dotfiles.user,
    };
    match dotfiles.method {
        DotfilesMethod::Yadm => return yadm(home, dotfiles),
        DotfilesMethod::Bare => return bare(home, dotfiles),
        _ => {}
    }
    clone(home, dotfiles.repo, &[], FOLDER)?;
    if let Some(reference) = dotfiles.reference {
        home.run(
            "git",
            &["-C", FOLDER, "checkout", "--quiet", reference, "--"],
        )?;
    }
    // Apart from the clone, which can't be tried again once its folder is there.
    download_submodules(home)?;
    let list = ["-C", FOLDER, "ls-files", "-z", "--recurse-submodules"];
    let listed = home.run("git", &list)?;
    let files: Vec<_> = listed.split('\0').filter(|file| !file.is_empty()).collect();
    let method = match dotfiles.method {
        DotfilesMethod::Auto => detect(&files)
            .map_err(|message| Failure::in_config("unknown_dotfiles_layout", message.to_owned()))?,
        method => method,
    };
    match method {
        DotfilesMethod::Chezmoi => chezmoi(home),
        DotfilesMethod::Script => script(home),
        DotfilesMethod::Stow => stow(home, &files, dotfiles.packages),
        _ => copy(home),
    }
}

/// Moves a folder in the home folder out of the way, if there is one. It may have work that's nowhere
/// else.
fn set_aside(home: Home, folder: &str) -> Result<(), Failure> {
    if succeeded(home.run("test", &["-e", folder]))? {
        let kept = format!("{folder}.before-tuxsculpt");
        let options = ["--backup=numbered", "--no-target-directory", "--"];
        home.run("mv", &[&options[..], &[folder, &kept]].concat())?;
    }
    // A link that leads nowhere can still be there.
    home.run("rm", &["--force", "--", folder]).map(|_| ())
}

/// Copies a repository to `folder` in the home folder, and sets aside what's there.
fn clone(home: Home, repo: &str, options: &[&str], folder: &str) -> Result<(), Failure> {
    set_aside(home, folder)?;
    let args = [
        ["clone", "--quiet"].as_slice(),
        options,
        &["--", repo, folder],
    ]
    .concat();
    let path = home.path();
    let command = Chroot::command_as(home.user, &path, &path, "git", args);
    run_with_retries(home.chroot.runner, &command).map(|_| ())
}

/// Downloads the repositories inside the dotfiles.
fn download_submodules(home: Home) -> Result<(), Failure> {
    let args = ["-C", FOLDER, "submodule", "update", "--init", "--recursive"];
    let path = home.path();
    let command = Chroot::command_as(home.user, &path, &path, "git", args);
    run_with_retries(home.chroot.runner, &command).map(|_| ())
}

/// Finds out how a repository is meant to be applied, from the files in it. Fails with a message
/// for the user when the layout is unknown, or could be either a copy or Stow packages.
fn detect(files: &[&str]) -> Result<DotfilesMethod, &'static str> {
    let is_chezmoi = |file: &&str| file.starts_with("dot_") || file.starts_with(".chezmoi");
    if files.iter().any(is_chezmoi) {
        return Ok(DotfilesMethod::Chezmoi);
    }
    if files.contains(&SCRIPT) {
        return Ok(DotfilesMethod::Script);
    }
    let is_in_home = |file: &&str| {
        let name = file.split_once('/').map_or(*file, |(folder, _)| folder);
        name.starts_with('.') && !NOT_DOTFILES.contains(&name)
    };
    let is_package = |file: &&str| {
        file.split_once('/').is_some_and(|(folder, inside)| {
            let top = inside.split_once('/').map_or(inside, |(top, _)| top);
            // Such as `docs/.gitkeep`, which doesn't make `docs` a package.
            !folder.starts_with('.') && top.starts_with('.') && !NOT_DOTFILES.contains(&top)
        })
    };
    // Guessing wrong would put package folders in the home folder, or leave dotfiles out.
    match (files.iter().any(is_in_home), files.iter().any(is_package)) {
        (true, true) => Err(
            "The dotfiles have both Stow package folders and dotfiles at the top, so tuxsculpt can't tell how they're applied. Set \"dotfiles.method\" to \"stow\" or \"copy\".",
        ),
        (true, false) => Ok(DotfilesMethod::Copy),
        (false, true) => Ok(DotfilesMethod::Stow),
        (false, false) => Err(
            "The layout of the dotfiles isn't one that tuxsculpt knows. Set \"dotfiles.method\" to how they're applied.",
        ),
    }
}

/// Moves the repository to where chezmoi expects it, and applies it.
fn chezmoi(home: Home) -> Result<(), Failure> {
    set_aside(home, CHEZMOI_FOLDER)?;
    home.run("mkdir", &["--parents", "--", ".local/share"])?;
    home.run("mv", &["--", FOLDER, CHEZMOI_FOLDER])?;
    // Nobody is there to answer questions.
    let args = ["init", "--apply", "--force", "--no-tty", "--promptDefaults"];
    // Debian and Ubuntu don't package it, so it's in the user's own folder there.
    let run = "PATH=$HOME/.local/bin:$PATH exec chezmoi \"$@\"";
    home.run("sh", &[&["-c", run, "sh"], &args[..]].concat())
        .map(|_| ())
}

/// Runs the repository's own install script.
fn script(home: Home) -> Result<(), Failure> {
    let folder = format!("{}/{FOLDER}", home.path());
    home.run("chmod", &["u+x", "--", &format!("{FOLDER}/{SCRIPT}")])?;
    let script = format!("./{SCRIPT}");
    let command = Chroot::command_as(home.user, &home.path(), &folder, &script, []);
    home.chroot.runner.run(&command).map(|_| ())
}

/// Links the chosen folders into the home folder with GNU Stow.
fn stow(home: Home, files: &[&str], chosen: &[String]) -> Result<(), Failure> {
    let folders: BTreeSet<_> = files
        .iter()
        .filter_map(|file| file.split_once('/'))
        .map(|(folder, _)| folder)
        .filter(|folder| !folder.starts_with('.'))
        .collect();
    let packages: Vec<_> = if chosen.is_empty() {
        folders.into_iter().collect()
    } else {
        chosen.iter().map(String::as_str).collect()
    };
    // stow refuses to replace files.
    let replaced: Vec<_> = files
        .iter()
        .filter_map(|file| file.split_once('/'))
        .filter(|(folder, _)| packages.contains(folder))
        .map(|(_, file)| file)
        .collect();
    if !replaced.is_empty() {
        home.run("rm", &[&["--force", "--"], replaced.as_slice()].concat())?;
        // After an interrupted install, a folder in the home folder can be a link into the
        // repository, so this also removed files from it.
        home.run("git", &["-C", FOLDER, "reset", "--hard", "--quiet"])?;
        let each = "git reset --hard --quiet";
        let restore = [
            "-C",
            FOLDER,
            "submodule",
            "--quiet",
            "foreach",
            "--recursive",
        ];
        home.run("git", &[restore.as_slice(), &[each]].concat())?;
    }
    let options = ["--dir", FOLDER, "--target", ".", "--"];
    home.run("stow", &[&options, packages.as_slice()].concat())
        .map(|_| ())
}

/// Copies the repository's files into the home folder.
fn copy(home: Home) -> Result<(), Failure> {
    let target = format!("--prefix={}/", home.path());
    let args = ["-C", FOLDER, "checkout-index", "--all", "--force", &target];
    home.run("git", &args)?;
    // `checkout-index` leaves out what's in submodules. Git sets `$displaypath` for each one.
    let each = format!(
        "git checkout-index --all --force --prefix=\"{}/$displaypath/\"",
        home.path()
    );
    let args = [
        "-C",
        FOLDER,
        "submodule",
        "--quiet",
        "foreach",
        "--recursive",
        &each,
    ];
    home.run("git", &args).map(|_| ())
}

/// Uses the home folder as the work tree of a bare repository.
fn bare(home: Home, dotfiles: &Dotfiles) -> Result<(), Failure> {
    clone(home, dotfiles.repo, &["--bare"], FOLDER)?;
    let git = |args: &[&str]| {
        let folders = ["--git-dir", FOLDER, "--work-tree", "."];
        home.run("git", &[&folders, args].concat())
    };
    git(&[
        "checkout",
        "--force",
        dotfiles.reference.unwrap_or("HEAD"),
        "--",
    ])?;
    // Otherwise every other file in the home folder would be listed.
    git(&["config", "status.showUntrackedFiles", "no"]).map(|_| ())
}

/// Lets yadm clone and apply the repository.
fn yadm(home: Home, dotfiles: &Dotfiles) -> Result<(), Failure> {
    const BOOTSTRAP: &str = ".config/yadm/bootstrap";
    set_aside(home, YADM_FOLDER)?;
    let path = home.path();
    let args = ["clone", "--no-bootstrap", "-f", dotfiles.repo];
    let command = Chroot::command_as(home.user, &path, &path, "yadm", args);
    run_with_retries(home.chroot.runner, &command)?;
    let reference = dotfiles.reference.unwrap_or("HEAD");
    home.run("yadm", &["checkout", "--force", reference, "--"])?;
    match home.run("test", &["-x", BOOTSTRAP]) {
        Ok(_) => home.run("yadm", &["bootstrap"]).map(|_| ()),
        Err(Failure::Problem(_)) => Ok(()),
        Err(Failure::Cancelled) => Err(Failure::Cancelled),
    }
}

/// Copies a Neovim setup for each of the users. It becomes the user's own, without the project's
/// history.
pub(in crate::exec) fn install_neovim_setup(
    chroot: Chroot,
    users: &[String],
    repo: &str,
) -> Result<(), Failure> {
    for user in users {
        let home = Home { chroot, user };
        home.run("mkdir", &["--parents", "--", ".config"])?;
        clone(home, repo, &["--depth=1"], NEOVIM_FOLDER)?;
        let history = format!("{NEOVIM_FOLDER}/.git");
        home.run("rm", &["--recursive", "--force", "--", &history])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    const REPO: &str = "https://example.com/dots.git";

    fn run(runner: Recorder, method: DotfilesMethod, packages: &[String]) -> Recorder {
        let dotfiles = Dotfiles {
            user: "ana",
            repo: REPO,
            reference: Some("main"),
            method,
            packages,
        };
        apply(Chroot { runner: &runner }, &dotfiles).unwrap();
        runner
    }

    #[test]
    fn the_layout_decides_the_method() {
        for (files, expected) in [
            (&["README.md", "dot_zshrc"][..], DotfilesMethod::Chezmoi),
            (&[".chezmoiroot", "home/dot_zshrc"], DotfilesMethod::Chezmoi),
            (&["install.sh", "zsh/.zshrc"], DotfilesMethod::Script),
            (
                &[".gitignore", ".config/nvim/init.lua"],
                DotfilesMethod::Copy,
            ),
            (
                &[".gitignore", "nvim/.config/nvim/init.lua"],
                DotfilesMethod::Stow,
            ),
            (&["README.md", ".gitconfig"], DotfilesMethod::Copy),
            (&[".github/x.yml", ".config/.keep"], DotfilesMethod::Copy),
            (&[".zshrc", "docs/.gitkeep"], DotfilesMethod::Copy),
            (&[".stowrc", "zsh/.zshrc"], DotfilesMethod::Stow),
        ] {
            assert_eq!(detect(files), Ok(expected), "{files:?}");
        }
    }

    #[test]
    fn a_layout_that_isnt_clear_isnt_guessed() {
        for files in [
            &["README.md", "docs/setup.md", ".github/x.yml"][..],
            // Stow packages next to dotfiles that Copy would apply.
            &["zsh/.zshrc", "nvim/.config/nvim/init.lua", ".stylua.toml"],
        ] {
            assert!(detect(files).is_err(), "{files:?}");
        }
    }

    #[test]
    fn a_mixed_layout_says_what_to_do() {
        let runner = Recorder::default().answer("ls-files", "zsh/.zshrc\0.envrc\0");
        let dotfiles = Dotfiles {
            user: "ana",
            repo: REPO,
            reference: None,
            method: DotfilesMethod::Auto,
            packages: &[],
        };
        let result = apply(Chroot { runner: &runner }, &dotfiles);
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "unknown_dotfiles_layout");
        assert!(
            problem.message.contains("dotfiles.method"),
            "{}",
            problem.message
        );
        assert!(!runner.lines().concat().contains("checkout-index"));
    }

    #[test]
    fn everything_runs_as_the_user() {
        for method in [
            DotfilesMethod::Stow,
            DotfilesMethod::Chezmoi,
            DotfilesMethod::Yadm,
            DotfilesMethod::Bare,
            DotfilesMethod::Copy,
            DotfilesMethod::Script,
        ] {
            for line in run(Recorder::default(), method, &[]).lines() {
                assert!(line.contains("runuser --user ana"), "{method:?}: {line}");
            }
        }
    }

    #[test]
    fn a_folder_that_is_there_is_set_aside() {
        let set_aside = "mv --backup=numbered --no-target-directory -- ";
        let runner = run(Recorder::default(), DotfilesMethod::Chezmoi, &[]);
        runner.find(&format!("{set_aside}.dotfiles .dotfiles.before-tuxsculpt"));
        runner.find(&format!(
            "{set_aside}{CHEZMOI_FOLDER} {CHEZMOI_FOLDER}.before-tuxsculpt"
        ));
        assert!(!runner.lines().concat().contains("rm --recursive"));

        let runner = Recorder::default().fail("test -e");
        let runner = run(runner, DotfilesMethod::Copy, &[]);
        assert!(!runner.lines().concat().contains(set_aside));
    }

    #[test]
    fn yadm_keeps_the_repository_that_is_there() {
        let lines = run(Recorder::default(), DotfilesMethod::Yadm, &[]).lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        let folder = ".local/share/yadm/repo.git";
        let kept = at(&format!("-- {folder} {folder}.before-tuxsculpt"));
        assert!(kept < at("yadm clone"), "{lines:#?}");
    }

    #[test]
    fn a_neovim_setup_only_goes_to_its_users() {
        let runner = Recorder::default();
        let users = ["rui".to_owned()];
        install_neovim_setup(Chroot { runner: &runner }, &users, REPO).unwrap();
        runner.find("git clone --quiet --depth=1");
        for line in runner.lines() {
            assert!(line.contains("runuser --user rui"), "{line}");
        }
    }

    #[test]
    fn copy_includes_submodules() {
        let runner = run(Recorder::default(), DotfilesMethod::Copy, &[]);
        runner.find("--prefix=\\\"/home/ana/$displaypath/\\\"");
    }

    #[test]
    fn stow_replaces_files_of_the_built_in_setup() {
        let files = "zsh/.zshrc\0nvim/.config/nvim/init.lua\0README.md\0";
        let runner = Recorder::default().answer("ls-files", files);
        let runner = run(runner, DotfilesMethod::Stow, &["zsh".to_owned()]);
        runner.find("rm --force -- .zshrc");
        runner.find("stow --dir .dotfiles --target . -- zsh");
        let lines = runner.lines().concat();
        assert!(!lines.contains("init.lua"), "{lines}");
    }

    #[test]
    fn stow_restores_what_removing_took_from_the_repository() {
        let runner = Recorder::default().answer("ls-files", "zsh/.zshrc\0");
        let lines = run(runner, DotfilesMethod::Stow, &[]).lines();
        let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        assert!(at("rm --force -- .zshrc") < at("reset --hard"));
        assert!(at("reset --hard") < at("stow --dir"));
    }

    #[test]
    fn submodules_are_downloaded_without_a_reference_too() {
        let runner = Recorder::default();
        let dotfiles = Dotfiles {
            user: "ana",
            repo: REPO,
            reference: None,
            method: DotfilesMethod::Copy,
            packages: &[],
        };
        apply(Chroot { runner: &runner }, &dotfiles).unwrap();
        runner.find("submodule update --init --recursive");
        runner.find("ls-files -z --recurse-submodules");
    }

    #[test]
    fn stow_applies_every_folder_by_default() {
        let runner =
            Recorder::default().answer("ls-files", "zsh/.zshrc\0git/.gitconfig\0.github/x\0");
        let runner = run(runner, DotfilesMethod::Stow, &[]);
        runner.find("stow --dir .dotfiles --target . -- git zsh");
    }

    #[test]
    fn an_unknown_layout_says_what_to_do() {
        let runner = Recorder::default().answer("ls-files", "README.md\0");
        let dotfiles = Dotfiles {
            user: "ana",
            repo: REPO,
            reference: None,
            method: DotfilesMethod::Auto,
            packages: &[],
        };
        let result = apply(Chroot { runner: &runner }, &dotfiles);
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "unknown_dotfiles_layout");
    }

    #[test]
    fn yadm_only_runs_a_bootstrap_that_exists() {
        let runner = run(
            Recorder::default().fail("test -x"),
            DotfilesMethod::Yadm,
            &[],
        );
        assert!(
            !runner
                .lines()
                .iter()
                .any(|line| line.ends_with("yadm bootstrap"))
        );
        let runner = run(Recorder::default(), DotfilesMethod::Yadm, &[]);
        runner.find("yadm bootstrap");
    }
}
