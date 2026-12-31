//! The catalog covers every option, and resolves packages for each distro.

use std::collections::BTreeSet;

use tuxsculpt::{
    catalog::{Availability, Catalog, ExplainError, Extra, Source, Target, explain, option_paths},
    config::system::{DistroName, Firmware, Init},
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
        x86_level: None,
        is_apple_silicon: false,
        init: if distro == DistroName::Alpine {
            Init::Openrc
        } else {
            Init::Systemd
        },
        is_musl: distro == DistroName::Alpine,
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
fn every_repo_used_on_debian_ubuntu_and_fedora_can_be_added() {
    // Added by their own code, or with a feature that's refused anyway (Surface).
    const ADDED_OTHERWISE: [&str; 8] = [
        "flathub",
        "i386",
        "debian-contrib",
        "debian-non-free",
        "debian-non-free-firmware",
        "debian-backports",
        "rpmfusion",
        "linux-surface",
    ];
    let catalog = Catalog::get();
    for distro in [DistroName::Debian, DistroName::Ubuntu, DistroName::Fedora] {
        for (path, entry) in catalog.entries() {
            let Availability::Available(mut sources) = entry.availability(&target(distro)) else {
                continue;
            };
            sources.extend(entry.extra(Extra::Headers, &target(distro)));
            for source in sources {
                let Source::Repo { repo, .. } = source else {
                    continue;
                };
                let can_be_added = catalog.repo(&repo).unwrap().has_sources(distro);
                assert!(
                    can_be_added || ADDED_OTHERWISE.contains(&repo.as_str()),
                    "{path} on {distro}: {repo}"
                );
            }
        }
    }
}

#[test]
fn repo_sources_are_complete_and_their_keys_pinned() {
    let catalog = Catalog::get();
    for (id, repo) in catalog.repos() {
        for distro in DistroName::ALL {
            let sources = repo.sources(&target(distro));
            for source in &sources {
                assert!(source.url.starts_with("https://"), "{id}: {}", source.url);
                if distro.uses_apt() {
                    let suite = source.suite.as_deref().unwrap_or_default();
                    assert!(!suite.is_empty() && !suite.contains('{'), "{id}: {suite}");
                    assert!(!source.url.contains('{'), "{id}: {}", source.url);
                    // Only a repo without suites, whose path ends with "/", has no components.
                    let is_flat = suite.ends_with('/');
                    assert_eq!(source.components.is_empty(), is_flat, "{id}");
                } else {
                    assert!(
                        source.suite.is_none() && source.components.is_empty(),
                        "{id}"
                    );
                }
                if let Some(key) = &source.key {
                    assert!(key.starts_with("https://"), "{id}: {key}");
                    assert!(!repo.keys.is_empty(), "{id} has no pinned key");
                }
            }
        }
        for key in &repo.keys {
            let is_fingerprint = key.len() == 40
                && key
                    .chars()
                    .all(|char| char.is_ascii_digit() || ('A'..='F').contains(&char));
            assert!(is_fingerprint, "{id}: {key}");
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
            // It's what compiles a kernel, which then comes with its own headers.
            .filter(|(path, _)| *path != "kernel.build.source")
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

#[test]
fn a_release_can_have_its_own_packages() {
    let rocm = Catalog::get().entry("graphics.compute.rocm").unwrap();
    let on = |release: &str| {
        let target = Target {
            release: release.to_owned(),
            ..target(DistroName::Ubuntu)
        };
        match rocm.availability(&target) {
            Availability::Available(sources) => sources,
            Availability::Unavailable(reason) => panic!("unavailable on {release}: {reason:?}"),
        }
    };
    assert_eq!(on("24.04"), [Source::Package("libamdhip64-5".to_owned())]);
    assert!(on("26.04").contains(&Source::Package("rocm-opencl-icd".to_owned())));
}

#[test]
fn a_release_can_lack_what_its_distro_has() {
    let on = |path: &str, distro: DistroName, release: &str| {
        let target = Target {
            release: release.to_owned(),
            ..target(distro)
        };
        Catalog::get().entry(path).unwrap().availability(&target)
    };
    for path in [
        "desktop.display_manager.greetd",
        "shell.profile.modern-zsh",
        "shell.profile.fish-friendly",
    ] {
        for (distro, old, new) in [
            (DistroName::Debian, "12", "13"),
            (DistroName::Ubuntu, "24.04", "26.04"),
        ] {
            let refused = on(path, distro, old);
            assert!(
                matches!(refused, Availability::Unavailable(Some(_))),
                "{path} on {distro} {old}: {refused:?}"
            );
            let offered = on(path, distro, new);
            assert!(
                matches!(offered, Availability::Available(_)),
                "{path} on {distro} {new}"
            );
        }
    }
}

#[test]
fn window_managers_bring_what_their_configs_start() {
    for distro in [DistroName::Debian, DistroName::Ubuntu, DistroName::Fedora] {
        let sway = sources("desktop.environments.sway", distro);
        for program in ["foot", "swaybg", "mate-polkit"] {
            assert!(
                sway.contains(&Source::Package(program.to_owned())),
                "{program} on {distro}"
            );
        }
    }
    let river = sources("desktop.environments.river", DistroName::Fedora);
    assert!(river.contains(&Source::Package("river-classic".to_owned())));
}

/// A key such as `ubuntu@24.04` that names no release would never be used. This finds typos.
#[test]
fn every_release_key_names_a_known_release() {
    fn release_keys(value: &toml::Value, path: &str, found: &mut Vec<String>) {
        let toml::Value::Table(table) = value else {
            return;
        };
        for (key, value) in table {
            if let Some((distro, release)) = key.split_once('@') {
                let distro: DistroName = serde_json::from_value(serde_json::json!(distro)).unwrap();
                let is_known = Catalog::get()
                    .releases(distro)
                    .is_some_and(|releases| releases.ends.contains_key(release));
                if !is_known {
                    found.push(format!("{path}.{key}"));
                }
            }
            release_keys(value, &format!("{path}.{key}"), found);
        }
    }
    let mut unknown = Vec::new();
    for file in [
        include_str!("../catalog/system.toml"),
        include_str!("../catalog/desktop.toml"),
        include_str!("../catalog/hardware.toml"),
        include_str!("../catalog/apps.toml"),
        include_str!("../catalog/dev.toml"),
    ] {
        release_keys(&toml::from_str(file).unwrap(), "", &mut unknown);
    }
    assert!(unknown.is_empty(), "unknown releases: {unknown:#?}");
}

#[test]
fn xanmod_installs_the_fastest_build_this_processor_runs() {
    let xanmod = Catalog::get().entry("kernel.xanmod.default").unwrap();
    let on = |distro: DistroName, release: &str, x86_level: Option<u8>| {
        let target = Target {
            release: release.to_owned(),
            x86_level,
            ..target(distro)
        };
        xanmod.availability(&target)
    };
    let repo = |package: &str| {
        Availability::Available(vec![Source::Repo {
            repo: "xanmod".to_owned(),
            package: package.to_owned(),
        }])
    };
    for distro in [DistroName::Debian, DistroName::Ubuntu] {
        let release = Catalog::get().releases(distro).unwrap().default.clone();
        assert_eq!(on(distro, &release, Some(4)), repo("linux-xanmod-x64v3"));
        assert_eq!(on(distro, &release, Some(3)), repo("linux-xanmod-x64v3"));
        assert_eq!(on(distro, &release, Some(2)), repo("linux-xanmod-x64v2"));
        // A disk image, or a plan without the computer's hardware.
        assert_eq!(on(distro, &release, None), repo("linux-xanmod-x64v2"));
        assert!(matches!(
            on(distro, &release, Some(1)),
            Availability::Unavailable(Some(_))
        ));
    }
    assert_eq!(
        on(DistroName::Debian, "12", Some(2)),
        repo("linux-xanmod-lts-x64v2")
    );
}

#[test]
fn headers_follow_the_processor_too() {
    let xanmod = Catalog::get().entry("kernel.xanmod.default").unwrap();
    let target = Target {
        x86_level: Some(2),
        ..target(DistroName::Debian)
    };
    assert_eq!(
        xanmod.extra(Extra::Headers, &target),
        [Source::Repo {
            repo: "xanmod".to_owned(),
            package: "linux-xanmod-x64v2".to_owned(),
        }]
    );
}

#[test]
fn every_x86_level_in_a_package_name_is_filled_in() {
    for (path, entry) in Catalog::get().entries() {
        assert!(
            entry.x86_levels.is_sorted() && !entry.x86_levels.contains(&0),
            "{path}: x86_levels must be from 1 to 4, lowest first"
        );
        for distro in DistroName::ALL {
            for x86_level in [None, Some(1), Some(2), Some(3), Some(4)] {
                let target = Target {
                    x86_level,
                    ..target(distro)
                };
                let Availability::Available(sources) = entry.availability(&target) else {
                    continue;
                };
                let extras = [Extra::Headers, Extra::VideoAcceleration, Extra::Lib32];
                let extras = extras
                    .into_iter()
                    .flat_map(|extra| entry.extra(extra, &target));
                for source in sources.into_iter().chain(extras) {
                    assert!(
                        !format!("{source:?}").contains("{x86_level}"),
                        "{path} on {distro}: {source:?} needs x86_levels"
                    );
                }
            }
        }
    }
}

#[test]
fn a_service_that_alpine_does_not_have_is_not_turned_on() {
    let entry = Catalog::get()
        .entry("hardware.power.power-profiles-daemon")
        .unwrap();
    // D-Bus starts it there, and turning on a missing service would stop the install.
    let services = |distro, init| entry.services(distro, init);
    assert_eq!(services(DistroName::Alpine, Init::Openrc), ["dbus"]);
    assert_eq!(
        services(DistroName::Arch, Init::Systemd),
        ["power-profiles-daemon"]
    );
}

#[test]
fn network_manager_can_connect_to_wi_fi() {
    for distro in [DistroName::Debian, DistroName::Ubuntu] {
        // Its package only recommends it, and recommended packages aren't installed.
        assert_installs("network.manager.networkmanager", distro, "wpasupplicant");
    }
}

#[track_caller]
fn assert_installs(key: &str, distro: DistroName, package: &str) {
    let entry = Catalog::get().entry(key).unwrap();
    let Availability::Available(sources) = entry.availability(&target(distro)) else {
        panic!("{distro} has {key}");
    };
    assert!(
        sources.contains(&Source::Package(package.to_owned())),
        "{key} on {distro}: {sources:?}"
    );
}

#[test]
fn every_distro_s_kernel_options_can_be_compiled() {
    for distro in DistroName::ALL {
        let packages = match distro {
            DistroName::Gentoo => ["sys-apps/gawk", "app-arch/zstd"],
            _ => ["gawk", "zstd"],
        };
        for package in packages {
            assert_installs("kernel.build.source", distro, package);
        }
    }
}

#[test]
fn alpine_can_compile_the_plugins_that_its_kernel_uses() {
    for package in ["gmp-dev", "mpc1-dev", "mpfr-dev"] {
        assert_installs("kernel.build.source", DistroName::Alpine, package);
    }
}

#[test]
fn neovim_setups_can_compile_their_parsers() {
    for setup in ["lazyvim", "nvchad", "astronvim", "lunarvim"] {
        let key = format!("apps.catalog.{setup}");
        // Their gcc comes without the C library's headers.
        assert_installs(&key, DistroName::Debian, "libc6-dev");
        assert_installs(&key, DistroName::Ubuntu, "libc6-dev");
        assert_installs(&key, DistroName::Alpine, "musl-dev");
    }
}

#[test]
fn alpine_s_desktops_have_icons_and_a_file_manager() {
    // Alpine's own packages for these desktops leave them out.
    assert_installs(
        "desktop.environments.lxqt",
        DistroName::Alpine,
        "breeze-icons",
    );
    assert_installs("desktop.environments.kde", DistroName::Alpine, "dolphin");
}

/// Its packages only recommend an X server there, and recommended packages aren't installed.
#[test]
fn lightdm_has_an_x_server_for_its_sign_in_screen() {
    for distro in [DistroName::Debian, DistroName::Ubuntu] {
        assert_installs("desktop.display_manager.lightdm", distro, "xserver-xorg");
    }
}

#[test]
fn alpine_has_bash_for_the_scripts_in_dotfiles() {
    for method in ["auto", "chezmoi", "script"] {
        let key = format!("dotfiles.method.{method}");
        assert_installs(&key, DistroName::Alpine, "bash");
    }
}

#[test]
fn debian_s_init_scripts_have_their_own_names() {
    let services = |key: &str, init| {
        let entry = Catalog::get().entry(key).unwrap();
        entry.services(DistroName::Debian, init).to_vec()
    };
    let network = "network.manager.networkmanager";
    assert_eq!(services(network, Init::Systemd), ["NetworkManager"]);
    for init in [Init::Openrc, Init::Runit] {
        assert_eq!(services(network, init), ["network-manager"]);
        // These have no init script. D-Bus starts them.
        for key in [
            "hardware.power.power-profiles-daemon",
            "hardware.mobile_broadband",
        ] {
            assert_eq!(services(key, init), ["dbus"], "{key}");
        }
        // The names that are the same aren't repeated.
        assert_eq!(services("security.ssh.enable", init), ["ssh"]);
    }
}

/// A typo would silently recommend nothing.
#[test]
fn every_recommendation_is_an_option() {
    let kernels: BTreeSet<_> = Catalog::get()
        .entries()
        .filter_map(|(path, _)| path.strip_prefix("kernel.")?.split('.').next())
        .collect();
    for path in Catalog::get().recommended() {
        // The sources are the groups of kernels, and not options of their own.
        let is_known = match path.strip_prefix("kernel.source.") {
            Some(source) => kernels.contains(source),
            None => option_paths().any(|option| option == path),
        };
        assert!(is_known, "{path}");
    }
}

#[test]
fn explains_which_values_are_recommended() {
    let filesystem = explain("disk.filesystem").unwrap();
    let recommended: Vec<_> = filesystem
        .values
        .iter()
        .filter(|value| value.recommended)
        .map(|value| value.value.as_str())
        .collect();
    assert_eq!(recommended, ["ext4"]);
    assert!(explain("disk.filesystem.ext4").unwrap().recommended);
    assert!(!explain("disk.filesystem.zfs").unwrap().recommended);
    assert!(explain("apps.catalog.firefox").unwrap().recommended);
}

#[test]
fn a_language_is_offered_where_its_own_tool_works() {
    let bun = Catalog::get().entry("dev_envs.envs.bun").unwrap();
    assert!(bun.is_offered_on(DistroName::Fedora));
    assert!(!bun.distros().contains(&DistroName::Fedora));
    let lsp = Catalog::get().entry("dev_envs.envs.kotlin.tools.kotlin-lsp");
    assert!(!lsp.unwrap().is_offered_on(DistroName::Alpine));
}

#[test]
fn a_pinned_release_can_be_checked() {
    let catalog = Catalog::get();
    let pinned: Vec<_> = catalog
        .entries()
        .filter_map(|(path, _)| Some((path, catalog.pinned(path)?)))
        .collect();
    assert!(!pinned.is_empty());
    for (path, release) in pinned {
        let is_hash = |character: char| matches!(character, '0'..='9' | 'a'..='f');
        let files: Vec<_> = DistroName::ALL
            .into_iter()
            .filter_map(|distro| release.file(distro))
            .collect();
        assert!(!files.is_empty(), "{path}");
        for file in files {
            assert!(
                file.sha256.len() == 64 && file.sha256.chars().all(is_hash),
                "{path}: {}",
                file.sha256
            );
            assert!(release.url(file).starts_with("https://"), "{path}");
        }
    }
}

#[test]
fn an_entry_for_some_releases_lists_their_distro() {
    let distros = Catalog::get()
        .entry("themes.theme.mint-y")
        .unwrap()
        .distros();
    for distro in [DistroName::Debian, DistroName::Ubuntu] {
        assert!(distros.contains(&distro), "{distros:?}");
    }
}

/// Their menu entries show it, and a line break would add another setting to them.
#[test]
fn web_apps_have_a_name_and_a_secure_address() {
    let mut count = 0;
    for (path, entry) in Catalog::get().entries() {
        for distro in DistroName::ALL {
            let Availability::Available(sources) = entry.availability(&target(distro)) else {
                continue;
            };
            for source in sources {
                let Source::Web(url) = source else { continue };
                count += 1;
                assert!(url.starts_with("https://") && !url.contains('"'), "{path}");
                for text in [&entry.name, &entry.summary] {
                    let text = text.as_deref().unwrap_or_default();
                    assert!(!text.is_empty() && !text.contains(['\n', '\\']), "{path}");
                }
            }
        }
    }
    assert!(count > 0);
}

#[test]
fn ollama_only_starts_with_systemd_on_debian() {
    let ollama = Catalog::get().entry("apps.catalog.ollama").unwrap();
    let services = |init| ollama.services(DistroName::Debian, init);
    assert_eq!(services(Init::Systemd), ["ollama"]);
    assert_eq!(services(Init::Openrc), [""; 0]);
}

#[test]
fn only_monospaced_fonts_are_offered_for_terminals() {
    let values = explain("fonts.monospace").unwrap().values;
    let offers = |id: &str| values.iter().any(|value| value.value == id);
    assert!(offers("fira-code") && offers("fira-code-nerd"));
    assert!(!offers("noto") && !offers("nerd-symbols"));
}
