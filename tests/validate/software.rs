//! Apps, packages and themes.

use super::*;

#[test]
fn unknown_catalog_ids_suggest_a_close_one() {
    let found = check("arch", &json!({ "apps": { "catalog": ["firefx"] } }));
    assert_has(&found, Severity::Error, "unknown_id", "apps.catalog[0]");
    assert!(found[0].fix.as_deref().unwrap().contains("\"firefox\""));
    for (changes, path) in [
        (
            json!({ "fonts": { "families": ["x9"] } }),
            "fonts.families[0]",
        ),
        (
            json!({ "dev_envs": { "envs": { "rust": { "frameworks": ["laravel"] } } } }),
            "dev_envs.envs.rust.frameworks[0]",
        ),
        (
            json!({ "privacy": { "tor": "tor-apps", "tor_apps": ["x9"] } }),
            "privacy.tor_apps[0]",
        ),
        (
            json!({ "package_management": { "third_party_repos": ["x9"] } }),
            "package_management.third_party_repos[0]",
        ),
    ] {
        assert_error("arch", &changes, "unknown_id", path);
    }
}

#[test]
fn apps_must_be_available_on_the_distro() {
    let found = check("debian", &json!({ "apps": { "catalog": ["ghostty"] } }));
    assert_has(&found, Severity::Error, "unavailable", "apps.catalog[0]");
    assert!(found[0].fix.as_deref().unwrap().contains("Arch, Ubuntu"));
}

#[test]
fn languages_from_a_version_manager_work_on_every_distro() {
    // Fedora packages neither of them.
    let envs = |manager: Value| json!({ "dev_envs": { "version_manager": manager, "envs": { "bun": {}, "kotlin": {} } } });
    assert_fine("fedora", &envs(json!("mise")));
    // Each language's own tool works there too.
    assert_fine("fedora", &envs(Value::Null));
    let found = check("fedora", &envs(json!("none")));
    assert_has(&found, Severity::Error, "unavailable", "dev_envs.envs.bun");
    assert!(found[0].fix.as_deref().unwrap().contains("\"mise\""));
}

#[test]
fn a_tool_that_nothing_packages_needs_a_version_manager() {
    let kotlin = |manager: &str| json!({ "dev_envs": { "version_manager": manager, "envs": { "java": {}, "kotlin": { "tools": ["kotlin-lsp"] } } } });
    let path = "dev_envs.envs.kotlin.tools[0]";
    assert_error("arch", &kotlin("none"), "unavailable", path);
    assert_fine("arch", &kotlin("mise"));

    let zig = |manager: &str| {
        json!({
            "distro": { "name": "ubuntu", "release": "24.04" },
            "dev_envs": { "version_manager": manager, "envs": { "zig": {} } },
        })
    };
    assert_error("ubuntu", &zig("none"), "unavailable", "dev_envs.envs.zig");
    assert_fine("ubuntu", &zig("native"));
}

#[test]
fn versions_of_languages_are_checked() {
    let env = |manager: &str, name: &str, env: Value| json!({ "dev_envs": { "version_manager": manager, "envs": { name: env } } });
    for version in ["21; reboot", "--help", "1 2", ""] {
        let changes = env("mise", "go", json!({ "version": version }));
        let path = "dev_envs.envs.go.version";
        assert_error("arch", &changes, "invalid_version", path);
    }
    assert_fine("arch", &env("mise", "node", json!({ "version": "lts" })));
    let java = env("mise", "java", json!({ "version": "lts" }));
    assert_error(
        "arch",
        &java,
        "invalid_version",
        "dev_envs.envs.java.version",
    );
    let both = env(
        "native",
        "rust",
        json!({ "version": "1.90", "toolchain": "stable" }),
    );
    assert_error("arch", &both, "conflict", "dev_envs.envs.rust.toolchain");
    // The distro decides.
    let ruby = env("none", "ruby", json!({ "version": "3.4" }));
    assert_warning(
        "arch",
        &ruby,
        "version_not_used",
        "dev_envs.envs.ruby.version",
    );
    let node = env("mise", "node", json!({ "version": "22" }));
    assert_warning(
        "alpine",
        &node,
        "version_not_used",
        "dev_envs.envs.node.version",
    );
}

