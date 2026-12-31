//! Package repos that `tuxsculpt` adds from the catalog's sources: each package manager's settings, and
//! the repo's key, checked against the fingerprints that the catalog pins.

use std::fmt::Write as _;

use super::{chroot::Chroot, packages};
use crate::{
    catalog::{Catalog, Repo, RepoSource},
    config::system::DistroName,
    exec::{
        Failure,
        command::{Cmd, Runner, run_with_retries},
        succeeded,
    },
    resolve::Resolved,
};

/// Where key files are checked on this computer, before anything of theirs reaches the new system.
const KEYS_FOLDER: &str = "/run/tuxsculpt/keys";

/// Where apt and dnf read their repos from, and how the files are called.
const APT_FILES: (&str, &str) = ("/etc/apt/sources.list.d/tuxsculpt-", ".sources");
const DNF_FILES: (&str, &str) = ("/etc/yum.repos.d/tuxsculpt-", ".repo");

/// Returns the file with the settings of the repo `id`.
fn settings_file(distro: DistroName, id: &str) -> String {
    let (start, end) = if distro.uses_apt() {
        APT_FILES
    } else {
        DNF_FILES
    };
    format!("{start}{id}{end}")
}

/// Returns the ID of the repo whose settings are in the file at `path`.
pub(in crate::exec) fn id_in(path: &str) -> Option<&str> {
    let mut files = [APT_FILES, DNF_FILES].into_iter();
    files.find_map(|(start, end)| path.strip_prefix(start)?.strip_suffix(end))
}

/// Returns whether apt or dnf uses a repo with the settings in `text`.
pub(in crate::exec) fn is_on(text: &str) -> bool {
    let has = |wanted: &str| text.lines().any(|line| line.trim() == wanted);
    has("enabled=1") || (has("Types: deb") && !has("Enabled: no"))
}

/// Returns the settings in `text` with every repo turned off.
fn turned_off(text: &str) -> String {
    let lines = text.lines().filter(|line| !line.starts_with("Enabled:"));
    let lines = lines.map(|line| match line {
        "enabled=1" => "enabled=0\n".to_owned(),
        _ if line.starts_with("Types:") => format!("Enabled: no\n{line}\n"),
        _ => format!("{line}\n"),
    });
    lines.collect()
}

/// Turns off the repo `id`, and keeps its settings.
pub(super) fn turn_off(chroot: Chroot, distro: DistroName, id: &str) -> Result<(), Failure> {
    let path = settings_file(distro, id);
    let settings = chroot.run("cat", ["--", &path])?;
    chroot.write(&path, "0644", turned_off(&settings))
}

/// Adds the repo `id` with its sources for the target distro, and the keys that sign it.
pub(super) fn add(
    chroot: Chroot,
    resolved: &Resolved,
    id: &str,
    repo: &Repo,
) -> Result<(), Failure> {
    let sources = repo.sources(&resolved.target);
    let keys = pinned_keys(chroot, id, repo, &sources)?;
    if resolved.target.distro == DistroName::Arch {
        return add_to_pacman(chroot, id, repo, &sources, keys.as_deref());
    }
    let uses_apt = resolved.target.distro.uses_apt();
    let key_file = if uses_apt {
        format!("/etc/apt/keyrings/tuxsculpt-{id}.asc")
    } else {
        format!("/etc/pki/rpm-gpg/RPM-GPG-KEY-tuxsculpt-{id}")
    };
    if let Some(keys) = &keys {
        chroot.write(&key_file, "0644", keys.as_str())?;
    }
    let signed_by = keys.as_ref().map(|_| key_file.as_str());
    if uses_apt {
        if let Some(origin) = &repo.only_missing_from {
            // Before the repo itself, so that no update can take the others from it.
            let path = format!("/etc/apt/preferences.d/tuxsculpt-{id}");
            chroot.write(&path, "0644", apt_preferences(origin))?;
        }
        let settings = apt_sources(&sources, signed_by);
        let path = settings_file(resolved.target.distro, id);
        return chroot.write(&path, "0644", settings);
    }
    // dnf would ask before it trusted a new key.
    if let Some(file) = signed_by {
        chroot.run("rpm", ["--import", "--", file])?;
    }
    let path = settings_file(resolved.target.distro, id);
    chroot.write(&path, "0644", dnf_repos(id, repo, &sources, signed_by))
}

