//! The catalog covers every option, and resolves packages for each distro.

use std::collections::BTreeSet;

use tuxsculpt::{
    catalog::{Availability, Catalog, ExplainError, Extra, Source, Target, explain, option_paths},
    config::system::{DistroName, Firmware},
};

fn target(distro: DistroName) -> Target {
    let release = Catalog::get()
        .releases(distro)
        .map_or("", |releases| &releases.default);
    Target {
        distro,
        release: release.to_owned(),
        nvidia_branch: "580".to_owned(),
        firmware: Firmware::Uefi,
    }
}

fn sources(path: &str, distro: DistroName) -> Vec<Source> {
    match Catalog::get()
        .entry(path)
        .unwrap()
        .availability(&target(distro))
    {
        Availability::Available(sources) => sources,
        Availability::Unavailable(reason) => panic!("{path} is unavailable: {reason:?}"),
    }
}

#[test]
fn every_option_has_a_summary() {
    let missing: Vec<_> = option_paths()
        .filter(|path| explain(path).unwrap().summary.is_empty())
        .collect();
    assert!(missing.is_empty(), "no summary: {missing:#?}");
}

#[test]
fn options_include_fields_values_and_catalog_ids() {
    let paths: BTreeSet<_> = option_paths().collect();
    for path in [
        "disk",
        "disk.filesystem",
        "disk.filesystem.btrfs",
        "graphics.gpus.driver.nouveau",
        "dev_envs.envs.node",
        "dev_envs.envs.node.package_managers.pnpm",
        "apps.catalog.firefox",
        "kernel.official.lts",
    ] {
        assert!(paths.contains(path), "{path} is missing");
    }
}

/// Without a summary of its own, an entry must match a config field or value. This finds typos.
#[test]
fn every_entry_belongs_to_an_option() {
    for (path, entry) in Catalog::get().entries() {
        assert!(
            entry.summary.is_some() || explain(path).is_ok_and(|text| !text.summary.is_empty()),
            "{path} matches no option"
        );
    }
}

#[test]
fn every_requirement_and_repo_exists() {
    let catalog = Catalog::get();
    for (path, entry) in catalog.entries() {
        for required in &entry.requires {
            assert!(catalog.entry(required).is_some(), "{path}: {required}");
        }
        for distro in DistroName::ALL {
            let Availability::Available(sources) = entry.availability(&target(distro)) else {
                continue;
            };
            for source in sources {
                if let Source::Repo { repo, .. } = source {
                    assert!(catalog.repo(&repo).is_some(), "{path}: {repo}");
                }
            }
        }
    }
}

#[test]
fn package_names_depend_on_the_distro() {
    let git_delta = |distro| sources("apps.catalog.delta", distro);
    assert_eq!(
        git_delta(DistroName::Arch),
        [Source::Package("git-delta".to_owned())]
    );
    assert_eq!(
        git_delta(DistroName::Alpine),
        [Source::Package("delta".to_owned())]
    );
}

#[test]
fn package_names_can_contain_the_release() {
    assert_eq!(
        sources("kernel.official.hwe", DistroName::Ubuntu),
        [Source::Package("linux-generic-hwe-26.04".to_owned())]
    );
}

#[test]
fn sources_other_than_the_distro_are_recognized() {
    assert_eq!(
        sources("apps.catalog.vscode", DistroName::Fedora),
        [Source::Repo {
            repo: "vscode".to_owned(),
            package: "code".to_owned()
        }]
    );
    assert_eq!(
        sources("apps.catalog.vscode", DistroName::Arch),
        [Source::Aur("visual-studio-code-bin".to_owned())]
    );
    assert_eq!(
        sources("apps.catalog.vscode", DistroName::Alpine),
        [Source::Flatpak("com.visualstudio.code".to_owned())]
    );
}

#[test]
fn unavailable_options_say_why() {
    let entry = Catalog::get().entry("apps.catalog.docker-desktop").unwrap();
    let Availability::Unavailable(reason) = entry.availability(&target(DistroName::Alpine)) else {
        panic!("docker-desktop is available on Alpine");
    };
    assert!(reason.unwrap().contains("doesn't support Alpine"));
}

#[test]
fn explains_an_option_by_its_full_path() {
    let text = explain("audio.pro_audio").unwrap();
    assert_eq!(text.path, "audio.pro_audio");
    assert_eq!(text.summary, "Low-latency sound for music production.");
    assert!(text.pick_if.unwrap().contains("produce music"));
}

#[test]
fn explains_a_field_with_its_values() {
    let text = explain("disk.swap.type").unwrap();
    let values: Vec<_> = text
        .values
        .iter()
        .map(|value| value.value.as_str())
        .collect();
    assert_eq!(values, ["none", "partition", "file", "zram"]);
}

#[test]
fn explains_an_app_by_its_short_name() {
    assert_eq!(explain("firefox").unwrap().path, "apps.catalog.firefox");
}

#[test]
fn short_names_with_several_matches_list_them() {
    let Err(ExplainError::Ambiguous(paths)) = explain("nushell") else {
        panic!("nushell has 1 match");
    };
    assert!(paths.contains(&"shell.profile.nushell".to_owned()));
}

#[test]
fn unknown_options_suggest_a_close_match() {
    let Err(ExplainError::Unknown(suggestion)) = explain("apps.catalog.firefix") else {
        panic!("firefix exists");
    };
    assert_eq!(suggestion.as_deref(), Some("apps.catalog.firefox"));
}

#[test]
fn explains_what_cannot_change_after_install() {
    for fixed in [
        "disk.filesystem",
        "encryption.luks",
        "init",
        "init.openrc",
        "distro.name",
    ] {
        assert!(explain(fixed).unwrap().fixed_after_install, "{fixed}");
    }
    for changeable in ["distro.release", "boot.loader", "apps.catalog.firefox"] {
        assert!(
            !explain(changeable).unwrap().fixed_after_install,
            "{changeable}"
        );
    }
}

#[test]
fn kernels_have_headers_where_drivers_are_compiled() {
    let catalog = Catalog::get();
    let compiles = |distro| {
        catalog
            .entries()
            .any(|(_, entry)| entry.builds_modules.contains(&distro))
    };
    for distro in DistroName::ALL
        .into_iter()
        .filter(|&distro| compiles(distro))
    {
        for (path, entry) in catalog
            .entries()
            .filter(|(path, _)| path.starts_with("kernel."))
        {
            if entry.distros().contains(&distro) {
                assert!(
                    !entry.extra(Extra::Headers, &target(distro)).is_empty(),
                    "{path} on {distro}"
                );
            }
        }
    }
}

#[test]
fn ready_made_modules_are_for_kernels_in_the_catalog() {
    let catalog = Catalog::get();
    for (path, entry) in catalog.entries() {
        for distro in DistroName::ALL {
            for kernel in entry.prebuilt_kernels(distro) {
                let known = catalog
                    .entry(kernel)
                    .map(|entry| entry.distros().contains(&distro));
                assert_eq!(known, Some(true), "{path}: {kernel} on {distro}");
            }
        }
    }
}
