//! User accounts on the new system.

pub(in crate::exec::target) mod dotfiles;
pub(crate) mod git;
pub(in crate::exec::target) mod handover;
pub(in crate::exec::target) mod home;
pub(in crate::exec::target) mod private;
pub(in crate::exec::target) mod user_tools;

use std::{ops::RangeInclusive, path::Path};

use super::chroot::Chroot;
use crate::{
    config::{
        desktop::ShellProfile,
        security::{Account, LoginShell, PrivilegeTool},
        system::DistroName,
    },
    exec::{Failure, succeeded},
    resolve::Resolved,
};

/// Returns the group whose members can run commands as root.
fn admin_group(distro: DistroName) -> &'static str {
    if distro.uses_apt() { "sudo" } else { "wheel" }
}
/// The IDs that `useradd` gives to people. Lower ones are for the system.
const USER_IDS: RangeInclusive<u32> = 1000..=60_000;

/// Creates a user, or gives an existing one these settings. Does nothing twice, so an interrupted
/// install can continue. [`set_password`] does the rest.
pub(in crate::exec) fn create(
    chroot: Chroot,
    account: &Account,
    tool: PrivilegeTool,
    distro: DistroName,
) -> Result<(), Failure> {
    let name = account.name.as_str();
    let is_admin = account.admin == Some(true);
    if exists(chroot, name)? {
        update(chroot, account, distro)?;
    } else {
        let mut args = vec!["--create-home"];
        if is_admin {
            args.extend(["--groups", admin_group(distro)]);
        }
        // Debian's and Ubuntu's `useradd` would give them `sh`.
        let shell = account
            .login_shell
            .or_else(|| distro.uses_apt().then_some(LoginShell::Bash));
        if let Some(shell) = shell {
            args.extend(["--shell", shell_path(shell, distro)]);
        }
        if let Some(full_name) = &account.full_name {
            args.extend(["--comment", full_name.as_str()]);
        }
        let ids = ids(chroot, name)?;
        for (option, id) in [("--uid", &ids.user), ("--gid", &ids.group)] {
            if let Some(id) = id {
                args.extend([option, id]);
            }
        }
        args.extend(["--", name]);
        chroot.run("useradd", args)?;
    }
    if is_admin {
        allow_admins(chroot, tool, admin_group(distro))?;
    }
    allow_keys(chroot, account)
}

/// The IDs to give to a new user. `useradd` chooses the ones that are missing.
#[derive(Debug)]
struct Ids {
    user: Option<String>,
    group: Option<String>,
}

/// Returns the IDs that own a user's home folder already, so that they can use their files again. A
/// user without a folder never gets the IDs of someone else's.
fn ids(chroot: Chroot, name: &str) -> Result<Ids, Failure> {
    let folder = home_folder(name);
    let owner = match chroot.run("stat", ["-c", "%u %g", "--", &folder]) {
        Ok(owner) => owner,
        Err(Failure::Problem(_)) => String::new(),
        Err(Failure::Cancelled) => return Err(Failure::Cancelled),
    };
    let owner = owner.trim().split_once(' ').and_then(|(user, group)| {
        let is_person = |id: &u32| USER_IDS.contains(id);
        let user = user.parse().ok().filter(is_person)?;
        Some((user, group.parse().ok().filter(is_person)))
    });
    let users = taken(chroot, "passwd")?;
    let Some((user, group)) = owner else {
        return Ok(Ids {
            user: free_id(chroot, &users)?,
            group: None,
        });
    };
    if users.iter().any(|(_, id)| *id == user) {
        tracing::warn!(folder, user, "Someone else has the ID that owns the folder");
        return Ok(Ids {
            user: free_id(chroot, &users)?,
            group: None,
        });
    }
    let groups = taken(chroot, "group")?;
    let group = match (group, groups.iter().find(|(_, id)| Some(*id) == group)) {
        (Some(group), None) => {
            let group = group.to_string();
            chroot.run("groupadd", ["--gid", &group, "--", name])?;
            Some(group)
        }
        // From before an interruption.
        (Some(group), Some((owner, _))) if owner == name => Some(group.to_string()),
        // The user gets a new group of their own.
        _ => None,
    };
    Ok(Ids {
        user: Some(user.to_string()),
        group,
    })
}

