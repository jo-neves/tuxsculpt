//! The user's Git identity, SSH key and signing.

use std::fmt::Write as _;

use serde::Serialize;

use super::home::Home;
use crate::{
    config::software::{CredentialHelper, Git, GitSigning, GitSshKey, SshKeyPassphrase},
    exec::{
        Failure, succeeded,
        target::{chroot::Chroot, users},
    },
    readiness::Secrets,
};

/// Git reads `~/.gitconfig` after this file, so the user's own settings win.
const SETTINGS: &str = ".config/git/config";
/// Starts the file, and tells it apart from one that came with the user's dotfiles.
const HEADER: &str =
    "# Written by tuxsculpt. To change something, use \"git config --global\", which wins.\n";
const NEW_KEY: &str = ".ssh/id_ed25519";
/// The names that `ssh` looks for by itself, the best first.
const KEYS: [&str; 3] = [NEW_KEY, ".ssh/id_ecdsa", ".ssh/id_rsa"];
const ASKPASS: &str = "/var/lib/tuxsculpt/askpass";
const ASKPASS_SCRIPT: &str = include_str!("../../../../assets/git/askpass.sh");

/// What the user should know about their Git setup once the system is installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct GitSetup {
    pub(crate) user: String,
    /// Whether the user has a settings file of their own, so the one of the config isn't used.
    pub(crate) has_own_settings: bool,
    /// Whether the SSH key that was made earlier is gone. Only the user can decide to replace it.
    pub(crate) ssh_key_missing: bool,
    /// The public half of the new SSH key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) public_key: Option<String>,
    /// The commands that add the key to the user's account. Only the user can run them.
    pub(crate) add_key_with: Vec<String>,
}

/// Writes the user's Git settings, and creates their SSH key when the config asks for one and
/// `may_create_key` is set.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    git: &Git,
    secrets: &Secrets,
    may_create_key: bool,
) -> Result<(), Failure> {
    let Some(user) = &git.user else {
        return Ok(());
    };
    let home = Home {
        chroot,
        user: user.as_str(),
    };
    if may_create_key && git.ssh_key == Some(GitSshKey::Generate) {
        create_key(home, git, secrets)?;
    }
    if has_own_settings(home)? {
        tracing::warn!("Kept the user's own Git settings");
        return Ok(());
    }
    let key = signing_key(home, git)?;
    home.write(SETTINGS, settings(git, key.as_deref()))
}

/// Returns what to tell the user, or `None` when the config doesn't set up Git.
pub(in crate::exec::target) fn summary(
    chroot: Chroot,
    git: &Git,
) -> Result<Option<GitSetup>, Failure> {
    let Some(user) = &git.user else {
        return Ok(None);
    };
    let home = Home {
        chroot,
        user: user.as_str(),
    };
    let has_new_key = git.ssh_key == Some(GitSshKey::Generate);
    let ssh_key_missing = has_new_key && !succeeded(home.run("test", &["-e", NEW_KEY]))?;
    let public_key = if has_new_key && !ssh_key_missing {
        public_half(home)?
    } else {
        None
    };
    Ok(Some(GitSetup {
        user: user.as_str().to_owned(),
        has_own_settings: has_own_settings(home)?,
        ssh_key_missing,
        add_key_with: public_key
            .as_ref()
            .map_or_default(|_| commands_to_add_key(git)),
        public_key,
    }))
}

/// Returns the public half of the new key. A key that was there before may not have it next to it.
fn public_half(home: Home) -> Result<Option<String>, Failure> {
    let file = format!("{NEW_KEY}.pub");
    if !succeeded(home.run("test", &["-e", &file]))? {
        return Ok(None);
    }
    let key = home.run("cat", &["--", &file])?;
    Ok(Some(key.trim().to_owned()))
}

/// Returns the commands of the chosen host's program that sign in and add the new key.
fn commands_to_add_key(git: &Git) -> Vec<String> {
    let signs = git.signing == Some(GitSigning::Ssh);
    match git.credential_helper {
        Some(CredentialHelper::Gh) => {
            let scopes = if signs {
                "admin:public_key,admin:ssh_signing_key"
            } else {
                "admin:public_key"
            };
            let mut commands = vec![
                format!("gh auth login --scopes {scopes}"),
                format!("gh ssh-key add ~/{NEW_KEY}.pub"),
            ];
            if signs {
                commands.push(format!("gh ssh-key add ~/{NEW_KEY}.pub --type signing"));
            }
            commands
        }
        // GitLab uses a key for both by default.
        Some(CredentialHelper::Glab) => vec![
            "glab auth login".to_owned(),
            format!("glab ssh-key add ~/{NEW_KEY}.pub --title \"$(hostname)\""),
        ],
        Some(CredentialHelper::None | CredentialHelper::Libsecret) | None => Vec::new(),
    }
}

