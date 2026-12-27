//! Checks what isn't in a distro's repos: the AUR, Flathub, the Snap Store, npm, install scripts,
//! releases and Git repositories.

use std::process::Command;

use serde_json::Value;
use tuxsculpt::catalog::Source;

use super::{Found, Wanted, join};

/// How many addresses are asked for at once.
const AT_ONCE: usize = 8;
/// curl waits 1 second before the first retry, and twice as long before each one after it.
const CURL: [&str; 10] = [
    "--silent",
    "--show-error",
    "--location",
    "--globoff",
    "--proto",
    "=https",
    "--retry",
    "4",
    "--max-time",
    "60",
];

/// What asking for an address found.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Exists,
    /// What happened to it.
    Gone(String),
    /// The site doesn't answer programs, so this says nothing about the page.
    Refused(u16),
}

/// Checks everything wanted that isn't a package of a distro.
pub(super) fn check(wanted: &Wanted) -> Result<Found, String> {
    let mut found = Found::default();
    let aur = || {
        wanted.iter().filter_map(|(source, paths)| match source {
            Source::Aur(name) => Some((name.as_str(), paths)),
            _ => None,
        })
    };
    let existing = aur_packages(aur().map(|(name, _)| name))?;
    for (name, paths) in aur() {
        found.checked += 1;
        if !existing.iter().any(|existing| existing == name) {
            let used = join(paths);
            let problem = format!("\"{name}\" isn't in the AUR. Used by {used}.");
            found.problems.push(problem);
        }
    }
    let pages: Vec<_> = wanted
        .iter()
        .filter_map(|(source, paths)| {
            let (name, url) = page(source)?;
            Some((name, url, join(paths)))
        })
        .collect();
    for batch in pages.chunks(AT_ONCE) {
        let results: Vec<_> = std::thread::scope(|scope| {
            let running: Vec<_> = batch
                .iter()
                .map(|(_, url, _)| scope.spawn(move || ask(url)))
                .collect();
            let crashed = |_| Err("The check crashed.".to_owned());
            running
                .into_iter()
                .map(|thread| thread.join().unwrap_or_else(crashed))
                .collect()
        });
        for ((name, _, used), result) in batch.iter().zip(results) {
            found.checked += 1;
            match result {
                Ok(Outcome::Exists) => {}
                Ok(Outcome::Gone(why)) => {
                    let problem = format!("{name} {why} Used by {used}.");
                    found.problems.push(problem);
                }
                Ok(Outcome::Refused(status)) => found.notes.push(format!(
                    "{name} wasn't checked, because the site refused with {status}. Used by {used}."
                )),
                Err(error) => {
                    let problem = format!("{name} couldn't be checked. {error} Used by {used}.");
                    found.problems.push(problem);
                }
            }
        }
    }
    Ok(found)
}

/// Returns a source's name, and an address that only exists when it does. `None` for what's
/// checked another way.
fn page(source: &Source) -> Option<(&str, String)> {
    match source {
        Source::Flatpak(id) => Some((id, format!("https://flathub.org/api/v2/appstream/{id}"))),
        Source::Snap(name) => {
            let url = format!("https://api.snapcraft.io/v2/snaps/info/{name}");
            Some((name, url))
        }
        Source::Npm(name) => {
            let escaped = name.replace('/', "%2F");
            Some((name, format!("https://registry.npmjs.org/{escaped}")))
        }
        Source::Script(url) | Source::Release(url) | Source::Git(url) => Some((url, url.clone())),
        Source::Package(_) | Source::Repo { .. } | Source::Aur(_) => None,
    }
}

/// Asks for a page.
fn ask(url: &str) -> Result<Outcome, String> {
    let written = curl(&[
        "--output",
        "/dev/null",
        "--write-out",
        "%{http_code} %{url_effective}",
        // The Snap Store needs it, and other sites ignore it.
        "--header",
        "Snap-Device-Series: 16",
        "--",
        url,
    ])?;
    let unclear = || format!("curl answered \"{written}\".");
    let (status, reached) = written.split_once(' ').ok_or_else(unclear)?;
    judge(url, status.parse().map_err(|_| unclear())?, reached)
}

