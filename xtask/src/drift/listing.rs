//! Reads which packages a distro release has, in a container of that release.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io::Write as _,
    process::{Command, Stdio},
    time::Duration,
};

use tuxsculpt::{
    catalog::{Catalog, Repo, RepoSource, Source, Target},
    config::system::DistroName,
};

use super::Wanted;

/// Package names by repo. The distro's usual repos count as 1, called `main`.
pub(super) type Listing = BTreeMap<String, BTreeSet<String>>;

const MAIN: &str = "main";
/// Every distro has thousands of packages, so fewer means that the list is incomplete.
const MIN_PACKAGES: usize = 1000;
/// The packages that Gentoo only has versions of that it's still testing.
const TESTING: &str = "testing";
const ATTEMPTS: u32 = 3;
/// Doubles after each failed attempt.
const FIRST_WAIT: Duration = Duration::from_secs(5);

/// Returns the repo that should have a package, and its name there. `None` for what isn't a
/// package, or is in a repo that `tuxsculpt` can't add.
pub(super) fn place<'a>(target: &Target, source: &'a Source) -> Option<(&'a str, &'a str)> {
    let (repo, package) = match source {
        Source::Package(name) if target.distro == DistroName::Gentoo && is_testing(name) => {
            return Some((TESTING, name));
        }
        Source::Package(name) => return Some((MAIN, name)),
        Source::Repo { repo, package } => (repo.as_str(), package.as_str()),
        _ => return None,
    };
    // apt's forms for another architecture, and for another suite.
    let name = package.strip_suffix(":i386").unwrap_or(package);
    let name = name.split_once('/').map_or(name, |(name, _)| name);
    let is_added = match (target.distro, repo) {
        (DistroName::Arch, "multilib")
        | (DistroName::Fedora, "rpmfusion")
        | (DistroName::Debian | DistroName::Ubuntu, "i386") => true,
        (DistroName::Debian, _) if repo.starts_with("debian-") => {
            return Some((repo.trim_start_matches("debian-"), name));
        }
        _ => Catalog::get().repo(repo)?.has_sources(target.distro),
    };
    is_added.then_some((repo, name))
}

/// Returns whether the catalog says that Gentoo is still testing a package.
fn is_testing(name: &str) -> bool {
    let mut entries = Catalog::get().entries();
    entries.any(|(_, entry)| entry.testing.iter().any(|testing| testing == name))
}

/// An extra repo to list, with the keys that sign it.
struct Added {
    id: &'static str,
    sources: Vec<RepoSource>,
    keys: String,
}