/// Removes the apt settings and key that [`add`] wrote for a repo whose package has since added
/// the same repo itself, as Chrome's, VS Code's and 1Password's do. apt refuses 1 address with 2
/// different keys, and the package keeps its own settings up to date. Its key is as trusted as the
/// package, which came from the pinned repo and runs as root anyway.
pub(super) fn leave_to_packages(chroot: Chroot, resolved: &Resolved) -> Result<(), Failure> {
    const FOLDER: &str = "/etc/apt/sources.list.d";
    let listed = chroot.run(
        "find",
        [
            FOLDER,
            "-maxdepth",
            "1",
            "-name",
            "tuxsculpt-*.sources",
            "-printf",
            "%f\\n",
        ],
    )?;
    let added = listed
        .lines()
        .filter_map(|file| file.strip_prefix("tuxsculpt-")?.strip_suffix(".sources"));
    for id in added {
        let Some(repo) = Catalog::get().repo(id) else {
            continue;
        };
        let ours = format!("tuxsculpt-{id}.sources");
        // A commented-out line doesn't add the repo, so it's no reason to remove ours.
        let addresses = repo.sources(&resolved.target).into_iter().map(|source| {
            let address = source.url.trim_start_matches("https://");
            format!("^[^#]*{}", escape_regex(address.trim_end_matches('/')))
        });
        let mut args = vec![
            "--recursive".to_owned(),
            "--extended-regexp".to_owned(),
            "--quiet".to_owned(),
            format!("--exclude={ours}"),
        ];
        for address in addresses {
            args.extend(["-e".to_owned(), address]);
        }
        args.extend(["--".to_owned(), FOLDER.to_owned()]);
        if !succeeded(chroot.run("grep", args.iter().map(String::as_str)))? {
            continue;
        }
        let key = format!("/etc/apt/keyrings/tuxsculpt-{id}.asc");
        let settings = format!("{FOLDER}/{ours}");
        chroot.run("rm", ["--force", "--", &settings, &key])?;
    }
    Ok(())
}

/// Returns `text` as a regular expression that matches only itself.
fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for char in text.chars() {
        if r"\.^$*+?()[]{}|".contains(char) {
            escaped.push('\\');
        }
        escaped.push(char);
    }
    escaped
}

/// Downloads the key files of `sources` on this computer and returns, armored, only the keys that
/// the catalog pins. `None` when the distro's own keys sign them.
fn pinned_keys(
    chroot: Chroot,
    id: &str,
    repo: &Repo,
    sources: &[RepoSource],
) -> Result<Option<String>, Failure> {
    let mut urls: Vec<&str> = sources
        .iter()
        .filter_map(|source| source.key.as_deref())
        .collect();
    urls.sort_unstable();
    urls.dedup();
    if urls.is_empty() {
        return Ok(None);
    }
    let runner = chroot.runner;
    let home = format!("{KEYS_FOLDER}/{id}");
    let remove = Cmd::new("rm", ["--recursive", "--force", "--", &home]);
    // A folder left by a stopped install could hold other keys.
    runner.run(&remove)?;
    runner.run(&Cmd::new(
        "mkdir",
        ["--parents", "--mode=0700", "--", &home],
    ))?;
    let keys = checked_keys(runner, &home, repo, &urls);
    // Refused keys aren't left behind either.
    let removed = runner.run(&remove);
    let keys = keys?;
    removed?;
    Ok(Some(keys))
}