/// Returns an ID for a user without a folder, when the next one of `useradd` may own a folder.
fn free_id(chroot: Chroot, users: &[(String, u32)]) -> Result<Option<String>, Failure> {
    let list = "/home -mindepth 1 -maxdepth 1 -type d -exec stat -c %u -- {} +";
    let owners = chroot.run("find", list.split(' '))?;
    let is_taken = |id: &u32| users.iter().any(|(_, taken)| taken == id);
    let owners = owners.lines().filter_map(|id| id.trim().parse().ok());
    let owners: Vec<u32> = owners
        .filter(|id| USER_IDS.contains(id) && !is_taken(id))
        .collect();
    if owners.is_empty() {
        return Ok(None);
    }
    let mut free = USER_IDS.filter(|id| !is_taken(id) && !owners.contains(id));
    Ok(free.next().map(|id| id.to_string()))
}

/// Returns the names and IDs in `/etc/passwd` or `/etc/group`.
fn taken(chroot: Chroot, database: &str) -> Result<Vec<(String, u32)>, Failure> {
    let list = chroot.run("getent", [database])?;
    let entry = |line: &str| {
        let mut fields = line.split(':');
        Some((fields.next()?.to_owned(), fields.nth(1)?.parse().ok()?))
    };
    Ok(list.lines().filter_map(entry).collect())
}

/// Changes the settings of a user who's there already.
fn update(chroot: Chroot, account: &Account, distro: DistroName) -> Result<(), Failure> {
    let name = account.name.as_str();
    let mut args = Vec::new();
    if let Some(shell) = account.login_shell {
        args.extend(["--shell", shell_path(shell, distro)]);
    }
    if let Some(full_name) = &account.full_name {
        args.extend(["--comment", full_name.as_str()]);
    }
    if !args.is_empty() {
        chroot.run("usermod", args.into_iter().chain(["--", name]))?;
    }
    let group = admin_group(distro);
    let groups = chroot.run("id", ["--name", "--groups", "--", name])?;
    let is_member = groups.split_whitespace().any(|member| member == group);
    // The config can also name the group itself, and then another step adds the user to it.
    let mut chosen = account.groups.iter().flatten();
    let is_chosen = chosen.any(|chosen| chosen.as_str() == group);
    match (account.admin == Some(true), is_member && !is_chosen) {
        (true, false) => chroot
            .run("usermod", ["--append", "--groups", group, "--", name])
            .map(|_| ()),
        (false, true) => chroot.run("gpasswd", ["--delete", name, group]).map(|_| ()),
        _ => Ok(()),
    }
}

/// Sets a user's password, from the secret `password` or else from the hash in the config.
pub(in crate::exec) fn set_password(
    chroot: Chroot,
    account: &Account,
    password: Option<&str>,
    distro: DistroName,
) -> Result<(), Failure> {
    let name = account.name.as_str();
    let (options, password): (&[&str], _) = match (password, &account.password_hash) {
        (Some(password), _) => (&[], Some(password)),
        (None, Some(hash)) => (&["--encrypted"], Some(hash.as_str())),
        (None, None) => (&[], None),
    };
    if let Some(password) = password {
        let command = Chroot::command("chpasswd", options.iter().copied());
        chroot
            .runner
            .run(&command.input(format!("{name}:{password}\n")))?;
    } else if distro == DistroName::Alpine {
        // Its SSH server doesn't use PAM, so it refuses the locked account that `useradd` creates,
        // even with a key. No password matches "*", and it doesn't lock the account.
        chroot.run("usermod", ["--password", "*", "--", name])?;
    }
    Ok(())
}

/// Returns a user's home folder.
pub(super) fn home_folder(user: &str) -> String {
    if user == "root" {
        return "/root".to_owned();
    }
    format!("/home/{user}")
}

