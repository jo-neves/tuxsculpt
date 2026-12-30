//! Replaces this program with the newest release.

use std::{
    env, fs,
    io::{self, Write as _},
    path::Path,
};

use semver::Version;
use serde::Serialize;
use tempfile::NamedTempFile;

use crate::{diagnostic::Diagnostic, release::Release};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What an update did.
#[derive(Debug, Serialize)]
pub(crate) struct Updated {
    /// Whether there was a newer version.
    #[serde(rename = "updated")]
    pub(crate) did_update: bool,
    /// The version from before.
    pub(crate) from: &'static str,
    /// The version that's there now.
    pub(crate) version: String,
}

/// Replaces this program with the newest release, if that's newer.
pub(crate) fn update() -> Result<Updated, Diagnostic> {
    let program = env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|error| not_replaced(&error))?;
    if let Some(command) = other_tool(&program) {
        let message = "Another tool installed this tuxsculpt, and has to update it too.";
        return Err(
            Diagnostic::general("installed_by_other_tool", message.to_owned())
                .fix(format!("Run \"{command}\".")),
        );
    }
    let release = Release::newest()?;
    // Anything else could be an older version, with known problems.
    if !is_newer(release.version(), VERSION) {
        return Ok(Updated {
            did_update: false,
            from: VERSION,
            version: VERSION.to_owned(),
        });
    }
    let bytes = release.program(&target())?;
    let replace = || {
        let mut file = NamedTempFile::new()?;
        file.write_all(&bytes)?;
        file.flush()?;
        self_replace::self_replace(file.path())
    };
    replace().map_err(|error| not_replaced(&error))?;
    Ok(Updated {
        did_update: true,
        from: VERSION,
        version: release.version().to_owned(),
    })
}

/// The newest release.
#[cfg(target_os = "linux")]
#[derive(Debug, Serialize)]
pub(crate) struct Newest {
    pub(crate) version: String,
    /// Whether it's newer than this one.
    pub(crate) is_newer: bool,
}

/// Looks up the newest release.
#[cfg(target_os = "linux")]
pub(crate) fn newest() -> Result<Newest, Diagnostic> {
    let release = Release::newest()?;
    Ok(Newest {
        version: release.version().to_owned(),
        is_newer: is_newer(release.version(), VERSION),
    })
}

fn is_newer(version: &str, than: &str) -> bool {
    let version = Version::parse(version).ok();
    version.is_some_and(|version| Version::parse(than).is_ok_and(|than| version > than))
}

/// Returns the name that releases have for this kind of computer.
fn target() -> String {
    let system = match env::consts::OS {
        "macos" => "apple-darwin",
        "windows" => "pc-windows-msvc",
        // It runs on every Linux, whatever this one was built for.
        _ => "unknown-linux-musl",
    };
    format!("{}-{system}", env::consts::ARCH)
}

/// Returns the command that updates `program` when a package manager installed it. Replacing the
/// file would only last until that tool's next update.
fn other_tool(program: &Path) -> Option<&'static str> {
    let path = program.to_string_lossy().replace('\\', "/");
    let by_folder = [
        ("/_npx/", "npx tuxsculpt@latest"),
        ("/node_modules/", "npm install --global tuxsculpt@latest"),
        ("/uv/tools/", "uv tool upgrade tuxsculpt"),
        ("/uv/archive-", "uvx tuxsculpt@latest"),
        // On Windows.
        ("/uv/cache/archive-", "uvx tuxsculpt@latest"),
        ("/pipx/venvs/", "pipx upgrade tuxsculpt"),
    ];
    if let Some((_, command)) = by_folder.iter().find(|(folder, _)| path.contains(folder)) {
        return Some(command);
    }
    // The folder that has "bin", or "Scripts" on Windows.
    let prefix = program.parent()?.parent()?;
    if has_python_package(prefix) {
        return Some("pip install --upgrade tuxsculpt");
    }
    // The shell installer uses cargo's folder too, but not its list.
    let list = fs::read_to_string(prefix.join(".crates.toml")).unwrap_or_default();
    list.contains("\"tuxsculpt ")
        .then_some("cargo install tuxsculpt --locked")
}

/// Returns whether pip installed `tuxsculpt` in `prefix`.
fn has_python_package(prefix: &Path) -> bool {
    let entries = |folder: &Path| {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    // Windows has them in "Lib", or right in the folder of a user's own packages. The others have a
    // folder for each version of Python, which Fedora keeps in "lib64".
    let mut libraries = entries(&prefix.join("lib"));
    libraries.extend(entries(&prefix.join("lib64")));
    libraries.extend([prefix.join("Lib"), prefix.to_owned()]);
    libraries
        .iter()
        .flat_map(|library| ["site-packages", "dist-packages"].map(|name| library.join(name)))
        .flat_map(|packages| entries(&packages))
        .any(|package| {
            let name = package.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("tuxsculpt-") && name.ends_with(".dist-info")
        })
}

fn not_replaced(error: &io::Error) -> Diagnostic {
    if error.kind() == io::ErrorKind::PermissionDenied {
        let message = "You can't change the folder that tuxsculpt is in.".to_owned();
        return Diagnostic::general("needs_root", message)
            .fix("Run it again with sudo, or as an administrator in Windows.");
    }
    let message = format!("Couldn't replace tuxsculpt: {error}. The old version is still there.");
    Diagnostic::general("program_not_replaced", message)
        .fix("Make sure that there's enough free space, then try again.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(is_newer("1.2.0", "1.2.0-rc.1"));
        assert!(!is_newer("1.2.0", "1.2.0"));
        assert!(!is_newer("1.1.9", "1.2.0-rc.1"));
        assert!(!is_newer("latest", "1.2.0"));
    }

    #[test]
    fn a_folder_that_only_root_can_change_says_so() {
        let denied = not_replaced(&io::ErrorKind::PermissionDenied.into());
        assert_eq!(denied.code, "needs_root");
        let full = not_replaced(&io::ErrorKind::StorageFull.into());
        assert_eq!(full.code, "program_not_replaced");
    }

    #[test]
    fn windows_paths_name_the_tool_too() {
        let path = Path::new(r"C:\Users\me\AppData\npm\node_modules\@tuxsculpt\x\tuxsculpt.exe");
        assert_eq!(
            other_tool(path),
            Some("npm install --global tuxsculpt@latest")
        );
        let path =
            Path::new(r"C:\Users\me\AppData\Local\uv\cache\archive-v0\x\Scripts\tuxsculpt.exe");
        assert_eq!(other_tool(path), Some("uvx tuxsculpt@latest"));
    }

    #[test]
    fn packages_of_pip_are_found_in_every_layout() {
        for packages in [
            "lib/python3.15/site-packages",
            "lib64/python3.15/site-packages",
            "Lib/site-packages",
            "site-packages",
        ] {
            let prefix = tempfile::tempdir().unwrap();
            assert!(!has_python_package(prefix.path()));
            let package = prefix
                .path()
                .join(packages)
                .join("tuxsculpt-1.0.0.dist-info");
            fs::create_dir_all(package).unwrap();
            assert!(has_python_package(prefix.path()), "{packages}");
        }
    }
}
