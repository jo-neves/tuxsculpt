//! What a release needs besides `dist`: checks before anything is published, the npm packages, and
//! the signed list of hashes that `tuxsculpt` checks its downloads with.

use std::{
    fmt::Write as _,
    fs,
    io::{Cursor, Read as _, Write as _},
    path::{Path, PathBuf},
    process::Command,
};

use minisign::{KeyAlgorithm, KeyPair, PublicKey, PublicKeyBox, SecretKeyBox};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::drift::listing::output;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DESCRIPTION: &str =
    "Installs the Linux system you describe on Arch, Debian, Ubuntu, Fedora or Alpine";
const LICENSE: &str = "AGPL-3.0-or-later";
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// The key that `tuxsculpt` checks its downloads with.
const KEY_FILE: &str = "src/release/release.pub";
/// The environment variable with the other half.
const SECRET: &str = "TUXSCULPT_RELEASE_KEY";
const LIST: &str = "checksums.txt";
const LAUNCHER: &str = "tuxsculpt.js";

/// A computer that has its own npm package: its Rust target, and npm's names for it.
struct Platform {
    target: &'static str,
    package: &'static str,
    os: &'static str,
    cpu: &'static str,
}

/// The Linux programs need no C library, so they run on every distro. That's why their packages don't
/// ask npm for one.
const PLATFORMS: [Platform; 6] = [
    Platform {
        target: "x86_64-unknown-linux-musl",
        package: "@tuxsculpt/linux-x64-musl",
        os: "linux",
        cpu: "x64",
    },
    Platform {
        target: "aarch64-unknown-linux-musl",
        package: "@tuxsculpt/linux-arm64-musl",
        os: "linux",
        cpu: "arm64",
    },
    Platform {
        target: "x86_64-pc-windows-msvc",
        package: "@tuxsculpt/win32-x64",
        os: "win32",
        cpu: "x64",
    },
    Platform {
        target: "aarch64-pc-windows-msvc",
        package: "@tuxsculpt/win32-arm64",
        os: "win32",
        cpu: "arm64",
    },
    Platform {
        target: "x86_64-apple-darwin",
        package: "@tuxsculpt/darwin-x64",
        os: "darwin",
        cpu: "x64",
    },
    Platform {
        target: "aarch64-apple-darwin",
        package: "@tuxsculpt/darwin-arm64",
        os: "darwin",
        cpu: "arm64",
    },
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("Couldn't read {}: {error}.", path.display()))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|error| format!("Couldn't write {}: {error}.", path.display()))
}

/// Checks that everything is ready to release `tag`.
pub(crate) fn check(tag: &str) -> Result<String, String> {
    let changelog = read(&repo().join("CHANGELOG.md"))?;
    let key = read(&repo().join(KEY_FILE))?;
    let problems = problems(tag, VERSION, &changelog, &key);
    if problems.is_empty() {
        return Ok(format!("{tag} is ready to release."));
    }
    Err(problems.join("\n"))
}

/// Returns what's left to do before `version` can be released as `tag`.
fn problems(tag: &str, version: &str, changelog: &str, key: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if tag != format!("v{version}") {
        problems.push(format!(
            "The tag is {tag}, but the version in Cargo.toml is {version}."
        ));
    }
    if public_key(key).is_err() {
        problems.push(format!(
            "{KEY_FILE} has no key, so tuxsculpt couldn't check its downloads. See docs/releasing.md."
        ));
    }
    // A test release, such as 1.1.0-rc.1, comes before the changelog has a date.
    let is_final = !version.contains('-');
    let heading = format!("## [{version}] - ");
    let date = changelog
        .lines()
        .find_map(|line| line.strip_prefix(&heading));
    if is_final && date.is_none_or(|date| date.parse::<jiff::civil::Date>().is_err()) {
        problems.push(format!(
            "CHANGELOG.md needs a section with the heading \"{heading}<date>\"."
        ));
    }
    problems
}

fn public_key(text: &str) -> Result<PublicKey, String> {
    PublicKeyBox::from_string(text)
        .and_then(PublicKeyBox::into_public_key)
        .map_err(|error| format!("{KEY_FILE} isn't a key: {error}."))
}