#[test]
fn java_comes_from_1_manager() {
    let envs = |kotlin: &str| json!({ "dev_envs": { "envs": { "java": { "manager": "mise" }, "kotlin": { "manager": kotlin } } } });
    assert_error(
        "fedora",
        &envs("native"),
        "conflict",
        "dev_envs.envs.kotlin.manager",
    );
    assert_fine("fedora", &envs("mise"));
}

#[test]
fn tools_for_users_need_one() {
    let changes = json!({ "users": null, "apps": { "catalog": ["claude-code"] } });
    assert_warning("arch", &changes, "needs_user", "apps.catalog[0]");
}

#[test]
fn a_missing_language_server_is_pointed_out() {
    let changes = json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "kotlin": { "manager": "mise" } } } });
    assert_fine("arch", &changes);
    let on_alpine = json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "kotlin": {} } } });
    assert_warning(
        "alpine",
        &on_alpine,
        "no_language_server",
        "dev_envs.language_servers",
    );
}

#[test]
fn a_language_server_that_a_release_does_not_have_is_left_out() {
    let changes = json!({
        "distro": { "name": "alpine", "release": "3.22" },
        "dev_envs": { "version_manager": "none", "language_servers": true, "envs": { "dotnet": {} } },
    });
    let path = "dev_envs.language_servers";
    assert_warning("alpine", &changes, "no_language_server", path);
    let found = check("alpine", &changes);
    assert!(found.iter().all(|problem| problem.code != "unavailable"));
}

#[test]
fn a_language_server_has_to_fit_the_version() {
    let java = |env: Value| json!({ "dev_envs": { "version_manager": "mise", "language_servers": true, "envs": { "java": env } } });
    let path = "dev_envs.envs.java.version";
    let chosen = java(json!({ "version": "17", "tools": ["jdtls"] }));
    assert_error("arch", &chosen, "conflict", path);
    // Without choosing it, it's left out.
    let added = java(json!({ "version": "17" }));
    let field = "dev_envs.language_servers";
    assert_warning("arch", &added, "no_language_server", field);
    assert_fine("arch", &java(json!({ "version": "21" })));
}

#[test]
fn signing_with_ssh_needs_a_key() {
    let git = |key: Value| json!({ "apps": { "git": { "user": "me", "signing": "ssh", "ssh_key": key } } });
    assert_error(
        "arch",
        &git(Value::Null),
        "missing_field",
        "apps.git.ssh_key",
    );
    assert_fine("arch", &git(json!("existing")));
}

#[test]
fn passes_on_warnings_from_the_catalog() {
    assert_warning(
        "arch",
        &json!({ "apps": { "catalog": ["lunarvim"] } }),
        "note",
        "apps.catalog[0]",
    );
}

#[test]
fn community_repos_must_be_allowed() {
    let kernel = |repos: Value| {
        json!({
            "kernel": { "source": "cachyos" },
            "package_management": { "third_party_repos": repos },
        })
    };
    assert_error(
        "arch",
        &kernel(json!([])),
        "repo_not_allowed",
        "kernel.source",
    );
    assert_fine("arch", &kernel(json!(["cachyos"])));
    // Repos from the app's own vendor don't need it.
    assert_fine("fedora", &json!({ "apps": { "catalog": ["vscode"] } }));
}

#[test]
fn only_one_neovim_distribution_fits() {
    assert_error(
        "arch",
        &json!({ "apps": { "catalog": ["lazyvim", "nvchad"] } }),
        "conflict",
        "apps.catalog[1]",
    );
    assert_error(
        "arch",
        &json!({
            "apps": { "catalog": ["lazyvim"] },
            "dotfiles": { "repo": "https://example.com/d", "user": "me", "packages": ["nvim"] },
        }),
        "conflict",
        "apps.catalog[0]",
    );
}

#[test]
fn finding_the_dotfiles_layout_needs_a_distro_that_packages_chezmoi() {
    let dotfiles = |method: Value| json!({ "dotfiles": { "repo": "https://example.com/d", "user": "me", "method": method } });
    for distro in ["debian", "ubuntu"] {
        // "auto" is the default.
        assert_error(
            distro,
            &dotfiles(Value::Null),
            "unavailable",
            "dotfiles.method",
        );
        assert_error(
            distro,
            &dotfiles(json!("auto")),
            "unavailable",
            "dotfiles.method",
        );
        for method in ["chezmoi", "stow", "yadm", "bare", "copy", "script"] {
            assert_fine(distro, &dotfiles(json!(method)));
        }
    }
    for distro in ["arch", "fedora"] {
        assert_fine(distro, &dotfiles(json!("auto")));
    }
}