/// Returns the packages of every repo that something `wanted` comes from, and what's wrong with
/// the repos themselves.
pub(super) fn read(target: &Target, wanted: &Wanted) -> Result<(Listing, Vec<String>), String> {
    let mut problems = Vec::new();
    let mut refused = BTreeSet::new();
    let mut added = Vec::new();
    for (id, repo) in Catalog::get().repos() {
        let sources = repo.sources(target);
        let is_wanted = wanted
            .keys()
            .any(|source| matches!(source, Source::Repo { repo, .. } if repo == id));
        if sources.is_empty() || !is_wanted {
            continue;
        }
        match pinned_keys(repo, &sources) {
            Ok(keys) => added.push(Added { id, sources, keys }),
            Err(problem) => {
                refused.insert(id);
                problems.push(format!("{}: {problem}", repo.name));
            }
        }
    }
    let names: Vec<_> = wanted
        .keys()
        .filter_map(|source| match source {
            Source::Package(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let script = script(target, &added, &names);
    let engine = engine()?;
    let output = with_retries(|| run_in_container(engine, &image(target), &script))?;
    let listing = parse(target, &added, &output);
    let count = listing.get(MAIN).map_or(0, BTreeSet::len);
    if count < MIN_PACKAGES {
        return Err(format!("Its own repos only listed {count} packages."));
    }
    let empty = empty_repos(target, wanted, &listing);
    // What's wrong with a refused one is known already.
    let empty = empty.difference(&refused);
    problems.extend(empty.map(|repo| format!("The {repo} repo lists no packages.")));
    Ok((listing, problems))
}

/// Returns the repos that something `wanted` comes from, but that listed nothing. Their packages
/// can't be compared, so they would otherwise look fine.
fn empty_repos<'a>(target: &Target, wanted: &'a Wanted, listing: &Listing) -> BTreeSet<&'a str> {
    wanted
        .keys()
        .filter_map(|source| place(target, source))
        .map(|(repo, _)| repo)
        .filter(|repo| !listing.contains_key(*repo))
        .collect()
}

/// Runs `task` until it works, waiting longer after each failure.
fn with_retries<T>(task: impl Fn() -> Result<T, String>) -> Result<T, String> {
    let mut wait = FIRST_WAIT;
    for _ in 1..ATTEMPTS {
        match task() {
            Ok(value) => return Ok(value),
            Err(error) => eprintln!("{error} Trying again in {} seconds.", wait.as_secs()),
        }
        std::thread::sleep(wait);
        wait *= 2;
    }
    task()
}

/// Downloads a repo's keys and returns, armored, the ones that the catalog pins. An install stops
/// when a key file has none of them, so that's a problem here too.
fn pinned_keys(repo: &Repo, sources: &[RepoSource]) -> Result<String, String> {
    let home = tempfile::tempdir().map_err(|error| format!("No temporary folder: {error}."))?;
    let folder = home.path().display().to_string();
    let gpg = |args: &[&str]| {
        let options = ["--homedir", &folder, "--batch", "--quiet"];
        output(Command::new("gpg").args(options).args(args))
    };
    let urls: BTreeSet<_> = sources
        .iter()
        .filter_map(|source| source.key.as_deref())
        .collect();
    let mut found = BTreeSet::new();
    for url in urls {
        let file = format!("{folder}/downloaded.key");
        super::web::download(url, &file)?;
        let listed = gpg(&["--with-colons", "--show-keys", "--", &file])?;
        let pinned = repo.keys.iter().filter(|key| has_key(&listed, key));
        let pinned: Vec<_> = pinned.map(String::as_str).collect();
        if pinned.is_empty() {
            return Err(format!(
                "None of the keys at {url} is pinned in the catalog."
            ));
        }
        found.extend(pinned);
        gpg(&["--import", "--", &file])?;
    }
    if found.is_empty() {
        return Ok(String::new());
    }
    let export = ["--armor", "--export", "--"];
    gpg(&export.into_iter().chain(found).collect::<Vec<_>>())
}

/// Returns whether gpg's `--with-colons` listing has a primary key with this fingerprint. An
/// install doesn't accept a subkey's either.
fn has_key(listing: &str, fingerprint: &str) -> bool {
    let lines: Vec<_> = listing.lines().collect();
    lines.windows(2).any(|pair| {
        pair[0].starts_with("pub:")
            && pair[1].starts_with("fpr:")
            && pair[1].split(':').nth(9) == Some(fingerprint)
    })
}

/// Runs a command and returns what it prints.
pub(crate) fn output(command: &mut Command) -> Result<String, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Couldn't run {name}: {error}."))?;
    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{name} failed: {}", details.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn image(target: &Target) -> String {
    let distro = match target.distro {
        DistroName::Arch => return "docker.io/library/archlinux:latest".to_owned(),
        DistroName::Debian => "debian",
        DistroName::Ubuntu => "ubuntu",
        DistroName::Fedora => "fedora",
        DistroName::Alpine => "alpine",
        DistroName::Gentoo => return "docker.io/gentoo/stage3:amd64-openrc".to_owned(),
    };
    format!("docker.io/library/{distro}:{}", target.release)
}

/// Returns the program that runs containers here.
pub(crate) fn engine() -> Result<&'static str, String> {
    ["docker", "podman"]
        .into_iter()
        .find(|engine| output(Command::new(engine).arg("version")).is_ok())
        .ok_or_else(|| "Install Docker or Podman, and start it.".to_owned())
}