/// Makes the key that signs releases. The secret half goes to a file outside the repo.
pub(crate) fn key(secret: &Path) -> Result<String, String> {
    let public = repo().join(KEY_FILE);
    write_key(secret, &public)?;
    Ok(format!(
        "Commit {KEY_FILE}. Save the text in {} as the secret {SECRET} on GitHub, keep a copy somewhere safe, and delete the file.",
        secret.display()
    ))
}

fn write_key(secret: &Path, public: &Path) -> Result<(), String> {
    // Versions with the old key would refuse their own files, if those were signed again.
    if fs::read_to_string(public).is_ok_and(|key| !key.trim().is_empty()) {
        return Err(format!("{} already has a key.", public.display()));
    }
    let failed = |error: minisign::PError| format!("Couldn't make a key: {error}.");
    // tuxsculpt and every version of minisign can check this kind.
    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).map_err(failed)?;
    let text = pair.sk.to_box(None).map_err(failed)?.into_string();
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(secret)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|error| format!("Couldn't write {}: {error}.", secret.display()))?;
    write(public, &pair.pk.to_box().map_err(failed)?.into_string())
}

/// Writes the folder of each npm package below `to`, with the programs in the archives that `dist`
/// built. It prints them in the order to publish: the main package needs the others.
pub(crate) fn npm(archives: &Path, to: &Path) -> Result<String, String> {
    let mut folders = Vec::new();
    for platform in &PLATFORMS {
        let folder = to.join(platform.package.replace(['@', '/'], ""));
        unpack(archives, platform, &folder)?;
        write_manifest(&folder, &platform_manifest(platform))?;
        folders.push(folder);
    }
    let main = to.join("tuxsculpt");
    create(&main)?;
    for (from, name) in [
        ("npm/tuxsculpt.js", LAUNCHER),
        ("README.md", "README.md"),
        ("LICENSE", "LICENSE"),
    ] {
        fs::copy(repo().join(from), main.join(name))
            .map_err(|error| format!("Couldn't copy {from}: {error}."))?;
    }
    write_manifest(&main, &main_manifest())?;
    folders.push(main);
    let folders: Vec<_> = folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect();
    Ok(folders.join("\n"))
}

fn create(folder: &Path) -> Result<(), String> {
    fs::create_dir_all(folder)
        .map_err(|error| format!("Couldn't create {}: {error}.", folder.display()))
}

/// Unpacks the program for a computer, and the licences next to it.
fn unpack(archives: &Path, platform: &Platform, folder: &Path) -> Result<(), String> {
    create(folder)?;
    let name = format!("tuxsculpt-{}", platform.target);
    let program = if platform.os == "win32" {
        let archive = archives.join(format!("{name}.zip"));
        output(
            Command::new("unzip")
                .arg("-qo")
                .arg(archive)
                .arg("-d")
                .arg(folder),
        )?;
        "tuxsculpt.exe"
    } else {
        let archive = archives.join(format!("{name}.tar.gz"));
        output(
            Command::new("tar")
                .args(["--strip-components=1", "-xzf"])
                .arg(archive)
                .arg("-C")
                .arg(folder),
        )?;
        "tuxsculpt"
    };
    if folder.join(program).is_file() {
        return Ok(());
    }
    Err(format!(
        "The archive for {} has no {program}.",
        platform.target
    ))
}

fn write_manifest(folder: &Path, manifest: &Value) -> Result<(), String> {
    write(&folder.join("package.json"), &format!("{manifest:#}\n"))
}

fn platform_manifest(platform: &Platform) -> Value {
    json!({
        "name": platform.package,
        "version": VERSION,
        "description": format!("The program of tuxsculpt for {} on {}. Install \"tuxsculpt\" instead", platform.os, platform.cpu),
        "license": LICENSE,
        "repository": { "type": "git", "url": format!("git+{REPO}.git") },
        "os": [platform.os],
        "cpu": [platform.cpu],
        "preferUnplugged": true,
    })
}

fn main_manifest() -> Value {
    let platforms: Map<_, _> = PLATFORMS
        .iter()
        // Exactly the same version, because the launcher only knows this one.
        .map(|platform| (platform.package.to_owned(), VERSION.into()))
        .collect();
    json!({
        "name": "tuxsculpt",
        "version": VERSION,
        "description": DESCRIPTION,
        "license": LICENSE,
        "repository": { "type": "git", "url": format!("git+{REPO}.git") },
        "homepage": REPO,
        "bin": { "tuxsculpt": LAUNCHER },
        "engines": { "node": ">=18" },
        "optionalDependencies": platforms,
    })
}