/// Creates the folder for a user's SSH keys, which only they can read.
pub(super) fn create_ssh_folder(chroot: Chroot, user: &str) -> Result<(), Failure> {
    let folder = format!("{}/.ssh", home_folder(user));
    let args = [
        "--directory",
        "--owner",
        user,
        "--group",
        user,
        "--mode",
        "0700",
        "--",
        &folder,
    ];
    chroot.run("install", args).map(|_| ())
}

/// Lets a user sign in with the SSH keys in the config.
fn allow_keys(chroot: Chroot, account: &Account) -> Result<(), Failure> {
    let name = account.name.as_str();
    let mut keys = String::new();
    for key in account.ssh_keys.iter().flatten() {
        keys.push_str(key.as_str());
        keys.push('\n');
    }
    if keys.is_empty() {
        return Ok(());
    }
    create_ssh_folder(chroot, name)?;
    let file = format!("{}/.ssh/authorized_keys", home_folder(name));
    if chroot.runner.is_kept(&file) {
        let mut all = chroot.run("cat", ["--", &file])?;
        if !all.is_empty() && !all.ends_with('\n') {
            all.push('\n');
        }
        for key in keys.lines() {
            if !all.lines().any(|line| line == key) {
                all.push_str(key);
                all.push('\n');
            }
        }
        // It isn't recorded, because the other keys in it would go when a change removes it.
        return chroot.give_to_user(name, &file, "0600", all);
    }
    chroot.write_for_user(name, &file, "0600", keys)
}

/// Returns whether an interrupted install created the user already. Fails when the name belongs to
/// the system, because that account can't be used to sign in.
pub(super) fn exists(chroot: Chroot, name: &str) -> Result<bool, Failure> {
    let id = match chroot.run("id", ["--user", "--", name]) {
        Ok(id) => id,
        Err(Failure::Problem(_)) => return Ok(false),
        Err(Failure::Cancelled) => return Err(Failure::Cancelled),
    };
    let is_person = id.trim().parse().is_ok_and(|id| USER_IDS.contains(&id));
    if !is_person {
        return Err(Failure::in_config(
            "system_account",
            format!("The system uses the name \"{name}\" itself. Give the user another name."),
        ));
    }
    Ok(true)
}

/// Creates the missing folders for a file in a user's home, so that they belong to the user.
/// Does nothing for files elsewhere.
pub(in crate::exec) fn create_home_folders(
    chroot: Chroot,
    user: &str,
    file: &str,
) -> Result<(), Failure> {
    let home = home_folder(user);
    let home = Path::new(&home);
    let parents = Path::new(file)
        .ancestors()
        .skip(1)
        .take_while(|folder| *folder != home && folder.starts_with(home))
        .filter_map(Path::to_str);
    let mut missing = Vec::new();
    for folder in parents {
        if succeeded(chroot.run("test", ["-d", folder]))? {
            break;
        }
        missing.push(folder);
    }
    if missing.is_empty() {
        return Ok(());
    }
    let options = [
        "--directory",
        "--owner",
        user,
        "--group",
        user,
        "--mode",
        "0755",
        "--",
    ];
    // Parents first, because `install` gives the ones it has to add itself to root.
    let args = options.into_iter().chain(missing.into_iter().rev());
    chroot.run("install", args).map(|_| ())
}

fn allow_admins(chroot: Chroot, tool: PrivilegeTool, group: &str) -> Result<(), Failure> {
    match tool {
        PrivilegeTool::Sudo => {
            let rule = format!("%{group} ALL=(ALL:ALL) ALL\n");
            chroot.write("/etc/sudoers.d/10-tuxsculpt", "0440", rule)
        }
        PrivilegeTool::Doas => chroot.write(
            "/etc/doas.conf",
            "0400",
            format!("permit persist :{group}\n"),
        ),
    }
}

