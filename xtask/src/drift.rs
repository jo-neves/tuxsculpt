//! Checks that everything in the catalog still exists where it's installed from. Distros rename
//! and drop packages, vendors change their keys, and projects move.

pub(crate) mod listing;
mod web;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use jiff::civil::Date;
use tuxsculpt::{
    catalog::{Availability, Catalog, Entry, Extra, Route, Source, Target},
    config::system::{DistroName, Firmware, Init},
    resolve::CURRENT_NVIDIA_BRANCH,
};

use self::listing::Listing;

/// The part that isn't about a distro's packages: the AUR, Flathub, npm, scripts and so on.
const WEB: &str = "web";
/// How many parts run at once. Each one is a container that reads a distro's package lists.
const AT_ONCE: usize = 4;
/// The lowest similarity, from 0 to 1, of a name worth suggesting.
const MIN_SIMILARITY: f64 = 0.8;
const SUGGESTIONS: usize = 3;

/// What the catalog installs, with the options that need each thing.
type Wanted = BTreeMap<Source, BTreeSet<&'static str>>;

/// Runs the parts with these names, or all of them.
pub(crate) fn run(names: &[&str]) -> Result<String, String> {
    let targets = targets(today());
    let known = part_names(&targets);
    if let Some(unknown) = names
        .iter()
        .find(|name| !known.iter().any(|known| known.as_str() == **name))
    {
        return Err(format!(
            "There's no \"{unknown}\" to check. Use: {}.",
            known.join(", ")
        ));
    }
    let chosen: Vec<_> = known
        .iter()
        .filter(|name| names.is_empty() || names.contains(&name.as_str()))
        .collect();
    let check = |name: &str| {
        eprintln!("Checking {name}…");
        match targets.iter().find(|target| part_name(target) == name) {
            Some(target) => check_distro(target),
            None => web::check(&wanted_everywhere(&targets)),
        }
    };
    let mut report = String::new();
    let mut failed = false;
    for batch in chosen.chunks(AT_ONCE) {
        let results: Vec<_> = std::thread::scope(|scope| {
            let running: Vec<_> = batch
                .iter()
                .map(|name| (name, scope.spawn(move || check(name))))
                .collect();
            running
                .into_iter()
                .map(|(name, thread)| {
                    let crashed = |_| Err("The check crashed.".to_owned());
                    (name, thread.join().unwrap_or_else(crashed))
                })
                .collect()
        });
        for (name, result) in results {
            failed |= result
                .as_ref()
                .map_or(true, |found| !found.problems.is_empty());
            write_part(&mut report, name, &result);
        }
    }
    if failed {
        return Err(report);
    }
    Ok(report)
}

/// Returns the names of the parts as a JSON list, for a CI matrix.
pub(crate) fn list() -> String {
    serde_json::json!(part_names(&targets(today()))).to_string()
}

fn today() -> Date {
    jiff::Zoned::now().date()
}

/// What checking a part found.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    checked: usize,
    problems: Vec<String>,
    /// What couldn't be checked, which doesn't mean that anything is wrong.
    notes: Vec<String>,
}

/// Adds a part's result to the report.
fn write_part(report: &mut String, name: &str, result: &Result<Found, String>) {
    let found = match result {
        Ok(found) => found,
        Err(error) => {
            // Writing to a string can't fail.
            let _ = writeln!(report, "{name}: couldn't be checked. {error}");
            return;
        }
    };
    let count = match found.problems.len() {
        0 => "no problems".to_owned(),
        1 => "1 problem".to_owned(),
        count => format!("{count} problems"),
    };
    let _ = writeln!(report, "{name}: {} checked, {count}", found.checked);
    for problem in &found.problems {
        let _ = writeln!(report, "  ! {problem}");
    }
    for note in &found.notes {
        let _ = writeln!(report, "  Note: {note}");
    }
}

/// Returns each distro release that can be installed on `today`.
fn targets(today: Date) -> Vec<Target> {
    let mut found = Vec::new();
    for distro in DistroName::ALL {
        let releases: Vec<String> = match Catalog::get().releases(distro) {
            Some(releases) => releases
                .ends
                .iter()
                .filter(|(_, end)| **end >= today)
                .map(|(release, _)| release.clone())
                .collect(),
            None => vec![String::new()],
        };
        // Macs with Apple's own processor only run Fedora.
        let has_macs = distro == DistroName::Fedora;
        for release in releases {
            let target = Target {
                distro,
                release,
                nvidia_branch: CURRENT_NVIDIA_BRANCH.to_owned(),
                firmware: Firmware::Uefi,
                x86_level: None,
                is_apple_silicon: false,
                init: default_init(distro),
                is_musl: distro == DistroName::Alpine,
            };
            let mac = has_macs.then(|| Target {
                is_apple_silicon: true,
                ..target.clone()
            });
            found.push(target);
            found.extend(mac);
        }
    }
    found
}