/// Runs a shell script in a container and returns what it prints.
fn run_in_container(engine: &str, image: &str, script: &str) -> Result<String, String> {
    let mut container = Command::new(engine)
        .args(["run", "--rm", "--interactive", "--pull=always", "--quiet"])
        // Read whole before it runs, so that no command in it takes the rest as its input.
        .args([image, "sh", "-c", "eval \"$(cat)\""])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Couldn't run {engine}: {error}."))?;
    // Taken, so that it's closed when everything was written.
    let written = container
        .stdin
        .take()
        .map_or(Ok(()), |mut input| input.write_all(script.as_bytes()));
    let output = container
        .wait_with_output()
        .map_err(|error| format!("{engine} stopped: {error}."))?;
    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<_> = details.trim().lines().collect();
        let last = &lines[lines.len().saturating_sub(5)..];
        return Err(format!("{image} failed: {}", last.join(" ")));
    }
    written.map_err(|error| format!("Couldn't write to {engine}: {error}."))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Returns the script that lists a release's packages: a line that starts with `#` for each repo,
/// then its packages, 1 per line. Of the `wanted` names, it also lists the ones that a package with
/// another name provides, because installing those works too.
fn script(target: &Target, added: &[Added], wanted: &[&str]) -> String {
    let mut script = "set -eu\n".to_owned();
    match target.distro {
        DistroName::Arch => {
            script.push_str(
                "printf '\\n[multilib]\\nInclude = /etc/pacman.d/mirrorlist\\n' >> /etc/pacman.conf\n",
            );
            for Added { id, sources, .. } in added {
                // Only the names are read, and the keys were checked already.
                for source in sources {
                    let _ = writeln!(
                        script,
                        "printf '\\n[{id}]\\nSigLevel = Never\\nServer = {}\\n' >> /etc/pacman.conf",
                        source.url
                    );
                }
            }
            script.push_str(
                "pacman -Sy --noconfirm >&2
pacman -Sl | awk '$1 != repo { repo = $1; print \"# \" repo } { print $2 }'
echo '# groups'
pacman -Sg
",
            );
        }
        DistroName::Debian | DistroName::Ubuntu => apt_script(&mut script, target, added),
        DistroName::Fedora => dnf_script(&mut script, target, added, wanted),
        DistroName::Alpine => {
            let _ = write!(
                script,
                "apk update >&2
echo '# main'
apk search -q | tee /tmp/listed
echo '# provided'
for name in {}; do
  if ! grep -qxF \"$name\" /tmp/listed && apk add --simulate \"$name\" >/dev/null 2>&1; then
    echo \"$name\"
  fi
done
",
                wanted.join(" ")
            );
        }
        DistroName::Gentoo => script.push_str(GENTOO_SCRIPT),
    }
    script
}

/// Lists Gentoo's packages, with and without their slots: first the ones with a version that isn't
/// being tested anymore.
const GENTOO_SCRIPT: &str = r##"emerge-webrsync >&2
cd /var/db/repos/gentoo/metadata/md5-cache
grep -rE '^(KEYWORDS|SLOT)=' . | awk '
{
  split($0, line, ":")
  package = substr(line[1], 3)
  sub(/-[0-9][^-]*(-r[0-9]+)?$/, "", package)
  value = substr($0, length(line[1]) + 2)
  if (value ~ /^SLOT=/) slots[line[1]] = substr(value, 6)
  else if (value ~ /[= ]amd64( |$)/) stable[line[1]] = package
  else if (value ~ /~amd64( |$)/) testing[line[1]] = package
}
END {
  print "# main"
  for (file in stable) {
    has_stable[stable[file]] = 1
    print stable[file]
    print stable[file] ":" slots[file]
  }
  print "# testing"
  for (file in testing) if (!(testing[file] in has_stable)) print testing[file]
}'
"##;

/// Adds a command that writes `text` to a file.
fn write_file(script: &mut String, path: &str, text: &str) {
    let _ = write!(
        script,
        "cat > {path} <<'END_OF_FILE'\n{text}\nEND_OF_FILE\n"
    );
}