/// Writes a list of the hashes of the files in a folder, and signs it. With `throwaway`, the key is
/// new and forgotten, to try this without the real one.
pub(crate) fn sign(folder: &Path, throwaway: bool) -> Result<String, String> {
    let failed = |error: minisign::PError| format!("Couldn't sign the list: {error}.");
    let secret = if throwaway {
        KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)
            .map_err(failed)?
            .sk
    } else {
        let secret = std::env::var(SECRET)
            .map_err(|_| format!("Set {SECRET} to the release's secret key."))?;
        SecretKeyBox::from_string(&secret)
            .and_then(SecretKeyBox::into_unencrypted_secret_key)
            .map_err(failed)?
    };
    let public = PublicKey::from_secret_key(&secret).map_err(failed)?;
    if !throwaway && public != public_key(&read(&repo().join(KEY_FILE))?)? {
        return Err(format!("{SECRET} doesn't belong to {KEY_FILE}."));
    }
    let list = list(folder)?;
    let comment = format!("tuxsculpt {VERSION}");
    let signature =
        minisign::sign(None, &secret, Cursor::new(&list), Some(&comment), None).map_err(failed)?;
    write(&folder.join(LIST), &list)?;
    write(
        &folder.join(format!("{LIST}.minisig")),
        &signature.into_string(),
    )?;
    Ok(format!(
        "Signed with the key {}:\n{list}",
        public.to_base64()
    ))
}