/// Returns the shell that an account signs in with: its own choice, or else the profile's. `None` when
/// the distro decides.
pub(super) fn shell_of(resolved: &Resolved, account: &Account) -> Option<LoginShell> {
    let profile = resolved.config.shell.as_ref();
    let profile = profile.and_then(|shell| shell.profile);
    account.login_shell.or_else(|| profile.map(login_shell))
}

/// Returns the shell that a profile is for.
pub(super) fn login_shell(profile: ShellProfile) -> LoginShell {
    match profile {
        ShellProfile::Minimal => LoginShell::Bash,
        ShellProfile::ModernZsh => LoginShell::Zsh,
        ShellProfile::FishFriendly => LoginShell::Fish,
        ShellProfile::Nushell => LoginShell::Nushell,
    }
}

/// Returns where a shell is on `distro`, as in its `/etc/shells`.
pub(super) fn shell_path(shell: LoginShell, distro: DistroName) -> &'static str {
    match shell {
        LoginShell::Bash if distro == DistroName::Alpine => "/bin/bash",
        LoginShell::Zsh if distro == DistroName::Alpine => "/bin/zsh",
        LoginShell::Bash => "/usr/bin/bash",
        LoginShell::Zsh => "/usr/bin/zsh",
        LoginShell::Fish => "/usr/bin/fish",
        LoginShell::Nushell => "/usr/bin/nu",
    }
}

/// Gives people whose shell isn't installed anymore the distro's own, because nobody can sign in with
/// a shell that isn't there.
pub(in crate::exec) fn replace_missing_shells(
    chroot: Chroot,
    distro: DistroName,
) -> Result<(), Failure> {
    let default = match distro {
        DistroName::Alpine => "/bin/sh",
        _ => shell_path(LoginShell::Bash, distro),
    };
    let accounts = chroot.run("cat", ["--", "/etc/passwd"])?;
    for account in accounts.lines() {
        let fields: Vec<_> = account.split(':').collect();
        let [name, _, id, _, _, _, shell] = fields[..] else {
            continue;
        };
        let is_person = id.parse().is_ok_and(|id| USER_IDS.contains(&id));
        // An empty one stands for /bin/sh.
        if !is_person || shell.is_empty() || succeeded(chroot.run("test", ["-x", shell]))? {
            continue;
        }
        chroot.run("usermod", ["--shell", default, "--", name])?;
    }
    Ok(())
}