/// Returns the init system that a distro uses unless the config says otherwise.
fn default_init(distro: DistroName) -> Init {
    match distro {
        DistroName::Alpine | DistroName::Gentoo => Init::Openrc,
        _ => Init::Systemd,
    }
}

fn part_names(targets: &[Target]) -> Vec<String> {
    let web = std::iter::once(WEB.to_owned());
    targets.iter().map(part_name).chain(web).collect()
}

/// Returns a target's name, such as `debian-13`.
fn part_name(target: &Target) -> String {
    let distro = target.distro.to_string().to_lowercase();
    if target.release.is_empty() {
        return distro;
    }
    let suffix = if target.is_apple_silicon {
        "-apple-silicon"
    } else {
        ""
    };
    format!("{distro}-{}{suffix}", target.release)
}

/// Returns everything an entry can install on a release, whatever the computer and other options.
fn every_source(entry: &Entry, target: &Target) -> BTreeSet<Source> {
    const EXTRAS: [Extra; 5] = [
        Extra::Headers,
        Extra::VideoAcceleration,
        Extra::Lib32,
        Extra::Offload,
        Extra::Cuda,
    ];
    let levels = std::iter::once(None).chain(entry.x86_levels.iter().copied().map(Some));
    let mut found = BTreeSet::new();
    for x86_level in levels {
        let firmwares = [Firmware::Uefi, Firmware::Bios];
        let inits = [target.init, Init::Systemd];
        for (firmware, init) in firmwares
            .iter()
            .flat_map(|&one| inits.map(|init| (one, init)))
        {
            let target = Target {
                x86_level,
                firmware,
                init,
                ..target.clone()
            };
            for route in [Route::Mise, Route::Native] {
                if let Availability::Available(sources) = entry.availability_by(&target, route) {
                    found.extend(sources);
                }
            }
            // Nothing of what's unavailable is ever installed there, extras included.
            let Availability::Available(sources) = entry.availability(&target) else {
                continue;
            };
            found.extend(sources);
            found.extend(EXTRAS.iter().flat_map(|&extra| entry.extra(extra, &target)));
            let kernels = entry.prebuilt_kernels(target.distro).filter(|kernel| {
                let kernel = Catalog::get().entry(kernel);
                kernel.is_some_and(|kernel| {
                    matches!(kernel.availability(&target), Availability::Available(_))
                })
            });
            for kernel in kernels {
                found.extend(entry.prebuilt(&target, &[kernel]).into_iter().flatten());
            }
        }
    }
    found
}

/// What tuxsculpt never installs on Macs with Apple's own processor, because Asahi's installer sets
/// it up or it's for other computers.
const NEVER_WITH_ASAHI: [&str; 9] = [
    "apple.broadcom_wifi",
    "apple.t2.",
    "apple.wifi_firmware",
    "boot.",
    "graphics.gpus.",
    "hardware.guest_tools",
    "hardware.microcode",
    "kernel.",
    "package_management.third_party_repos.t2linux",
];

/// Returns what the catalog installs on a release.
fn wanted(target: &Target) -> Wanted {
    let mut wanted = Wanted::new();
    for (path, entry) in Catalog::get().entries() {
        if target.is_apple_silicon && NEVER_WITH_ASAHI.iter().any(|part| path.starts_with(part)) {
            continue;
        }
        let mut sources = every_source(entry, target);
        // The file of a pinned release, where the release is what gets installed.
        let files: Vec<_> = sources
            .iter()
            .filter_map(|source| {
                let Source::Release(homepage) = source else {
                    return None;
                };
                let (_, pinned) = Catalog::get().pinned_from(homepage)?;
                Some(Source::Release(pinned.url(pinned.file(target.distro)?)))
            })
            .collect();
        sources.extend(files);
        for source in sources {
            wanted.entry(source).or_default().insert(path);
        }
    }
    wanted
}

/// Returns what the catalog installs on any of the releases.
fn wanted_everywhere(targets: &[Target]) -> Wanted {
    let mut all = Wanted::new();
    for (source, paths) in targets.iter().flat_map(wanted) {
        all.entry(source).or_default().extend(paths);
    }
    all
}