/// Returns the hash and name of each file in a folder, as `sha256sum` writes them.
fn list(folder: &Path) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("Couldn't read {}: {error}.", folder.display());
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(LIST) {
            files.push((name, entry.path()));
        }
    }
    if files.is_empty() {
        return Err(format!("{} has no files to sign.", folder.display()));
    }
    files.sort();
    let mut list = String::new();
    for (name, path) in files {
        let mut hasher = Sha256::new();
        let mut file = fs::File::open(&path).map_err(failed)?;
        // The ISO is too large to read at once.
        let mut part = vec![0; 1 << 20];
        loop {
            match file.read(&mut part).map_err(failed)? {
                0 => break,
                size => hasher.update(&part[..size]),
            }
        }
        for byte in hasher.finalize() {
            // Writing to a string can't fail.
            let _ = write!(list, "{byte:02x}");
        }
        let _ = writeln!(list, "  {name}");
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "# Changelog\n\n## [2.0.0] - 2027-01-31\n\nText.\n";

    fn key() -> String {
        let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        pair.pk.to_box().unwrap().into_string()
    }

    #[test]
    fn a_release_needs_its_version_a_date_and_a_key() {
        let key = key();
        let found =
            |tag, version, changelog, key: &str| problems(tag, version, changelog, key).len();
        assert_eq!(found("v2.0.0", "2.0.0", CHANGELOG, &key), 0);
        assert_eq!(found("v2.0.1", "2.0.0", CHANGELOG, &key), 1);
        assert_eq!(found("2.0.0", "2.0.0", CHANGELOG, &key), 1);
        assert_eq!(found("v2.0.0", "2.0.0", CHANGELOG, ""), 1);
        assert_eq!(found("v2.1.0", "2.1.0", CHANGELOG, &key), 1);
        let undated = CHANGELOG.replace("2027-01-31", "TBD");
        assert_eq!(found("v2.0.0", "2.0.0", &undated, &key), 1);
        // A test release comes before the date is known.
        assert_eq!(found("v2.1.0-rc.1", "2.1.0-rc.1", CHANGELOG, &key), 0);
    }

    #[test]
    fn a_key_is_only_made_once() {
        let folder = tempfile::tempdir().unwrap();
        let (secret, public) = (folder.path().join("secret"), folder.path().join("public"));
        write(&public, "").unwrap();
        write_key(&secret, &public).unwrap();

        let made = SecretKeyBox::from_string(&read(&secret).unwrap()).unwrap();
        let made = made.into_unencrypted_secret_key().unwrap();
        let expected = public_key(&read(&public).unwrap()).unwrap();
        assert_eq!(PublicKey::from_secret_key(&made).unwrap(), expected);
        // Where tuxsculpt reads it.
        let line = read(&public).unwrap().lines().nth(1).unwrap().to_owned();
        assert_eq!(line, expected.to_base64());

        assert!(write_key(&folder.path().join("other"), &public).is_err());
        write(&public, "").unwrap();
        assert!(write_key(&secret, &public).is_err());
    }

    #[test]
    fn the_launcher_knows_every_package() {
        let launcher = read(&repo().join("npm/tuxsculpt.js")).unwrap();
        for Platform {
            package, os, cpu, ..
        } in PLATFORMS
        {
            let line = format!("\"{os}-{cpu}\": \"{package}\"");
            assert!(launcher.contains(&line), "{line}");
        }
        assert_eq!(launcher.matches("\"@tuxsculpt/").count(), PLATFORMS.len());
    }

    #[test]
    fn dist_builds_every_package() {
        let config = read(&repo().join("dist-workspace.toml")).unwrap();
        let targets = config.split("targets = [").nth(1).unwrap();
        let targets = targets.split(']').next().unwrap();
        for platform in &PLATFORMS {
            assert!(targets.contains(platform.target), "{}", platform.target);
        }
        assert_eq!(targets.matches('"').count(), 2 * PLATFORMS.len());
    }

    // The release only does this on Linux, with programs that Windows doesn't have.
    #[test]
    #[cfg(target_os = "linux")]
    fn packages_have_what_the_archives_have() {
        let folder = tempfile::tempdir().unwrap();
        let (archives, to) = (folder.path().join("archives"), folder.path().join("npm"));
        let missing = npm(&archives, &to).unwrap_err();
        assert!(missing.contains("x86_64-unknown-linux-musl"), "{missing}");

        for Platform { target, os, .. } in &PLATFORMS {
            let name = format!("tuxsculpt-{target}");
            let inside = archives.join(&name);
            create(&inside).unwrap();
            let is_windows = *os == "win32";
            let program = if is_windows {
                "tuxsculpt.exe"
            } else {
                "tuxsculpt"
            };
            write(&inside.join(program), target).unwrap();
            let mut command = if is_windows {
                let mut command = Command::new("python3");
                command
                    .args(["-I", "-m", "zipfile", "-c"])
                    .arg(archives.join(format!("{name}.zip")))
                    .arg(program)
                    .current_dir(&inside);
                command
            } else {
                let mut command = Command::new("tar");
                command
                    .arg("-czf")
                    .arg(archives.join(format!("{name}.tar.gz")))
                    .arg(&name)
                    .current_dir(&archives);
                command
            };
            output(&mut command).unwrap();
        }
        let folders = npm(&archives, &to).unwrap();
        assert_eq!(folders.lines().count(), 7);
        // It needs the others, so it's published after them.
        assert!(folders.lines().last().unwrap().ends_with("/tuxsculpt"));
        let program = read(&to.join("tuxsculptwin32-arm64/tuxsculpt.exe")).unwrap();
        assert_eq!(program, "aarch64-pc-windows-msvc");
        let manifest = read(&to.join("tuxsculpt/package.json")).unwrap();
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(
            manifest["optionalDependencies"]["@tuxsculpt/darwin-arm64"],
            VERSION
        );
    }

    #[test]
    fn the_list_can_be_checked_with_its_key() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        assert!(sign(folder, true).unwrap_err().contains("no files"));
        for name in ["b.iso", "a.tar.gz"] {
            write(&folder.join(name), "abc").unwrap();
        }
        // Again, to see that the list doesn't have itself.
        sign(folder, true).unwrap();
        let signed = sign(folder, true).unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let list = read(&folder.join(LIST)).unwrap();
        assert_eq!(list, format!("{hash}  a.tar.gz\n{hash}  b.iso\n"));

        let key = signed.lines().next().unwrap().split(' ').nth(4).unwrap();
        let key = PublicKey::from_base64(key.trim_end_matches(':')).unwrap();
        let signature = read(&folder.join("checksums.txt.minisig")).unwrap();
        let signature = minisign::SignatureBox::from_string(&signature).unwrap();
        minisign::verify(&key, &signature, Cursor::new(&list), true, false, false).unwrap();
        assert_eq!(
            signature.trusted_comment().unwrap(),
            format!("tuxsculpt {VERSION}")
        );
    }
}
