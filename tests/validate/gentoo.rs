//! Gentoo.

use super::*;

/// Returns the problems of a Gentoo config whose licenses are accepted.
fn gentoo_problems(changes: &Value) -> Vec<(String, Option<String>)> {
    let mut changes = changes.clone();
    changes["gentoo"]["accept_licenses"] = json!(["@BINARY-REDISTRIBUTABLE"]);
    let found = check("gentoo", &changes);
    let problems = found.into_iter();
    problems
        .map(|problem| (problem.code.to_owned(), problem.path))
        .collect()
}

#[test]
fn gentoo_lets_you_choose_its_main_parts() {
    for changes in [
        json!({}),
        json!({ "init": "openrc" }),
        json!({ "init": "systemd" }),
        json!({ "system_libs": { "libc": "glibc" } }),
        json!({ "gentoo": { "packages": "prebuilt", "hardened": false } }),
    ] {
        assert_eq!(gentoo_problems(&changes), [], "{changes}");
    }
}

#[test]
fn gentoo_only_has_openrc_and_systemd() {
    for init in ["runit", "s6", "dinit"] {
        let found = check("gentoo", &json!({ "init": init }));
        assert_has(&found, Severity::Error, "unavailable", "init");
        let problem = found.iter().find(|problem| problem.code == "unavailable");
        let message = &problem.unwrap().message;
        assert!(message.contains("service files"), "{message}");
    }
}

#[test]
fn gentoo_s_options_are_only_for_gentoo() {
    let changes = json!({ "gentoo": { "hardened": true } });
    assert_error("arch", &changes, "only_on_gentoo", "gentoo");
}

#[test]
fn features_that_need_systemd_are_refused_with_openrc_on_gentoo() {
    for (changes, path) in [
        (
            json!({ "boot": { "loader": "systemd-boot" } }),
            "boot.loader",
        ),
        (
            json!({ "network": { "manager": "systemd-networkd" } }),
            "network.manager",
        ),
        (
            json!({ "encryption": { "luks": true, "unlock": ["tpm2"] } }),
            "encryption.unlock",
        ),
    ] {
        assert_error("gentoo", &changes, "needs_systemd", path);
    }
}

#[test]
fn programs_for_glibc_are_refused_with_musl() {
    let with_musl = |mut changes: Value| {
        changes["system_libs"] = json!({ "libc": "musl" });
        changes
    };
    let chrome = json!({ "apps": { "catalog": ["chrome"] } });
    assert_error(
        "gentoo",
        &with_musl(chrome),
        "needs_glibc",
        "apps.catalog[0]",
    );
    let nvidia = with_musl(json!({ "graphics": { "policy": "proprietary" } }));
    let found = check_on("gentoo", &nvidia, Some(&computer(&["10de:2684"])));
    assert!(
        found.iter().any(|problem| problem.code == "needs_glibc"),
        "{found:#?}"
    );
}

#[test]
fn compiling_on_gentoo_is_announced() {
    for (changes, path) in [
        (
            json!({ "gentoo": { "packages": "compile" } }),
            "gentoo.packages",
        ),
        (json!({ "gentoo": { "hardened": true } }), "gentoo.hardened"),
        (json!({ "gentoo": { "use": ["-X"] } }), "gentoo.use"),
        (
            json!({ "system_libs": { "libc": "musl" } }),
            "system_libs.libc",
        ),
    ] {
        assert_warning("gentoo", &changes, "compiles_packages", path);
    }
}

#[test]
fn compiler_options_do_not_change_ready_made_packages() {
    let mut changes = json!({ "gentoo": { "cflags": "-O2 -march=native" } });
    assert_warning("gentoo", &changes, "cflags_not_for_all", "gentoo.cflags");
    changes["gentoo"]["packages"] = json!("compile");
    let found = gentoo_problems(&changes);
    assert!(found.iter().all(|(code, _)| code != "cflags_not_for_all"));
}

#[test]
fn packages_that_gentoo_still_tests_have_to_be_allowed() {
    let limine = json!({ "boot": { "loader": "limine" } });
    assert_error("gentoo", &limine, "needs_testing_version", "boot.loader");
    for gentoo in [
        json!({ "testing_packages": ["sys-boot/limine"] }),
        json!({ "testing": true }),
    ] {
        let mut allowed = limine.clone();
        allowed["gentoo"] = gentoo;
        assert_eq!(gentoo_problems(&allowed), [], "{allowed}");
    }
}

#[test]
fn gentoo_licenses_have_to_be_accepted() {
    // Every computer gets firmware, unless it's a virtual machine.
    let license = "license_not_accepted";
    assert_error("gentoo", &json!({}), license, "gentoo.accept_licenses");
    for accepted in ["linux-fw-redistributable", "@BINARY-REDISTRIBUTABLE"] {
        assert_fine(
            "gentoo",
            &json!({ "gentoo": { "accept_licenses": [accepted] } }),
        );
    }
}