/// Checks the packages of a distro release, in its own repos and in the ones that are added.
fn check_distro(target: &Target) -> Result<Found, String> {
    let wanted = wanted(target);
    let (listing, problems) = listing::read(target, &wanted)?;
    let mut found = compare(target, &wanted, &listing);
    found.problems.extend(problems);
    Ok(found)
}

/// Finds the wanted packages that a release's repos don't have.
fn compare(target: &Target, wanted: &Wanted, listing: &Listing) -> Found {
    let mut found = Found::default();
    let mut skipped = BTreeSet::new();
    for (source, paths) in wanted {
        let Some((repo, name)) = listing::place(target, source) else {
            if let Source::Repo { repo, .. } = source {
                skipped.insert(repo.as_str());
            }
            continue;
        };
        // Without its list, only the repo itself is reported.
        let Some(names) = listing.get(repo) else {
            continue;
        };
        found.checked += 1;
        if names.contains(name) {
            continue;
        }
        let elsewhere: Vec<_> = listing
            .iter()
            .filter(|(_, names)| names.contains(name))
            .map(|(repo, _)| repo.as_str())
            .collect();
        let advice = match (elsewhere.as_slice(), closest(name, names).as_slice()) {
            ([], []) => String::new(),
            ([], similar) => format!(" Similar names: {}.", similar.join(", ")),
            (repos, _) => format!(" It's in {}.", repos.join(", ")),
        };
        found.problems.push(format!(
            "\"{name}\" isn't in {repo}.{advice} Used by {}.",
            join(paths)
        ));
    }
    if !skipped.is_empty() {
        let skipped: Vec<_> = skipped.into_iter().collect();
        found.notes.push(format!(
            "tuxsculpt can't add these repos yet, so they weren't checked: {}.",
            skipped.join(", ")
        ));
    }
    found
}

fn join(paths: &BTreeSet<&str>) -> String {
    paths.iter().copied().collect::<Vec<_>>().join(", ")
}