fn apt_script(script: &mut String, target: &Target, added: &[Added]) {
    if target.distro == DistroName::Debian {
        let codename = Catalog::get()
            .releases(target.distro)
            .and_then(|releases| releases.codenames.get(&target.release))
            .map_or("", String::as_str);
        script.push_str(
            "sed -i 's/^Components:.*/Components: main contrib non-free non-free-firmware/' /etc/apt/sources.list.d/debian.sources\n",
        );
        let backports = format!(
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: {codename}-backports\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg"
        );
        let file = "/etc/apt/sources.list.d/backports.sources";
        write_file(script, file, &backports);
    }
    // By default, a repo that can't be read is only a warning.
    script.push_str(
        "update() { apt-get -o APT::Update::Error-Mode=any -o Acquire::Retries=3 update >&2; }
dpkg --add-architecture i386
update
apt-get install --yes --no-install-recommends ca-certificates >&2
mkdir -p /etc/apt/keyrings
",
    );
    for Added { id, sources, keys } in added {
        let key_file = format!("/etc/apt/keyrings/{id}.asc");
        write_file(script, &key_file, keys);
        for (index, source) in sources.iter().enumerate() {
            // apt refuses components for a suite that's a folder.
            let components = if source.components.is_empty() {
                String::new()
            } else {
                format!("Components: {}\n", source.components.join(" "))
            };
            let settings = format!(
                "Types: deb\nURIs: {}\nSuites: {}\n{components}Architectures: amd64\nSigned-By: {key_file}",
                source.url,
                source.suite.as_deref().unwrap_or_default(),
            );
            let file = format!("/etc/apt/sources.list.d/{id}-{index}.sources");
            write_file(script, &file, &settings);
        }
    }
    script.push_str(
        "update
apt-get indextargets --format '$(REPO_URI) $(RELEASE) $(COMPONENT) $(ARCHITECTURE) $(FILENAME)' 'Created-By: Packages' |
while read -r uri release component architecture file; do
  echo \"# $uri $release $component $architecture\"
  /usr/lib/apt/apt-helper cat-file \"$file\" | awk '/^Package:/ { print $2 }'
done
",
    );
}

fn dnf_script(script: &mut String, target: &Target, added: &[Added], wanted: &[&str]) {
    for Added { id, sources, .. } in added {
        for (index, source) in sources.iter().enumerate() {
            let settings = format!(
                "[added-{id}-{index}]\nname={id}\nbaseurl={}\nenabled=1",
                source.url
            );
            let file = format!("/etc/yum.repos.d/added-{id}-{index}.repo");
            write_file(script, &file, &settings);
        }
    }
    // Reading the lists works on any computer.
    let architecture = if target.is_apple_silicon {
        "--forcearch=aarch64"
    } else {
        ""
    };
    let _ = write!(
        script,
        "for part in free nonfree; do
  dnf install --assumeyes \"https://mirrors.rpmfusion.org/$part/fedora/rpmfusion-$part-release-{}.noarch.rpm\" >&2
done
dnf --quiet {architecture} repoquery --queryformat '%{{repoid}} %{{name}} %{{arch}}\\n' | sort -u |
awk '$1 != repo {{ repo = $1; print \"# \" repo }} {{ print $2; print $2 \".\" $3 }}'
echo '# provided'
for name in {}; do
  set -- \"$@\" --whatprovides \"$name\"
done
dnf --quiet {architecture} repoquery --repo=fedora,updates --queryformat '%{{provides}}\\n' \"$@\"
",
        target.release,
        wanted.join(" ")
    );
}

/// Reads what the script printed.
fn parse(target: &Target, added: &[Added], output: &str) -> Listing {
    let mut listing = Listing::new();
    let mut names = BTreeSet::new();
    // From the end, because a repo's name comes before its packages.
    for line in output.lines().rev().map(str::trim) {
        if let Some(heading) = line.strip_prefix("# ") {
            if !names.is_empty() {
                let repo = repo_of(target, added, heading);
                listing.entry(repo).or_default().append(&mut names);
            }
        } else if !line.is_empty() {
            // What a package provides comes with a version.
            let name = line.split(' ').next().unwrap_or(line);
            names.insert(name.to_owned());
        }
    }
    listing
}