/// Adds a user to groups, and creates the ones that no package did.
pub(in crate::exec) fn join_groups(
    chroot: Chroot,
    user: &str,
    groups: &[String],
) -> Result<(), Failure> {
    for group in groups {
        chroot.run("groupadd", ["--force", "--", group])?;
    }
    let args = ["--append", "--groups", &groups.join(","), "--", user];
    chroot.run("usermod", args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::Recorder;

    const PASSWORD: &str = "correct horse";

    fn account(changes: &Value) -> Account {
        let mut account = json!({ "name": "ana" });
        json_patch::merge(&mut account, changes);
        serde_json::from_value(account).unwrap()
    }

    /// Creates a user the way an install does.
    fn create(
        chroot: Chroot,
        account: &Account,
        tool: PrivilegeTool,
        password: Option<&str>,
        distro: DistroName,
    ) -> Result<(), Failure> {
        super::create(chroot, account, tool, distro)?;
        set_password(chroot, account, password, distro)
    }

    fn new_user(account: &Account, tool: PrivilegeTool, password: Option<&str>) -> Recorder {
        let runner = Recorder::default().fail("id --user");
        create(
            Chroot { runner: &runner },
            account,
            tool,
            password,
            DistroName::Arch,
        )
        .unwrap();
        runner
    }

    #[test]
    fn the_password_is_only_passed_as_input() {
        let runner = new_user(&account(&json!({})), PrivilegeTool::Sudo, Some(PASSWORD));
        runner.find("useradd --create-home -- ana");
        assert!(runner.find("chpasswd").has_input("ana:correct horse\n"));
        assert!(!runner.lines().concat().contains(PASSWORD));
        assert!(!runner.lines().concat().contains("sudoers"));
    }

    #[test]
    fn a_hash_is_not_hashed_again() {
        let hash = "$6$abcdefgh$0123456789012345678901234567890";
        let runner = new_user(
            &account(&json!({ "password_hash": hash })),
            PrivilegeTool::Sudo,
            None,
        );
        assert!(runner.find("chpasswd --encrypted").has_input(hash));
        assert!(!runner.lines().concat().contains(hash));
    }

    #[test]
    fn admins_can_run_commands_as_root() {
        let admin = account(&json!({ "admin": true, "login_shell": "zsh", "full_name": "Ana B" }));
        let runner = new_user(&admin, PrivilegeTool::Sudo, None);
        runner.find(
            "useradd --create-home --groups wheel --shell /usr/bin/zsh --comment \"Ana B\" -- ana",
        );
        let rule = runner.find("--mode 0440 -- /dev/stdin /etc/sudoers.d/10-tuxsculpt");
        assert!(rule.has_input("%wheel ALL=(ALL:ALL) ALL\n"));
        let runner = new_user(&admin, PrivilegeTool::Doas, None);
        assert!(
            runner
                .find("/etc/doas.conf")
                .has_input("permit persist :wheel\n")
        );
    }

    #[test]
    fn only_the_user_can_change_their_ssh_keys() {
        let keys = json!({ "ssh_keys": ["ssh-ed25519 AAAA ana", "ssh-ed25519 BBBB"] });
        let runner = new_user(&account(&keys), PrivilegeTool::Sudo, None);
        runner.find("install --directory --owner ana --group ana --mode 0700 -- /home/ana/.ssh");
        let file = runner.find(
            "--owner ana --group ana --mode 0600 -- /dev/stdin /home/ana/.ssh/authorized_keys",
        );
        assert!(file.has_input("ssh-ed25519 AAAA ana\nssh-ed25519 BBBB\n"));
    }

    #[test]
    fn keys_in_a_kept_home_folder_still_work() {
        let runner = Recorder::default()
            .fail("id --user")
            .keep("/home/ana/.ssh/authorized_keys")
            .answer("cat --", "ssh-ed25519 OLD\nssh-ed25519 BBBB");
        let keys = json!({ "ssh_keys": ["ssh-ed25519 AAAA ana", "ssh-ed25519 BBBB"] });
        let chroot = Chroot { runner: &runner };
        let tool = PrivilegeTool::Sudo;
        create(chroot, &account(&keys), tool, None, DistroName::Arch).unwrap();
        let file = runner.find("/dev/stdin /home/ana/.ssh/authorized_keys");
        assert!(file.has_input("ssh-ed25519 OLD\nssh-ed25519 BBBB\nssh-ed25519 AAAA ana\n"));
        assert!(file.writes().is_none());
    }

    /// Creates a user where `/home` is kept.
    fn returning(runner: Recorder) -> Recorder {
        let runner = runner.fail("id --user").answer(
            "getent",
            "root:x:0:0::/root:/bin/sh\nrui:x:1000:1000::/home/rui:/bin/sh\n",
        );
        let chroot = Chroot { runner: &runner };
        let tool = PrivilegeTool::Sudo;
        create(chroot, &account(&json!({})), tool, None, DistroName::Arch).unwrap();
        runner
    }

    #[test]
    fn a_returning_user_gets_the_ids_that_own_their_files() {
        let runner = returning(Recorder::default().answer("stat -c \"%u %g\"", "1003 1004\n"));
        runner.find("groupadd --gid 1004 -- ana");
        runner.find("useradd --create-home --uid 1003 --gid 1004 -- ana");

        // A group that others are in can't be the user's own.
        let runner = returning(Recorder::default().answer("stat -c \"%u %g\"", "1003 100\n"));
        runner.find("useradd --create-home --uid 1003 -- ana");

        // Root owns it, or someone who's there already.
        for owner in ["0 0\n", "1000 1000\n"] {
            let runner = returning(Recorder::default().answer("stat -c \"%u %g\"", owner));
            runner.find("useradd --create-home -- ana");
        }
    }

    #[test]
    fn a_new_user_never_owns_someone_elses_folder() {
        let runner = Recorder::default()
            .fail("stat -c \"%u %g\"")
            .answer("find /home", "1000\n1001\n1003\n");
        returning(runner).find("useradd --create-home --uid 1002 -- ana");
        let runner = Recorder::default()
            .fail("stat -c \"%u %g\"")
            .answer("find /home", "1000\n");
        returning(runner).find("useradd --create-home -- ana");
        // Also when the user's own folder belongs to someone who's there already.
        let runner = Recorder::default()
            .answer("stat -c \"%u %g\"", "1000 1000\n")
            .answer("find /home", "1000\n1001\n");
        returning(runner).find("useradd --create-home --uid 1002 -- ana");
    }

    #[test]
    fn a_system_account_is_not_taken_over() {
        let runner = Recorder::default().answer("id --user", "14\n");
        let result = create(
            Chroot { runner: &runner },
            &account(&json!({ "name": "ftp" })),
            PrivilegeTool::Sudo,
            Some(PASSWORD),
            DistroName::Arch,
        );
        let Err(Failure::Problem(problem)) = result else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "system_account");
        assert!(!runner.lines().concat().contains("chpasswd"));
    }

    #[test]
    fn new_folders_in_a_home_belong_to_the_user() {
        let runner = Recorder::default().fail("test -d /home/ana/.config");
        let chroot = Chroot { runner: &runner };
        create_home_folders(chroot, "ana", "/home/ana/.config/nvim/init.lua").unwrap();
        runner.find(
            "install --directory --owner ana --group ana --mode 0755 -- /home/ana/.config /home/ana/.config/nvim",
        );
    }

    #[test]
    fn folders_that_exist_or_are_elsewhere_are_left_alone() {
        for file in [
            "/home/ana/.config/x",
            "/home/ana/x",
            "/home/anabel/a/x",
            "/srv/a/x",
        ] {
            let runner = Recorder::default();
            create_home_folders(Chroot { runner: &runner }, "ana", file).unwrap();
            assert!(
                !runner.lines().concat().contains("install --directory"),
                "{file}"
            );
        }
    }

    #[test]
    fn a_user_from_an_interrupted_attempt_is_kept() {
        let runner = Recorder::default().answer("id --user", "1000\n");
        create(
            Chroot { runner: &runner },
            &account(&json!({})),
            PrivilegeTool::Sudo,
            Some(PASSWORD),
            DistroName::Arch,
        )
        .unwrap();
        assert!(!runner.lines().concat().contains("useradd"));
        runner.find("chpasswd");
    }

    #[test]
    fn an_existing_user_gets_new_settings_and_keeps_the_password() {
        let update = |groups: &str, changes: Value| {
            let runner = Recorder::default()
                .answer("id --user", "1000\n")
                .answer("id --name", groups);
            let chroot = Chroot { runner: &runner };
            super::create(
                chroot,
                &account(&changes),
                PrivilegeTool::Sudo,
                DistroName::Arch,
            )
            .unwrap();
            runner.lines().join("\n")
        };
        let promoted = update("ana\n", json!({ "admin": true, "login_shell": "fish" }));
        assert!(
            promoted.contains("usermod --shell /usr/bin/fish -- ana"),
            "{promoted}"
        );
        assert!(
            promoted.contains("usermod --append --groups wheel -- ana"),
            "{promoted}"
        );
        let demoted = update("ana wheel\n", json!({}));
        assert!(demoted.contains("gpasswd --delete ana wheel"), "{demoted}");
        for lines in [promoted, demoted] {
            assert!(
                !lines.contains("chpasswd") && !lines.contains("useradd"),
                "{lines}"
            );
        }
    }

    #[test]
    fn an_admin_group_that_the_config_names_is_kept() {
        let runner = Recorder::default()
            .answer("id --user", "1000\n")
            .answer("id --name", "ana wheel\n");
        let chroot = Chroot { runner: &runner };
        let account = account(&json!({ "groups": ["wheel"] }));
        super::create(chroot, &account, PrivilegeTool::Sudo, DistroName::Arch).unwrap();
        assert!(!runner.lines().concat().contains("gpasswd"));
    }

    #[test]
    fn only_people_with_a_missing_shell_get_another_one() {
        let accounts = "root:x:0:0::/root:/usr/bin/fish\n\
             ana:x:1000:1000::/home/ana:/usr/bin/fish\n\
             rui:x:1001:1001::/home/rui:/usr/bin/zsh\n";
        let runner = Recorder::default()
            .answer("cat -- /etc/passwd", accounts)
            .fail("test -x /usr/bin/fish");
        replace_missing_shells(Chroot { runner: &runner }, DistroName::Arch).unwrap();
        let lines = runner.lines().join("\n");
        assert_eq!(lines.matches("usermod").count(), 1, "{lines}");
        runner.find("usermod --shell /usr/bin/bash -- ana");
    }

    #[test]
    fn groups_are_created_when_missing() {
        let runner = Recorder::default();
        join_groups(
            Chroot { runner: &runner },
            "ana",
            &["docker".to_owned(), "video".to_owned()],
        )
        .unwrap();
        runner.find("groupadd --force -- docker");
        runner.find("usermod --append --groups docker,video -- ana");
    }

    #[test]
    fn debian_administrators_are_in_the_sudo_group() {
        let runner = Recorder::default().fail("id --user");
        let admin = account(&json!({ "admin": true }));
        let chroot = Chroot { runner: &runner };
        create(
            chroot,
            &admin,
            PrivilegeTool::Sudo,
            None,
            DistroName::Debian,
        )
        .unwrap();
        runner.find("useradd --create-home --groups sudo --shell /usr/bin/bash -- ana");
        assert!(
            runner
                .find("sudoers")
                .has_input("%sudo ALL=(ALL:ALL) ALL\n")
        );
    }

    #[test]
    fn debian_users_get_bash_unless_they_choose_another_shell() {
        let shell_of = |changes: Value| {
            let runner = Recorder::default().fail("id --user");
            let chroot = Chroot { runner: &runner };
            let user = account(&changes);
            create(chroot, &user, PrivilegeTool::Sudo, None, DistroName::Ubuntu).unwrap();
            runner.find("useradd").to_string()
        };
        assert!(shell_of(json!({})).contains("--shell /usr/bin/bash"));
        assert!(shell_of(json!({ "login_shell": "zsh" })).contains("--shell /usr/bin/zsh"));
    }

    #[test]
    fn alpine_users_without_a_password_can_sign_in_with_a_key() {
        let created = |password, distro| {
            let runner = Recorder::default().fail("id --user");
            let user = account(&json!({ "ssh_keys": ["ssh-ed25519 AAAA ana"] }));
            let chroot = Chroot { runner: &runner };
            create(chroot, &user, PrivilegeTool::Sudo, password, distro).unwrap();
            runner.lines().join("\n")
        };
        let unlock = "usermod --password * -- ana";
        assert!(created(None, DistroName::Alpine).contains(unlock));
        assert!(!created(Some(PASSWORD), DistroName::Alpine).contains(unlock));
        // Their SSH servers use PAM, which lets a locked account sign in with a key.
        assert!(!created(None, DistroName::Arch).contains(unlock));
    }

    #[test]
    fn alpine_keeps_some_shells_in_another_folder() {
        for (shell, path) in [
            ("bash", "/bin/bash"),
            ("zsh", "/bin/zsh"),
            ("fish", "/usr/bin/fish"),
            ("nushell", "/usr/bin/nu"),
        ] {
            let runner = Recorder::default().fail("id --user");
            let chroot = Chroot { runner: &runner };
            let user = account(&json!({ "login_shell": shell }));
            create(chroot, &user, PrivilegeTool::Sudo, None, DistroName::Alpine).unwrap();
            runner.find(&format!("useradd --create-home --shell {path} -- ana"));
        }
    }
}