/// Returns whether there's a settings file that isn't from `tuxsculpt`, such as one that came with
/// the user's dotfiles. One in a kept home folder counts too, because it isn't replaced.
fn has_own_settings(home: Home) -> Result<bool, Failure> {
    let file = format!("{}/{SETTINGS}", home.path());
    if home.chroot.runner.is_kept(&file) {
        return Ok(true);
    }
    if !succeeded(home.run("test", &["-e", SETTINGS]))? {
        return Ok(false);
    }
    let first = HEADER.trim_end();
    let is_ours = home.run("grep", &["--quiet", "-xF", "-e", first, "--", SETTINGS]);
    Ok(!succeeded(is_ours)?)
}

/// Creates an Ed25519 key, unless there is one. Only the user can read the private half.
fn create_key(home: Home, git: &Git, secrets: &Secrets) -> Result<(), Failure> {
    if succeeded(home.run("test", &["-e", NEW_KEY]))? {
        return Ok(());
    }
    let passphrase = match &git.ssh_key_passphrase {
        Some(SshKeyPassphrase::Unprotected(_)) => "",
        Some(SshKeyPassphrase::Secret(secret)) => {
            secrets.get(secret).ok_or_else(missing_passphrase)?
        }
        None => return Err(missing_passphrase()),
    };
    let chroot = home.chroot;
    users::create_ssh_folder(chroot, home.user)?;
    chroot.write(ASKPASS, "0755", ASKPASS_SCRIPT)?;
    let path = home.path();
    let mut args = vec![
        "SSH_ASKPASS_REQUIRE=force".to_owned(),
        format!("SSH_ASKPASS={ASKPASS}"),
    ];
    args.extend(["ssh-keygen", "-q", "-t", "ed25519", "-f", NEW_KEY].map(str::to_owned));
    if let Some(email) = &git.email {
        args.extend(["-C".to_owned(), email.clone()]);
    }
    let args = args.iter().map(String::as_str);
    let create = Chroot::command_as(home.user, &path, &path, "env", args);
    // It asks twice.
    let created = chroot
        .runner
        .run(&create.input(format!("{passphrase}\n{passphrase}\n")));
    // Also after a failure.
    let removed = chroot.run("rm", ["--force", "--", ASKPASS]);
    created?;
    removed.map(|_| ())
}

fn missing_passphrase() -> Failure {
    Failure::problem(
        "missing_secret",
        "The new SSH key needs a passphrase, and there isn't one.".to_owned(),
    )
}

/// Returns the public key or GPG key ID that signs commits.
fn signing_key(home: Home, git: &Git) -> Result<Option<String>, Failure> {
    match git.signing {
        Some(GitSigning::Gpg) => Ok(git.gpg_key_id.clone()),
        Some(GitSigning::Ssh) => {
            let mut found = NEW_KEY;
            for key in KEYS {
                if succeeded(home.run("test", &["-e", &format!("{key}.pub")]))? {
                    found = key;
                    break;
                }
            }
            Ok(Some(format!("~/{found}.pub")))
        }
        Some(GitSigning::None) | None => Ok(None),
    }
}

/// Returns the text of the settings file.
fn settings(git: &Git, signing_key: Option<&str>) -> String {
    let mut text = HEADER.to_owned();
    let mut section = |name: &str, values: &[(&str, Option<&str>)]| {
        let set = || {
            let set = values.iter();
            set.filter_map(|(key, value)| Some((key, (*value)?)))
        };
        if set().next().is_none() {
            return;
        }
        // Writing to a string can't fail.
        let _ = writeln!(text, "[{name}]");
        for (key, value) in set() {
            let _ = writeln!(text, "\t{key} = {}", quoted(value));
        }
    };
    let uses_delta = git.pager.as_deref() == Some("delta");
    let signs = signing_key.is_some().then_some("true");
    section(
        "user",
        &[
            ("name", git.name.as_deref()),
            ("email", git.email.as_deref()),
            ("signingKey", signing_key),
        ],
    );
    section("init", &[("defaultBranch", git.default_branch.as_deref())]);
    section(
        "core",
        &[
            ("editor", git.editor.as_deref()),
            ("pager", git.pager.as_deref()),
        ],
    );
    section(
        "interactive",
        &[("diffFilter", uses_delta.then_some("delta --color-only"))],
    );
    section("commit", &[("gpgSign", signs)]);
    section("tag", &[("gpgSign", signs)]);
    let signs_with_ssh = git.signing == Some(GitSigning::Ssh);
    section("gpg", &[("format", signs_with_ssh.then_some("ssh"))]);
    if git.lfs == Some(true) {
        // The same as "git lfs install" writes.
        section(
            "filter \"lfs\"",
            &[
                ("clean", Some("git-lfs clean -- %f")),
                ("smudge", Some("git-lfs smudge -- %f")),
                ("process", Some("git-lfs filter-process")),
                ("required", Some("true")),
            ],
        );
    }
    let (hosts, helper): (&[&str], _) = match git.credential_helper {
        Some(CredentialHelper::Gh) => (
            &["https://github.com", "https://gist.github.com"],
            "!gh auth git-credential",
        ),
        Some(CredentialHelper::Glab) => (&["https://gitlab.com"], "!glab auth git-credential"),
        Some(CredentialHelper::Libsecret) => {
            section("credential", &[("helper", Some("libsecret"))]);
            (&[], "")
        }
        Some(CredentialHelper::None) | None => (&[], ""),
    };
    for host in hosts {
        // The empty one turns off the helpers from other files.
        let helpers = [("helper", Some("")), ("helper", Some(helper))];
        section(&format!("credential \"{host}\""), &helpers);
    }
    text
}