/// Returns the name that [`place`] gives to a repo in the script's output.
fn repo_of(target: &Target, added: &[Added], heading: &str) -> String {
    let fields: Vec<_> = heading.split(' ').collect();
    if let [uri, release, component, architecture] = fields.as_slice() {
        let is_from =
            |source: &RepoSource| source.url.trim_end_matches('/') == uri.trim_end_matches('/');
        let vendor = added.iter().find(|added| added.sources.iter().any(is_from));
        return match (vendor, *component) {
            (Some(vendor), _) => vendor.id,
            (None, _) if *architecture == "i386" => "i386",
            (None, _) if release.ends_with("-backports") && target.distro == DistroName::Debian => {
                "backports"
            }
            (None, "contrib" | "non-free" | "non-free-firmware") => component,
            (None, _) => MAIN,
        }
        .to_owned();
    }
    let id = heading
        .strip_prefix("added-")
        .and_then(|rest| rest.rsplit_once('-'));
    match (target.distro, heading) {
        (DistroName::Arch, "multilib") => "multilib",
        (DistroName::Gentoo, TESTING) => TESTING,
        (DistroName::Arch, _) if added.iter().any(|added| added.id == heading) => heading,
        (DistroName::Fedora, _) if heading.starts_with("rpmfusion") => "rpmfusion",
        _ => id.map_or(MAIN, |(id, _)| id),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drift::tests::target;

    fn added(id: &'static str, target: &Target) -> Added {
        Added {
            id,
            sources: Catalog::get().repo(id).unwrap().sources(target),
            keys: "KEY".to_owned(),
        }
    }

    #[track_caller]
    fn assert_placed(target: &Target, source: (&str, &str), expected: Option<(&str, &str)>) {
        let source = Source::Repo {
            repo: source.0.to_owned(),
            package: source.1.to_owned(),
        };
        assert_eq!(place(target, &source), expected);
    }

    #[test]
    fn packages_are_looked_for_by_the_name_the_repo_uses() {
        let debian = target(DistroName::Debian, "13");
        assert_placed(
            &debian,
            ("debian-backports", "linux-image-amd64/trixie-backports"),
            Some(("backports", "linux-image-amd64")),
        );
        assert_placed(&debian, ("i386", "libgl1:i386"), Some(("i386", "libgl1")));
        assert_placed(
            &debian,
            ("debian-non-free", "nvidia-driver"),
            Some(("non-free", "nvidia-driver")),
        );
        assert_placed(
            &debian,
            ("docker", "docker-ce"),
            Some(("docker", "docker-ce")),
        );
        assert_placed(&debian, ("linux-surface", "linux-image-surface"), None);
    }

    #[test]
    fn apt_lists_are_split_by_repo() {
        let debian = target(DistroName::Debian, "13");
        let output = "# http://deb.debian.org/debian/ trixie main amd64\nvlc\n\
            # http://deb.debian.org/debian/ trixie main i386\nlibgl1\n\
            # http://deb.debian.org/debian/ trixie contrib amd64\nsteam-installer\n\
            # http://deb.debian.org/debian/ trixie-backports main amd64\nquickshell\n\
            # https://download.docker.com/linux/debian/ trixie stable amd64\ndocker-ce\n";
        let listing = parse(&debian, &[added("docker", &debian)], output);
        for (repo, name) in [
            ("main", "vlc"),
            ("i386", "libgl1"),
            ("contrib", "steam-installer"),
            ("backports", "quickshell"),
            ("docker", "docker-ce"),
        ] {
            assert_eq!(listing[repo], BTreeSet::from([name.to_owned()]), "{repo}");
        }
    }

    #[test]
    fn packages_that_gentoo_still_tests_are_listed_apart() {
        let gentoo = target(DistroName::Gentoo, "");
        let package = |name: &str| Source::Package(name.to_owned());
        let limine = package("sys-boot/limine");
        assert_eq!(
            place(&gentoo, &limine),
            Some(("testing", "sys-boot/limine"))
        );
        let nano = package("app-editors/nano");
        assert_eq!(place(&gentoo, &nano), Some(("main", "app-editors/nano")));
        let output = "# main\nx11-drivers/nvidia-drivers:0/580\n# testing\nsys-boot/limine\n";
        let listing = parse(&gentoo, &[], output);
        assert!(listing["main"].contains("x11-drivers/nvidia-drivers:0/580"));
        assert!(listing["testing"].contains("sys-boot/limine"));
        assert!(!listing["main"].contains("sys-boot/limine"));
    }

    #[test]
    fn a_repo_without_suites_is_added_without_components() {
        let debian = target(DistroName::Debian, "13");
        let mut text = String::new();
        apt_script(&mut text, &debian, &[added("t2linux", &debian)]);
        assert!(
            text.contains("/download/trixie\nSuites: ./\nArchitectures: amd64\n"),
            "{text}"
        );
    }

    #[test]
    fn dnf_and_pacman_lists_are_split_by_repo() {
        let fedora = target(DistroName::Fedora, "45");
        let output = "# added-kernel-vanilla-0\nkernel\n# fedora\nvlc\nvlc.x86_64\n\
            # rpmfusion-nonfree-updates\nsteam\n# updates\nbtop\n";
        let listing = parse(&fedora, &[added("kernel-vanilla", &fedora)], output);
        assert!(listing["kernel-vanilla"].contains("kernel"), "{listing:?}");
        assert!(listing["main"].contains("vlc.x86_64"), "{listing:?}");
        assert!(listing["main"].contains("btop"), "{listing:?}");
        assert!(listing["rpmfusion"].contains("steam"), "{listing:?}");

        let arch = target(DistroName::Arch, "");
        let output =
            "# core\nlinux\n# cachyos\nlinux-cachyos\n# multilib\nsteam\n# groups\ngnome\n";
        let listing = parse(&arch, &[added("cachyos", &arch)], output);
        assert!(listing["cachyos"].contains("linux-cachyos"), "{listing:?}");
        assert!(listing["main"].contains("gnome"), "a group: {listing:?}");
        assert!(listing["multilib"].contains("steam"), "{listing:?}");
    }

    #[test]
    fn a_vendor_s_repo_is_only_read_with_its_pinned_keys() {
        let debian = target(DistroName::Debian, "13");
        let script = script(&debian, &[added("docker", &debian)], &[]);
        for part in [
            "Suites: trixie\n",
            "Signed-By: /etc/apt/keyrings/docker.asc\n",
            "cat > /etc/apt/keyrings/docker.asc <<'END_OF_FILE'\nKEY\n",
        ] {
            assert!(script.contains(part), "{script}");
        }
    }

    /// Alpine's php and Fedora 44's nodejs are names that versioned packages provide.
    #[test]
    fn names_that_other_packages_provide_are_asked_for() {
        for (distro, release) in [(DistroName::Fedora, "44"), (DistroName::Alpine, "3.25")] {
            let script = script(&target(distro, release), &[], &["nodejs", "php"]);
            assert!(script.contains("nodejs php"), "{distro}: {script}");
        }
        let fedora = target(DistroName::Fedora, "44");
        let output = "# fedora\nnodejs22\n# provided\nnodejs = 1:22.23.4\nnodejs(abi) = 127\n";
        let listing = parse(&fedora, &[], output);
        assert!(listing["main"].contains("nodejs"), "{listing:?}");
    }

    #[test]
    fn a_key_only_counts_by_its_whole_fingerprint() {
        let listing = "pub:-:4096:1:AAAA:::::::\nfpr:::::::::0123ABCD:\n";
        assert!(has_key(listing, "0123ABCD"));
        assert!(!has_key(listing, "ABCD"));
    }

    #[test]
    fn a_subkey_is_not_a_pinned_key() {
        let listing = "pub:-:4096:1:AAAA:::::::\nfpr:::::::::0123ABCD:\n\
            sub:-:4096:1:BBBB:::::::\nfpr:::::::::4567CDEF:\n";
        assert!(has_key(listing, "0123ABCD"));
        assert!(!has_key(listing, "4567CDEF"));
    }

    #[test]
    fn a_wanted_repo_without_a_list_is_found() {
        let fedora = target(DistroName::Fedora, "45");
        let source = |repo: &str| Source::Repo {
            repo: repo.to_owned(),
            package: "steam".to_owned(),
        };
        let wanted: Wanted = [source("rpmfusion"), source("linux-surface")]
            .into_iter()
            .map(|source| (source, BTreeSet::from(["example"])))
            .collect();
        let empty = parse(&fedora, &[], "# fedora\nvlc\n");
        // tuxsculpt can't add the other one, so nothing is expected of it.
        let expected = BTreeSet::from(["rpmfusion"]);
        assert_eq!(empty_repos(&fedora, &wanted, &empty), expected);
        let full = parse(&fedora, &[], "# rpmfusion-nonfree\nsteam\n");
        assert_eq!(empty_repos(&fedora, &wanted, &full), BTreeSet::new());
    }
}