/// Decides what a site's answer means.
fn judge(url: &str, status: u16, reached: &str) -> Result<Outcome, String> {
    let plain = |url: &str| url.trim_end_matches('/').to_lowercase();
    // GitHub keeps the files of releases on another server.
    let is_project = url.starts_with("https://github.com/") && !url.contains("/releases/download/");
    match status {
        // Someone else can take a GitHub project's old name, so the new one has to be used.
        200..=299 if is_project && plain(url) != plain(reached) => {
            Ok(Outcome::Gone(format!("moved to {reached}.")))
        }
        200..=299 => Ok(Outcome::Exists),
        404 | 410 => Ok(Outcome::Gone("doesn't exist.".to_owned())),
        401 | 403 | 429 => Ok(Outcome::Refused(status)),
        _ => Err(format!("The site answered with {status}.")),
    }
}

/// Returns which of these packages the AUR has.
fn aur_packages<'a>(names: impl Iterator<Item = &'a str>) -> Result<Vec<String>, String> {
    let args: Vec<_> = names.map(|name| format!("arg[]={name}")).collect();
    let url = format!("https://aur.archlinux.org/rpc/v5/info?{}", args.join("&"));
    let answer = curl(&["--fail", "--", &url])?;
    let answer: Value = serde_json::from_str(&answer)
        .map_err(|error| format!("The AUR's answer isn't JSON: {error}."))?;
    let results = answer["results"]
        .as_array()
        .ok_or("The AUR's answer has no results.")?;
    let names = results.iter().filter_map(|result| result["Name"].as_str());
    Ok(names.map(str::to_owned).collect())
}

/// Saves a page to a file.
pub(super) fn download(url: &str, file: &str) -> Result<(), String> {
    curl(&["--fail", "--output", file, "--", url]).map(drop)
}

/// Runs curl and returns what it prints.
fn curl(args: &[&str]) -> Result<String, String> {
    let output = Command::new("curl")
        .args(CURL)
        .args(args)
        .output()
        .map_err(|error| format!("Couldn't run curl: {error}."))?;
    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr);
        return Err(details.trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_page_is_a_problem_and_a_refused_one_is_not() {
        let url = "https://example.com/install.sh";
        assert_eq!(judge(url, 200, url), Ok(Outcome::Exists));
        assert!(matches!(judge(url, 404, url), Ok(Outcome::Gone(_))));
        assert_eq!(judge(url, 403, url), Ok(Outcome::Refused(403)));
        assert!(judge(url, 503, url).is_err());
    }

    #[test]
    fn a_renamed_project_says_its_new_address() {
        let old = "https://github.com/old/name";
        assert_eq!(
            judge(old, 200, "https://github.com/new/name"),
            Ok(Outcome::Gone(
                "moved to https://github.com/new/name.".to_owned()
            ))
        );
        assert_eq!(
            judge(old, 200, "https://github.com/Old/name/"),
            Ok(Outcome::Exists)
        );
        // Other sites may send people to a mirror.
        let script = "https://get.example.com";
        assert_eq!(
            judge(script, 200, "https://cdn.example.com/x"),
            Ok(Outcome::Exists)
        );
    }

    #[test]
    fn a_file_of_a_release_may_be_on_another_server() {
        let file = "https://github.com/some/project/releases/download/v1/file.tar.gz";
        let reached = "https://release-assets.githubusercontent.com/1/2?name=file.tar.gz";
        assert_eq!(judge(file, 200, reached), Ok(Outcome::Exists));
        assert!(matches!(judge(file, 404, file), Ok(Outcome::Gone(_))));
    }

    #[test]
    fn names_with_a_scope_fit_in_an_address() {
        let codex = Source::Npm("@openai/codex".to_owned());
        let (name, url) = page(&codex).unwrap();
        assert_eq!(name, "@openai/codex");
        assert_eq!(url, "https://registry.npmjs.org/@openai%2Fcodex");
        assert_eq!(page(&Source::Package("vlc".to_owned())), None);
    }
}