/// Returns a value in quotes, the way Git reads it back.
fn quoted(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, process::Command};

    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::Recorder;

    const PASSPHRASE: &str = "correct horse";
    const PUBLIC_KEY: &str = "ssh-ed25519 AAAA ana@example.com";

    fn git(changes: &Value) -> Git {
        let mut git = json!({ "user": "ana", "name": "Ana B", "email": "ana@example.com" });
        json_patch::merge(&mut git, changes);
        serde_json::from_value(git).unwrap()
    }

    fn secrets() -> Secrets {
        let values = [("git_key".to_owned(), PASSPHRASE.to_owned())];
        Secrets::default().with(BTreeMap::from(values))
    }

    fn run(runner: &Recorder, changes: &Value) -> Result<(), Failure> {
        configure(Chroot { runner }, &git(changes), &secrets(), true)
    }

    /// Returns what Git itself reads from the settings for `changes`.
    fn read_by_git(changes: &Value, key: Option<&str>, name: &str) -> String {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config");
        std::fs::write(&file, settings(&git(changes), key)).unwrap();
        let output = Command::new("git")
            .args(["config", "--file"])
            .arg(&file)
            .args(["--get-all", name])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn git_reads_the_identity_and_settings() {
        let changes = json!({
            "name": "Ana \"B\" \\ #1", "default_branch": "main", "editor": "nvim", "pager": "delta",
            "lfs": true, "credential_helper": "gh",
        });
        for (name, value) in [
            ("user.name", "Ana \"B\" \\ #1\n"),
            ("user.email", "ana@example.com\n"),
            ("init.defaultBranch", "main\n"),
            ("core.editor", "nvim\n"),
            ("core.pager", "delta\n"),
            ("interactive.diffFilter", "delta --color-only\n"),
            ("filter.lfs.required", "true\n"),
            (
                "credential.https://github.com.helper",
                "\n!gh auth git-credential\n",
            ),
            ("commit.gpgSign", ""),
        ] {
            assert_eq!(read_by_git(&changes, None, name), value, "{name}");
        }
    }

    #[test]
    fn commits_are_signed_with_the_chosen_key() {
        let ssh = json!({ "signing": "ssh" });
        let key = Some("~/.ssh/id_ed25519.pub");
        assert_eq!(read_by_git(&ssh, key, "gpg.format"), "ssh\n");
        assert_eq!(read_by_git(&ssh, key, "commit.gpgSign"), "true\n");
        assert_eq!(
            read_by_git(&ssh, key, "user.signingKey"),
            "~/.ssh/id_ed25519.pub\n"
        );
        let gpg = json!({ "signing": "gpg", "gpg_key_id": "ABCD" });
        assert_eq!(read_by_git(&gpg, Some("ABCD"), "gpg.format"), "");
        assert_eq!(read_by_git(&gpg, Some("ABCD"), "tag.gpgSign"), "true\n");
    }

    #[test]
    fn an_existing_key_of_another_kind_signs() {
        let runner = Recorder::default()
            .fail("test -e .config/git/config")
            .fail("test -e .ssh/id_ed25519.pub")
            .fail("test -e .ssh/id_ecdsa.pub");
        run(&runner, &json!({ "signing": "ssh", "ssh_key": "existing" })).unwrap();
        let file = runner.find("/dev/stdin /home/ana/.config/git/config");
        assert!(file.has_input("signingKey = \"~/.ssh/id_rsa.pub\""));
        assert!(!runner.lines().concat().contains("ssh-keygen"));
    }

    #[test]
    fn the_passphrase_of_a_new_key_is_only_passed_as_input() {
        let runner = Recorder::default().fail("test -e");
        let changes =
            json!({ "ssh_key": "generate", "ssh_key_passphrase": { "secret": "git_key" } });
        run(&runner, &changes).unwrap();
        let create = runner.find("ssh-keygen -q -t ed25519 -f .ssh/id_ed25519 -C ana@example.com");
        assert!(create.has_input("correct horse\ncorrect horse\n"));
        assert!(create.to_string().contains("runuser --user ana"));
        assert!(!runner.lines().concat().contains(PASSPHRASE));
        runner.find("--owner ana --group ana --mode 0700 -- /home/ana/.ssh");
        runner.find(&format!("rm --force -- {ASKPASS}"));
    }

    #[test]
    fn a_key_without_a_passphrase_has_to_be_asked_for() {
        let runner = Recorder::default().fail("test -e");
        let unprotected = json!({ "ssh_key": "generate", "ssh_key_passphrase": "none" });
        run(&runner, &unprotected).unwrap();
        assert_eq!(runner.find("ssh-keygen").parts().2, b"\n\n");
        let runner = Recorder::default().fail("test -e");
        let Err(Failure::Problem(problem)) = run(&runner, &json!({ "ssh_key": "generate" })) else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "missing_secret");
        assert!(!runner.lines().concat().contains("ssh-keygen"));
    }

    #[test]
    fn a_key_that_is_there_is_not_replaced() {
        let runner = Recorder::default();
        run(&runner, &json!({ "ssh_key": "generate" })).unwrap();
        assert!(!runner.lines().concat().contains("ssh-keygen"));
    }

    #[test]
    fn a_missing_key_stays_missing_unless_it_may_be_created() {
        for passphrase in [json!({ "secret": "git_key" }), json!("none")] {
            let runner = Recorder::default().fail("test -e");
            let changes = json!({ "ssh_key": "generate", "ssh_key_passphrase": passphrase });
            let chroot = Chroot { runner: &runner };
            configure(chroot, &git(&changes), &Secrets::default(), false).unwrap();
            assert!(!runner.lines().concat().contains("ssh-keygen"));
            runner.find("/dev/stdin /home/ana/.config/git/config");
            let setup = summary(chroot, &git(&changes)).unwrap().unwrap();
            assert!(setup.ssh_key_missing && setup.public_key.is_none());
        }
    }

    #[test]
    fn settings_from_dotfiles_are_left_alone() {
        let runner = Recorder::default().fail("grep");
        run(&runner, &json!({})).unwrap();
        assert!(!runner.lines().concat().contains("/dev/stdin"));
        // Its own file is written again.
        let runner = Recorder::default();
        run(&runner, &json!({})).unwrap();
        runner.find("/dev/stdin /home/ana/.config/git/config");
    }

    #[test]
    fn settings_in_a_kept_home_folder_are_the_users_own() {
        // An earlier tuxsculpt may have written them, so the header doesn't matter.
        let home = |runner| Home {
            chroot: Chroot { runner },
            user: "ana",
        };
        let kept = Recorder::default().keep("/home/ana/.config/git/config");
        assert!(has_own_settings(home(&kept)).unwrap());
        assert!(!has_own_settings(home(&Recorder::default())).unwrap());
    }

    #[test]
    fn the_summary_says_how_to_add_the_key() {
        let runner = Recorder::default().answer("cat -- .ssh/id_ed25519.pub", PUBLIC_KEY);
        let chroot = Chroot { runner: &runner };
        let of = |changes: &Value| summary(chroot, &git(changes)).unwrap().unwrap();
        let new = of(&json!({ "ssh_key": "generate", "credential_helper": "gh" }));
        assert_eq!(new.public_key.as_deref(), Some(PUBLIC_KEY));
        assert_eq!(
            new.add_key_with,
            [
                "gh auth login --scopes admin:public_key",
                "gh ssh-key add ~/.ssh/id_ed25519.pub"
            ]
        );
        assert!(!new.has_own_settings && !new.ssh_key_missing);
        let signing =
            of(&json!({ "ssh_key": "generate", "credential_helper": "gh", "signing": "ssh" }));
        assert!(signing.add_key_with[2].ends_with("--type signing"));
        let without = of(&json!({ "credential_helper": "gh" }));
        assert_eq!((without.public_key, without.add_key_with), (None, vec![]));
    }

    #[test]
    fn a_key_without_its_public_half_is_left_out_of_the_summary() {
        let runner = Recorder::default().fail(".ssh/id_ed25519.pub");
        let changes = json!({ "ssh_key": "generate", "credential_helper": "gh" });
        let setup = summary(Chroot { runner: &runner }, &git(&changes));
        let setup = setup.unwrap().unwrap();
        assert!(!setup.ssh_key_missing);
        assert_eq!((setup.public_key, setup.add_key_with), (None, vec![]));
    }
}
