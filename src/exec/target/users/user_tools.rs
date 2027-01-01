//! Programming tools and apps that are installed in the home folder of each user, with only their
//! permissions.

use std::fmt::Write as _;

use super::{
    home::{Home, accounts},
    shell_of,
};
use crate::{
    config::security::{Account, LoginShell},
    exec::{Failure, command::run_with_retries, succeeded, target::chroot::Chroot},
    resolve::Resolved,
};

/// Lets shells find the tools. The recipes read it too, because they build on each other.
const PATHS: &str = "/etc/profile.d/tuxsculpt-tools.sh";
const PATHS_SCRIPT: &str = include_str!("../../../../assets/dev_envs/paths.sh");
const FISH_PATHS: &str = "/etc/fish/conf.d/tuxsculpt-tools.fish";
/// fish and Nushell can't read [`PATHS`], so they ask `sh` what it does. They keep working without that
/// file, because it can be removed before theirs.
const FISH_SCRIPT: &str = "\
# Written by tuxsculpt. Finds the programs in this user's home folder.
if test -r /etc/profile.d/tuxsculpt-tools.sh
    set --export --path PATH (sh -c '. /etc/profile.d/tuxsculpt-tools.sh; echo \"$PATH\"')
    for name in DOTNET_ROOT JAVA_HOME
        set --local folder (sh -c \". /etc/profile.d/tuxsculpt-tools.sh; printenv $name\")
        test -n \"$folder\"; and set --export --global $name $folder
    end
end
";
const NUSHELL_PATHS: &str = ".local/share/nushell/vendor/autoload/tuxsculpt-tools.nu";
const NUSHELL_SCRIPT: &str = "\
# Written by tuxsculpt. Finds the programs in this user's home folder.
if ('/etc/profile.d/tuxsculpt-tools.sh' | path exists) {
    $env.PATH = (^sh -c '. /etc/profile.d/tuxsculpt-tools.sh; echo \"$PATH\"' | str trim | split row ':')
    let dotnet = (^sh -c '. /etc/profile.d/tuxsculpt-tools.sh; echo \"$DOTNET_ROOT\"' | str trim)
    if $dotnet != '' { $env.DOTNET_ROOT = $dotnet }
    let java = (^sh -c '. /etc/profile.d/tuxsculpt-tools.sh; echo \"$JAVA_HOME\"' | str trim)
    if $java != '' { $env.JAVA_HOME = $java }
}
";
/// Debian's zsh doesn't read `/etc/profile`, unlike the other distros'.
const ZSH_PROFILE: &str = ".zprofile";
const ZSH_SCRIPT: &str =
    "[ ! -r /etc/profile.d/tuxsculpt-tools.sh ] || . /etc/profile.d/tuxsculpt-tools.sh\n";
const RECIPES: &str = include_str!("../../../../assets/dev_envs/tools.sh");
/// mise reads the user's own `~/.config/mise/config.toml` after this file, so that one wins.
const MISE_TOOLS: &str = ".config/mise/conf.d/tuxsculpt.toml";

/// Lets every user's shell find what's in their home folder.
fn write_paths(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    chroot.write(PATHS, "0644", PATHS_SCRIPT)?;
    accounts(resolved).try_for_each(|account| write_shell_paths(chroot, resolved, account))
}

/// Lets the shell of a user who's there already find the tools, because the shell may have changed.
/// Does nothing on a system without tools.
pub(in crate::exec::target) fn update_shell(
    chroot: Chroot,
    resolved: &Resolved,
    account: &Account,
) -> Result<(), Failure> {
    if !succeeded(chroot.run("test", ["-e", PATHS]))? {
        return Ok(());
    }
    write_shell_paths(chroot, resolved, account)
}

/// Writes what a user's shell needs besides [`PATHS`].
fn write_shell_paths(
    chroot: Chroot,
    resolved: &Resolved,
    account: &Account,
) -> Result<(), Failure> {
    let home = Home {
        chroot,
        user: account.name.as_str(),
    };
    match shell_of(resolved, account) {
        Some(LoginShell::Fish) => chroot.write(FISH_PATHS, "0644", FISH_SCRIPT),
        Some(LoginShell::Nushell) => home.replace(NUSHELL_PATHS, NUSHELL_SCRIPT),
        Some(LoginShell::Zsh) if resolved.target.distro.uses_apt() => {
            home.start_file(ZSH_PROFILE, ZSH_SCRIPT)
        }
        _ => Ok(()),
    }
}

/// Runs a recipe with its arguments for each of the users.
pub(in crate::exec::target) fn install(
    chroot: Chroot,
    resolved: &Resolved,
    users: &[String],
    recipe: &str,
) -> Result<(), Failure> {
    write_paths(chroot, resolved)?;
    for user in users {
        let home = Home { chroot, user }.path();
        let args = ["-s", "--"].into_iter().chain(recipe.split_whitespace());
        let command = Chroot::command_as(user, &home, &home, "bash", args).input(RECIPES);
        run_with_retries(chroot.runner, &command)?;
    }
    Ok(())
}

/// Runs a vendor's install script for each of the users.
pub(in crate::exec::target) fn run_installer(
    chroot: Chroot,
    resolved: &Resolved,
    users: &[String],
    url: &str,
) -> Result<(), Failure> {
    install(chroot, resolved, users, &format!("vendor {url}"))
}

/// Installs exactly these tools with mise for each of the users, and removes the ones it installed
/// for an older list.
pub(in crate::exec::target) fn install_with_mise(
    chroot: Chroot,
    resolved: &Resolved,
    users: &[String],
    tools: &[String],
) -> Result<(), Failure> {
    // The first one builds on tools that the list may also have, such as gem on Ruby.
    const RUN: &str = ". /etc/profile.d/tuxsculpt-tools.sh; exec mise \"$@\"";
    write_paths(chroot, resolved)?;
    for user in users {
        let home = Home { chroot, user };
        home.replace(MISE_TOOLS, mise_tools(tools))?;
        let folder = home.path();
        for args in [["install", "--yes"], ["prune", "--yes"]] {
            // Some languages are large, and their servers slow.
            let sh = ["MISE_HTTP_TIMEOUT=300", "sh", "-c", RUN, "sh"];
            let args = sh.into_iter().chain(args);
            let command = Chroot::command_as(user, &folder, &folder, "env", args);
            run_with_retries(chroot.runner, &command)?;
        }
    }
    Ok(())
}

/// Returns mise's list of tools.
fn mise_tools(tools: &[String]) -> String {
    let mut text = "\
# Written by tuxsculpt. To change a version, use \"mise use --global\", which wins.
[tools]
"
    .to_owned();
    for tool in tools {
        let (name, version) = tool.rsplit_once('@').unwrap_or((tool, "latest"));
        // Writing to a string can't fail.
        let _ = writeln!(text, "\"{name}\" = \"{version}\"");
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn users() -> Vec<String> {
        ["ana", "rui"].map(str::to_owned).to_vec()
    }

    #[test]
    fn a_recipe_runs_as_each_user() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        install(chroot, &resolved(&json!({})), &users(), "uv-tool ruff").unwrap();
        for user in ["ana", "rui"] {
            let run = runner.find(&format!("runuser --user {user}"));
            assert!(run.to_string().ends_with("bash -s -- uv-tool ruff"));
            assert!(run.has_input("uv-tool) uv tool install"));
        }
        runner.find(&format!("/dev/stdin {PATHS}"));
    }

    #[test]
    fn a_recipe_is_tried_again() {
        let runner = Recorder::default().fail("uv-tool");
        let chroot = Chroot { runner: &runner };
        let failed = install(chroot, &resolved(&json!({})), &users(), "uv-tool ruff");
        assert!(failed.is_err());
        let tries = runner.lines();
        let tries = tries.iter().filter(|line| line.contains("uv-tool"));
        assert!(tries.count() > 1);
    }

    #[test]
    fn a_vendor_s_script_never_runs_as_root() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        let url = "https://example.com/install.sh";
        run_installer(chroot, &resolved(&json!({})), &users()[..1], url).unwrap();
        let run = runner.find(&format!("vendor {url}"));
        assert!(run.to_string().contains("runuser --user ana"));
    }

    #[test]
    fn mise_gets_the_whole_list_and_removes_the_rest() {
        let runner = Recorder::default();
        let chroot = Chroot { runner: &runner };
        let tools = ["ruby@3.4", "go:golang.org/x/tools/gopls"].map(str::to_owned);
        install_with_mise(chroot, &resolved(&json!({})), &users()[..1], &tools).unwrap();
        let list = runner.find(&format!("/dev/stdin /home/ana/{MISE_TOOLS}"));
        assert!(list.has_input(
            "[tools]\n\"ruby\" = \"3.4\"\n\"go:golang.org/x/tools/gopls\" = \"latest\"\n"
        ));
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        assert!(position("install --yes") < position("prune --yes"));
    }

    #[test]
    fn every_shell_finds_the_tools() {
        let shells = |distro: &str, shell: &str| {
            let runner = Recorder::default().fail("test -e");
            let changes = json!({
                "distro": { "name": distro },
                "users": { "accounts": [{ "name": "ana", "login_shell": shell }] },
            });
            write_paths(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
            runner.lines().concat()
        };
        assert!(shells("arch", "fish").contains(FISH_PATHS));
        assert!(shells("arch", "nushell").contains(NUSHELL_PATHS));
        assert!(shells("debian", "zsh").contains("/home/ana/.zprofile"));
        assert!(!shells("arch", "zsh").contains(".zprofile"));
        assert!(!shells("arch", "bash").contains("fish"));
    }

    #[test]
    fn the_shell_of_a_profile_finds_the_tools() {
        let runner = Recorder::default();
        let changes = json!({
            "users": { "accounts": [{ "name": "ana" }] },
            "shell": { "profile": "fish-friendly" },
        });
        write_paths(Chroot { runner: &runner }, &resolved(&changes)).unwrap();
        runner.find(FISH_PATHS);
    }

    #[test]
    fn a_new_shell_finds_the_tools_that_are_there() {
        let changes =
            json!({ "users": { "accounts": [{ "name": "ana", "login_shell": "fish" }] } });
        let resolved = resolved(&changes);
        let update = |runner: &Recorder| {
            let account = accounts(&resolved).next().unwrap();
            update_shell(Chroot { runner }, &resolved, account).unwrap();
            runner.lines().concat()
        };
        assert!(update(&Recorder::default()).contains(FISH_PATHS));
        let without = Recorder::default().fail("test -e /etc/profile.d/tuxsculpt-tools.sh");
        assert!(!update(&without).contains(FISH_PATHS));
    }
}