/// Downloads each key file at `urls` into the gpg folder `home`, and returns, armored, only the
/// keys that `repo` pins. Any file without one of them is a failure.
fn checked_keys(
    runner: &dyn Runner,
    home: &str,
    repo: &Repo,
    urls: &[&str],
) -> Result<String, Failure> {
    let mut found = Vec::new();
    for (index, url) in urls.iter().enumerate() {
        let file = format!("{home}/{index}.key");
        let download = [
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
        run_with_retries(runner, &Cmd::new("curl", download))?;
        let listed = runner.run(&gpg(home, &["--with-colons", "--show-keys", "--", &file]))?;
        let pinned: Vec<String> = fingerprints(&listed)
            .into_iter()
            .filter(|fingerprint| repo.keys.contains(fingerprint))
            .collect();
        if pinned.is_empty() {
            return Err(Failure::problem(
                "unknown_repo_key",
                format!(
                    "The key at {url} isn't one of the {} repo's known keys, so its packages can't be trusted.",
                    repo.name
                ),
            ));
        }
        runner.run(&gpg(home, &["--import", "--", &file]))?;
        found.extend(pinned);
    }
    found.sort_unstable();
    found.dedup();
    let export: Vec<&str> = ["--armor", "--export", "--"]
        .into_iter()
        .chain(found.iter().map(String::as_str))
        .collect();
    runner.run(&gpg(home, &export))
}

/// Returns gpg with `args`, using only the keys in `home`.
pub(super) fn gpg(home: &str, args: &[&str]) -> Cmd {
    let options = ["--homedir", home, "--batch", "--quiet"];
    Cmd::new("gpg", options.into_iter().chain(args.iter().copied()))
}

/// Returns the fingerprints of the primary keys in gpg's `--with-colons` listing.
fn fingerprints(listing: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut after_primary = false;
    for line in listing.lines() {
        let fields: Vec<_> = line.split(':').collect();
        match fields.first().copied() {
            Some("pub") => after_primary = true,
            Some("fpr") if after_primary => {
                if let Some(fingerprint) = fields.get(9) {
                    found.push((*fingerprint).to_owned());
                }
                after_primary = false;
            }
            _ => after_primary = false,
        }
    }
    found
}

/// Returns `sources` in apt's format.
fn apt_sources(sources: &[RepoSource], signed_by: Option<&str>) -> String {
    let mut text = "# Written by tuxsculpt.\n".to_owned();
    for source in sources {
        let suite = source.suite.as_deref().unwrap_or_default();
        let _ = write!(
            text,
            "\nTypes: deb\nURIs: {}\nSuites: {suite}\n",
            source.url
        );
        // apt refuses components for a suite that's a folder.
        if !source.components.is_empty() {
            let _ = writeln!(text, "Components: {}", source.components.join(" "));
        }
        text.push_str("Architectures: amd64\n");
        if let Some(file) = signed_by.filter(|_| source.key.is_some()) {
            let _ = writeln!(text, "Signed-By: {file}");
        }
    }
    text
}

/// Returns apt's preferences that leave a package to the distro when both have it. A priority of 100
/// is lower than the distro's 500, and still lets updates in for what came from the repo. `origin` is
/// the repo's own name, because its server can also be a mirror of the distro.
fn apt_preferences(origin: &str) -> String {
    format!("# Written by tuxsculpt.\n\nPackage: *\nPin: release o={origin}\nPin-Priority: 100\n")
}

/// Adds a repo to pacman, after Arch's own, whose packages win when both have them.
fn add_to_pacman(
    chroot: Chroot,
    id: &str,
    repo: &Repo,
    sources: &[RepoSource],
    keys: Option<&str>,
) -> Result<(), Failure> {
    if let Some(keys) = keys {
        let file = format!("/etc/pacman.d/tuxsculpt-{id}.asc");
        chroot.write(&file, "0644", keys)?;
        let signed = trust(chroot, repo, &file);
        // pacman-key leaves it running, and then the disk can't be unmounted.
        let agent = ["--homedir", "/etc/pacman.d/gnupg", "--kill", "all"];
        let stopped = chroot.run("gpgconf", agent);
        signed?;
        stopped?;
    }
    // Only for this repo. The others stay checked.
    let check = repo.unsigned.then(|| "SigLevel = Never\n".to_owned());
    let servers = sources
        .iter()
        .map(|source| format!("Server = {}\n", source.url));
    let settings: String = check.into_iter().chain(servers).collect();
    packages::add_pacman_repo(chroot, id, &settings)
}

/// Makes pacman accept packages signed with the keys in `file`.
fn trust(chroot: Chroot, repo: &Repo, file: &str) -> Result<(), Failure> {
    chroot.run("pacman-key", ["--add", file])?;
    let keys = repo.keys.iter().map(String::as_str);
    chroot
        .run("pacman-key", ["--lsign-key"].into_iter().chain(keys))
        .map(|_| ())
}

/// Returns `sources` in dnf's format, 1 section each.
fn dnf_repos(id: &str, repo: &Repo, sources: &[RepoSource], signed_by: Option<&str>) -> String {
    let mut text = "# Written by tuxsculpt.\n".to_owned();
    for (index, source) in sources.iter().enumerate() {
        let section = if index == 0 {
            format!("tuxsculpt-{id}")
        } else {
            format!("tuxsculpt-{id}-{}", index + 1)
        };
        let _ = write!(
            text,
            "\n[{section}]\nname={}\nbaseurl={}\nenabled=1\ngpgcheck=1\n",
            repo.name, source.url
        );
        if repo.replaces_distro_packages {
            // Lower than the 99 of every other repo, so dnf ignores their packages with these names.
            text.push_str("priority=50\n");
        }
        if let Some(file) = signed_by.filter(|_| source.key.is_some()) {
            let _ = writeln!(text, "gpgkey=file://{file}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        catalog::{Catalog, Target},
        exec::testing::{Recorder, resolved},
    };

    const DOCKER: &str = "9DC858229FC7DD38854AE2D88D81803C0EBFCD88";
    const ARMORED: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n";

    fn listing(fingerprint: &str) -> String {
        format!(
            "pub:-:4096:1:8D81803C0EBFCD88:1487788586:::-:::scESA::::::23::0:\nfpr:::::::::{fingerprint}:\nsub:-:4096:1:7EA0A9C3F273FCD8:1487792064::::::s::::::23:\nfpr:::::::::D3306A018370199E527AE7997EA0A9C3F273FCD8:\n"
        )
    }

    fn recorder(fingerprint: &str) -> Recorder {
        Recorder::default()
            .answer("--with-colons --show-keys", &listing(fingerprint))
            .answer("--armor --export", ARMORED)
    }

    fn add_docker(runner: &Recorder, resolved: &Resolved) -> Result<(), Failure> {
        let repo = Catalog::get().repo("docker").unwrap();
        add(Chroot { runner }, resolved, "docker", repo)
    }

    #[test]
    fn another_distro_s_repo_only_adds_what_is_missing() {
        let mint = Catalog::get().repo("linuxmint").unwrap();
        let runner = recorder(&mint.keys[0]);
        let resolved = resolved(&json!({ "distro": { "name": "ubuntu", "release": "26.04" } }));
        add(Chroot { runner: &runner }, &resolved, "linuxmint", mint).unwrap();
        let preferences = runner.find("/etc/apt/preferences.d/tuxsculpt-linuxmint");
        assert!(preferences.has_input("Package: *\nPin: release o=linuxmint\nPin-Priority: 100\n"));
        let sources = runner.find("sources.list.d/tuxsculpt-linuxmint.sources");
        assert!(sources.has_input("Suites: adrien\n"));
        let docker = recorder(DOCKER);
        add_docker(&docker, &resolved).unwrap();
        assert!(!docker.lines().concat().contains("preferences.d"));
    }

    #[test]
    fn pacman_trusts_the_pinned_key_and_prefers_arch() {
        let repo = Catalog::get().repo("cachyos").unwrap();
        let runner = recorder(&repo.keys[0]).answer("/etc/pacman.conf", "[options]\n\n[core]\n");
        let resolved = resolved(&json!({}));
        add(Chroot { runner: &runner }, &resolved, "cachyos", repo).unwrap();
        runner.find("pacman-key --add /etc/pacman.d/tuxsculpt-cachyos.asc");
        runner.find(&format!("pacman-key --lsign-key {}", repo.keys[0]));
        let settings = runner.find("/dev/stdin /etc/pacman.conf");
        assert!(settings.has_input(
            "[core]\n\n[cachyos]\nServer = https://mirror.cachyos.org/repo/$arch/$repo\n"
        ));
        // Otherwise the disk couldn't be unmounted.
        runner.find("gpgconf --homedir /etc/pacman.d/gnupg --kill all");
    }

    const T2: &str = "9F9873A566A73E27CFF0294FE2E496114ACDBFD4";
    const T2_FEDORA: &str = "937770F16FB68B65F0B9198577E63132F6BB1CC1";

    #[test]
    fn an_unsigned_repo_is_only_trusted_by_itself() {
        let repo = Catalog::get().repo("arch-mact2").unwrap();
        let runner = Recorder::default().answer("/etc/pacman.conf", "[options]\n\n[core]\n");
        add(
            Chroot { runner: &runner },
            &resolved(&json!({})),
            "arch-mact2",
            repo,
        )
        .unwrap();
        let settings = runner.find("/dev/stdin /etc/pacman.conf");
        assert!(settings.has_input(
            "[core]\n\n[arch-mact2]\nSigLevel = Never\nServer = https://mirror.funami.tech/arch-mact2/os/x86_64\n"
        ));
    }

    #[test]
    fn a_repo_without_suites_has_no_components() {
        let repo = Catalog::get().repo("t2linux").unwrap();
        let runner = recorder(T2);
        let resolved = resolved(&json!({ "distro": { "name": "debian" } }));
        add(Chroot { runner: &runner }, &resolved, "t2linux", repo).unwrap();
        let sources = runner.find("sources.list.d/tuxsculpt-t2linux.sources");
        assert!(sources.has_input(
            "URIs: https://adityagarg8.github.io/t2-ubuntu-repo\nSuites: ./\nArchitectures: amd64\n"
        ));
        assert!(sources.has_input("URIs: https://github.com/AdityaGarg8/t2-ubuntu-repo/releases/download/trixie\nSuites: ./\nArchitectures: amd64\n"));
    }

    #[test]
    fn dnf_takes_the_t2_kernel_even_when_fedora_s_is_newer() {
        let repo = Catalog::get().repo("t2linux").unwrap();
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        let runner = recorder(T2_FEDORA);
        add(Chroot { runner: &runner }, &resolved, "t2linux", repo).unwrap();
        let settings = runner.find("/etc/yum.repos.d/tuxsculpt-t2linux.repo");
        assert!(settings.has_input("gpgcheck=1\npriority=50\n"));
        let docker = recorder(DOCKER);
        add_docker(&docker, &resolved).unwrap();
        assert!(!docker.find("tuxsculpt-docker.repo").has_input("priority"));
    }

    #[test]
    fn addresses_are_matched_literally() {
        assert_eq!(escape_regex("a.b/c+d"), r"a\.b/c\+d");
    }

    #[test]
    fn primary_fingerprints_are_read_and_subkeys_skipped() {
        assert_eq!(fingerprints(&listing(DOCKER)), [DOCKER]);
    }

    #[test]
    fn debian_gets_only_the_pinned_key_and_a_signed_source() {
        let runner = recorder(DOCKER);
        let resolved = resolved(&json!({ "distro": { "name": "debian" } }));
        add_docker(&runner, &resolved).unwrap();
        runner.find("curl --fail --silent --show-error --location --proto =https --output /run/tuxsculpt/keys/docker/0.key -- https://download.docker.com/linux/debian/gpg");
        runner.find(&format!("--armor --export -- {DOCKER}"));
        assert!(
            runner
                .find("/etc/apt/keyrings/tuxsculpt-docker.asc")
                .has_input(ARMORED)
        );
        let sources = runner.find("/etc/apt/sources.list.d/tuxsculpt-docker.sources");
        assert!(sources.has_input("URIs: https://download.docker.com/linux/debian\nSuites: trixie\nComponents: stable\nArchitectures: amd64\nSigned-By: /etc/apt/keyrings/tuxsculpt-docker.asc\n"));
        // No key is left behind on this computer.
        let lines = runner.lines();
        let export = lines
            .iter()
            .position(|line| line.contains("--armor --export"));
        let removed = lines.iter().rposition(|line| {
            line.contains("rm --recursive --force -- /run/tuxsculpt/keys/docker")
        });
        assert!(export < removed);
    }

    #[test]
    fn fedora_imports_the_key_before_dnf_uses_the_repo() {
        let runner = recorder("060A61C51B558A7F742B77AAC52FEB6B621E9F35");
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        add_docker(&runner, &resolved).unwrap();
        runner.find("https://download.docker.com/linux/fedora/gpg");
        runner.find("rpm --import -- /etc/pki/rpm-gpg/RPM-GPG-KEY-tuxsculpt-docker");
        let settings = runner.find("/etc/yum.repos.d/tuxsculpt-docker.repo");
        assert!(settings.has_input("[tuxsculpt-docker]\nname=Docker\nbaseurl=https://download.docker.com/linux/fedora/$releasever/$basearch/stable\nenabled=1\ngpgcheck=1\ngpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-tuxsculpt-docker\n"));
    }

    #[test]
    fn a_key_that_isnt_pinned_is_refused_before_anything_is_written() {
        let runner = recorder("0000000000000000000000000000000000000000");
        let resolved = resolved(&json!({ "distro": { "name": "debian" } }));
        let failure = add_docker(&runner, &resolved).unwrap_err();
        assert!(format!("{failure:?}").contains("unknown_repo_key"));
        let lines = runner.lines().concat();
        assert!(
            !lines.contains("--import") && !lines.contains("/etc/apt"),
            "{lines}"
        );
    }

    #[test]
    fn a_repo_that_its_package_added_too_is_left_to_the_package() {
        let resolved = resolved(&json!({ "distro": { "name": "ubuntu" } }));
        let runner = Recorder::default().answer(
            "find /etc/apt/sources.list.d",
            "tuxsculpt-1password.sources\ntuxsculpt-docker.sources\n",
        );
        // Only 1Password's package wrote its own.
        let runner = runner.fail("--exclude=tuxsculpt-docker.sources");
        leave_to_packages(Chroot { runner: &runner }, &resolved).unwrap();
        runner.find(r"grep --recursive --extended-regexp --quiet --exclude=tuxsculpt-1password.sources -e ^[^#]*downloads\.1password\.com/linux/debian/amd64 -- /etc/apt/sources.list.d");
        runner.find("rm --force -- /etc/apt/sources.list.d/tuxsculpt-1password.sources /etc/apt/keyrings/tuxsculpt-1password.asc");
        assert!(
            !runner
                .lines()
                .concat()
                .contains("rm --force -- /etc/apt/sources.list.d/tuxsculpt-docker")
        );
    }

    #[test]
    fn the_release_fills_in_the_suite() {
        let runner = recorder(DOCKER);
        let resolved = resolved(&json!({ "distro": { "name": "ubuntu" } }));
        let resolved = Resolved {
            target: Target {
                release: "24.04".to_owned(),
                ..resolved.target
            },
            ..resolved
        };
        add_docker(&runner, &resolved).unwrap();
        let sources = runner.find("/etc/apt/sources.list.d/tuxsculpt-docker.sources");
        assert!(sources.has_input("Suites: noble\n"));
    }
}