#[test]
fn custom_packages_need_a_manager_the_distro_has() {
    let custom = |manager: &str| json!({ "apps": { "custom": { manager: ["htop"] } } });
    assert_error(
        "debian",
        &custom("pacman"),
        "wrong_package_manager",
        "apps.custom.pacman",
    );
    assert_fine("debian", &custom("apt"));
    assert_fine("debian", &custom("flatpak"));
}

#[test]
fn snap_needs_a_distro_that_packages_it() {
    assert_error(
        "alpine",
        &json!({ "package_management": { "snap": true } }),
        "unavailable",
        "package_management.snap",
    );
}

#[test]
fn the_aur_helper_only_works_on_arch() {
    assert_error(
        "fedora",
        &json!({ "package_management": { "aur_helper": "paru" } }),
        "unavailable",
        "package_management.aur_helper",
    );
}

#[test]
fn a_theme_says_which_desktops_keep_their_own_look() {
    let with = |desktop: &str| json!({ "desktop": { "environments": [desktop] }, "themes": { "theme": "nord" } });
    assert_warning(
        "arch",
        &with("cosmic"),
        "theme_only_for_apps",
        "themes.theme",
    );
    assert_fine("arch", &with("kde"));
}

#[test]
fn web_apps_need_a_browser() {
    let apps = |apps: &[&str]| json!({ "apps": { "catalog": apps } });
    assert_warning(
        "arch",
        &apps(&["netflix"]),
        "needs_browser",
        "apps.catalog[0]",
    );
    assert_fine("arch", &apps(&["netflix", "firefox"]));
    // It's an app of its own there.
    assert_fine("debian", &apps(&["chatgpt"]));
}

#[test]
fn kind_needs_something_that_runs_containers() {
    let apps = |apps: &[&str]| json!({ "apps": { "catalog": apps } });
    assert_warning(
        "arch",
        &apps(&["kind"]),
        "needs_container_engine",
        "apps.catalog[0]",
    );
    assert_fine("arch", &apps(&["kind", "podman"]));
    assert_fine("arch", &apps(&["kubectl", "helm", "k9s"]));
}

#[test]
fn steam_as_an_app_asks_for_the_same_as_in_gaming() {
    let steam = json!({ "apps": { "catalog": ["steam"] } });
    assert_fine("arch", &steam);
    assert_error("fedora", &steam, "repo_not_allowed", "apps.catalog[0]");
}

#[test]
fn the_font_for_terminals_is_monospaced() {
    let font = |id: &str| json!({ "fonts": { "monospace": id } });
    assert_fine("debian", &font("fira-code"));
    assert_error("debian", &font("noto"), "not_monospaced", "fonts.monospace");
    assert_error("debian", &font("fira-cod"), "unknown_id", "fonts.monospace");
    let found = check("debian", &font("xyzzy"));
    let unknown = found.iter().find(|problem| problem.code == "unknown_id");
    let fix = unknown.unwrap().fix.as_deref().unwrap();
    assert!(fix.contains("fira-code") && !fix.contains("noto"), "{fix}");
    assert_error(
        "alpine",
        &font("fira-code"),
        "unavailable",
        "fonts.monospace",
    );
}

#[test]
fn neovim_setups_are_refused_where_neovim_is_too_old() {
    let setup = |release: &str, app: &str| json!({ "distro": { "release": release }, "apps": { "catalog": [app] } });
    for (release, app) in [
        ("3.22", "lazyvim"),
        ("3.22", "astronvim"),
        ("3.23", "astronvim"),
    ] {
        assert_error(
            "alpine",
            &setup(release, app),
            "unavailable",
            "apps.catalog[0]",
        );
    }
    for (release, app) in [
        ("3.22", "nvchad"),
        ("3.23", "lazyvim"),
        ("3.24", "astronvim"),
    ] {
        let found = check("alpine", &setup(release, app));
        let is_refused = found.iter().any(|problem| problem.code == "unavailable");
        assert!(!is_refused, "{app} on {release}: {found:#?}");
    }
}