/// Returns the names most similar to one that's missing, best first.
fn closest<'a>(name: &str, names: &'a BTreeSet<String>) -> Vec<&'a str> {
    let mut scored: Vec<_> = names
        .iter()
        .map(|other| (strsim::jaro_winkler(name, other), other.as_str()))
        .filter(|(similarity, _)| *similarity >= MIN_SIMILARITY)
        .collect();
    scored.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    scored.truncate(SUGGESTIONS);
    scored.into_iter().map(|(_, name)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn target(distro: DistroName, release: &str) -> Target {
        Target {
            distro,
            release: release.to_owned(),
            nvidia_branch: "580".to_owned(),
            firmware: Firmware::Uefi,
            x86_level: None,
            is_apple_silicon: false,
            init: default_init(distro),
            is_musl: distro == DistroName::Alpine,
        }
    }

    fn package(name: &str) -> Source {
        Source::Package(name.to_owned())
    }

    fn repo(repo: &str, package: &str) -> Source {
        Source::Repo {
            repo: repo.to_owned(),
            package: package.to_owned(),
        }
    }

    fn listing(repos: &[(&str, &[&str])]) -> Listing {
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        repos
            .iter()
            .map(|(repo, list)| ((*repo).to_owned(), names(list)))
            .collect()
    }

    fn wants(sources: &[Source]) -> Wanted {
        let path = BTreeSet::from(["apps.catalog.example"]);
        let sources = sources.iter().cloned();
        sources.map(|source| (source, path.clone())).collect()
    }

    #[test]
    fn macs_are_checked_for_what_they_can_install() {
        let mac = Target {
            is_apple_silicon: true,
            ..target(DistroName::Fedora, "45")
        };
        assert_eq!(part_name(&mac), "fedora-45-apple-silicon");
        assert_eq!(part_name(&target(DistroName::Fedora, "45")), "fedora-45");
        let wanted = wanted(&mac);
        assert!(wanted.contains_key(&package("asahi-audio")));
        for other in ["shim-x64", "microcode_ctl", "wine"] {
            assert!(!wanted.contains_key(&package(other)), "{other}");
        }
    }

    #[test]
    fn a_wrong_name_is_reported_with_similar_ones() {
        let debian = target(DistroName::Debian, "13");
        let listing = listing(&[("main", &["firefox-esr", "vlc", "neovim"])]);
        let wanted = wants(&[package("firefox-ers"), package("vlc")]);
        let found = compare(&debian, &wanted, &listing);
        assert_eq!(found.checked, 2);
        assert_eq!(
            found.problems,
            [
                "\"firefox-ers\" isn't in main. Similar names: firefox-esr. Used by apps.catalog.example."
            ]
        );
    }

    #[test]
    fn a_package_that_moved_says_where_it_is() {
        let debian = target(DistroName::Debian, "13");
        let listing = listing(&[("main", &["vlc"]), ("contrib", &["steam-installer"])]);
        let found = compare(&debian, &wants(&[package("steam-installer")]), &listing);
        assert!(found.problems[0].contains("It's in contrib."), "{found:?}");
    }

    #[test]
    fn repos_that_cannot_be_added_are_not_reported_missing() {
        let arch = target(DistroName::Arch, "");
        let wanted = wants(&[repo("linux-surface", "linux-surface")]);
        let found = compare(&arch, &wanted, &listing(&[("main", &["linux"])]));
        assert_eq!(found.problems, Vec::<String>::new());
        assert_eq!(found.checked, 0);
        assert!(found.notes[0].contains("linux-surface"), "{found:?}");
    }

    #[test]
    fn every_variant_of_an_entry_is_checked() {
        let sources =
            |path: &str, target: &Target| every_source(Catalog::get().entry(path).unwrap(), target);
        let debian = target(DistroName::Debian, "13");
        let grub = sources("boot.loader.grub", &debian);
        assert!(grub.contains(&package("grub-efi-amd64")), "{grub:?}");
        assert!(grub.contains(&package("grub-pc")), "BIOS: {grub:?}");
        let xanmod = sources("kernel.xanmod.default", &debian);
        for level in ["2", "3"] {
            let name = format!("linux-xanmod-x64v{level}");
            assert!(xanmod.contains(&repo("xanmod", &name)), "{xanmod:?}");
        }
        let nvidia = "graphics.gpus.driver.nvidia-proprietary";
        let on_ubuntu = sources(nvidia, &target(DistroName::Ubuntu, "26.04"));
        for name in [
            "nvidia-driver-580",
            "nvidia-prime",
            "nvidia-vaapi-driver",
            "linux-modules-nvidia-580-generic",
        ] {
            assert!(on_ubuntu.contains(&package(name)), "{name}: {on_ubuntu:?}");
        }
        let on_alpine = sources(nvidia, &target(DistroName::Alpine, "3.25"));
        assert_eq!(on_alpine, BTreeSet::new());
    }

    #[test]
    fn the_file_of_a_pinned_release_is_checked_where_it_is_used() {
        let has_file = |target: &Target| {
            let is_file = |source: &Source| matches!(source, Source::Release(url) if url.ends_with("/limine-binary.tar.gz"));
            wanted(target).keys().any(is_file)
        };
        assert!(has_file(&target(DistroName::Debian, "13")));
        assert!(!has_file(&target(DistroName::Arch, "")));
        // Another entry pins it.
        let neovim = |target: &Target| {
            let wanted = wanted(target);
            let is_file = |source: &Source| matches!(source, Source::Release(url) if url.ends_with("/nvim-linux-x86_64.tar.gz"));
            wanted
                .iter()
                .any(|(source, paths)| is_file(source) && paths.contains("apps.catalog.lazyvim"))
        };
        assert!(neovim(&target(DistroName::Debian, "13")));
        assert!(!neovim(&target(DistroName::Fedora, "45")));
    }

    #[test]
    fn modules_for_a_kernel_the_release_lacks_are_not_looked_for() {
        let nvidia = Catalog::get()
            .entry("graphics.gpus.driver.nvidia-open")
            .unwrap();
        // Only LTS releases have the HWE kernel.
        let has_hwe = |release| {
            let sources = every_source(nvidia, &target(DistroName::Ubuntu, release));
            sources.contains(&package(&format!(
                "linux-modules-nvidia-580-open-generic-hwe-{release}"
            )))
        };
        assert!(has_hwe("26.04"));
        assert!(!has_hwe("26.10"));
    }

    #[test]
    fn only_releases_that_get_updates_are_checked() {
        let names = part_names(&targets(Date::constant(2026, 12, 26)));
        for name in ["arch", "debian-12", "ubuntu-24.04", "fedora-45", "web"] {
            assert!(names.iter().any(|found| found == name), "{name}: {names:?}");
        }
        // Its last updates were in August.
        assert!(!names.contains(&"debian-11".to_owned()), "{names:?}");
    }

    #[test]
    fn a_part_that_could_not_run_is_not_reported_as_fine() {
        let mut report = String::new();
        write_part(&mut report, "arch", &Err("No network.".to_owned()));
        assert_eq!(report, "arch: couldn't be checked. No network.\n");
    }
}
