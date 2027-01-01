//! Graphics drivers.

use super::*;

const RTX_4090: &str = "10de:2684";

const RTX_5090: &str = "10de:2b85";

const GTX_1080: &str = "10de:1b80";

const RADEON: &str = "1002:744c";

#[track_caller]
fn assert_graphics(distro: &str, gpu: &str, graphics: &Value, code: &str, path: &str) {
    let found = check_on(
        distro,
        &json!({ "graphics": graphics }),
        Some(&computer(&[gpu])),
    );
    assert_has(&found, Severity::Error, code, path);
}

#[test]
fn nvidia_drivers_must_support_the_distro() {
    assert_graphics(
        "alpine",
        RTX_4090,
        &json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] }),
        "unavailable",
        "graphics.gpus[0].driver",
    );
    assert_graphics(
        "alpine",
        RTX_4090,
        &json!({ "policy": "proprietary" }),
        "unavailable",
        "graphics.policy",
    );
}

#[test]
fn drivers_must_support_the_gpu() {
    for (gpu, matches, driver) in [
        (GTX_1080, "nvidia", "nvidia-open"),
        (RTX_5090, "nvidia", "nvidia-proprietary"),
        (RTX_4090, "nvidia", "mesa"),
        (RADEON, "amd", "nouveau"),
    ] {
        assert_graphics(
            "arch",
            gpu,
            &json!({ "gpus": [{ "match": matches, "driver": driver }] }),
            "driver_does_not_support_gpu",
            "graphics.gpus[0].driver",
        );
    }
}

#[test]
fn debian_needs_nvidias_repo_for_rtx_50() {
    assert_graphics(
        "debian",
        RTX_5090,
        &json!({ "policy": "proprietary" }),
        "driver_does_not_support_gpu",
        "graphics.policy",
    );
}

#[test]
fn nouveau_beside_nvidias_driver_is_refused_on_every_distro() {
    let gpus = json!({ "gpus": [
        { "match": RTX_4090, "driver": "nvidia-proprietary" },
        { "match": "10de:1380", "driver": "nouveau" },
    ] });
    for distro in ["arch", "debian", "ubuntu", "fedora"] {
        let mut changes = json!({ "graphics": gpus });
        if distro == "fedora" {
            changes["package_management"] = json!({ "third_party_repos": ["rpmfusion"] });
        }
        let found = validate(&config(distro, &changes), None, TODAY);
        assert_has(
            &found,
            Severity::Error,
            "nouveau_beside_nvidia",
            "graphics.gpus[1].driver",
        );
    }
}

#[test]
fn open_source_graphics_exclude_proprietary_parts() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "compute": ["cuda"] }),
        "not_open_source",
        "graphics.compute",
    );
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] }),
        "not_open_source",
        "graphics.gpus[0].driver",
    );
}

#[test]
fn oneapi_is_refused_on_debian_with_a_reason() {
    let found = check_on(
        "debian",
        &json!({ "graphics": { "compute": ["oneapi"] } }),
        Some(&computer(&["8086:9a49"])),
    );
    let problem = found
        .iter()
        .find(|problem| problem.code == "unavailable")
        .unwrap_or_else(|| panic!("no unavailable in {found:#?}"));
    assert!(problem.message.contains("Intel"), "{problem:#?}");
}

#[test]
fn cuda_needs_an_nvidia_card() {
    assert_graphics(
        "arch",
        RADEON,
        &json!({ "compute": ["cuda"] }),
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn cuda_needs_nvidias_driver_also_for_another_computer() {
    let found = check_on(
        "fedora",
        &json!({ "graphics": {
            "gpus": [{ "match": "nvidia", "driver": "nouveau" }],
            "compute": ["cuda"],
        } }),
        None,
    );
    assert_has(
        &found,
        Severity::Error,
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn rocm_needs_an_amd_card_with_open_source_drivers_too() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "policy": "open-source", "compute": ["rocm"] }),
        "compute_needs_gpu",
        "graphics.compute",
    );
}

#[test]
fn a_gpu_can_only_have_one_driver() {
    assert_graphics(
        "arch",
        RTX_4090,
        &json!({ "gpus": [
            { "match": "nvidia", "driver": "nouveau" },
            { "match": "nvidia", "driver": "nvidia-open" },
        ] }),
        "duplicate_gpu",
        "graphics.gpus[1].match",
    );
}

#[test]
fn a_gpu_that_is_not_there_is_an_error_only_on_this_computer() {
    let graphics = json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] });
    assert_graphics(
        "arch",
        RADEON,
        &graphics,
        "gpu_not_found",
        "graphics.gpus[0].match",
    );
    let elsewhere = validate(
        &config("arch", &json!({ "graphics": graphics })),
        None,
        TODAY,
    );
    assert!(
        !elsewhere.iter().any(Diagnostic::is_error),
        "{elsewhere:#?}"
    );
}

#[test]
fn only_ubuntu_packages_several_driver_series() {
    let branch =
        json!({ "gpus": [{ "match": "nvidia", "driver": "nvidia-open", "branch": "570" }] });
    assert_graphics(
        "arch",
        RTX_4090,
        &branch,
        "branch_unavailable",
        "graphics.gpus[0].branch",
    );
    let ubuntu = check_on(
        "ubuntu",
        &json!({ "graphics": branch }),
        Some(&computer(&[RTX_4090])),
    );
    assert!(!ubuntu.iter().any(Diagnostic::is_error), "{ubuntu:#?}");
}

#[test]
fn warns_when_drivers_cannot_be_chosen_yet() {
    let found = validate(
        &config("arch", &json!({ "desktop": { "environments": ["kde"] } })),
        None,
        TODAY,
    );
    assert_has(
        &found,
        Severity::Warning,
        "graphics_not_detected",
        "graphics",
    );
}

#[test]
fn hybrid_graphics_need_both_cards() {
    let with =
        |hybrid: &str, gpus: Value| json!({ "graphics": { "hybrid": hybrid, "gpus": gpus } });
    let nvidia = json!([{ "match": "nvidia", "driver": "nvidia-open" }]);
    for (gpus, changes, code) in [
        (
            vec!["8086:a7a0", "10de:2684"],
            with("integrated", nvidia),
            "conflict",
        ),
        (
            vec!["10de:2684"],
            with("integrated", json!(null)),
            "gpu_not_found",
        ),
        (
            vec!["8086:a7a0"],
            with("dedicated", json!(null)),
            "gpu_not_found",
        ),
    ] {
        let found = check_on("arch", &changes, Some(&computer(&gpus)));
        assert_has(&found, Severity::Error, code, "graphics.hybrid");
    }
    let both = computer(&["8086:a7a0", "10de:2684"]);
    let found = check_on("arch", &with("integrated", json!(null)), Some(&both));
    assert!(!found.iter().any(Diagnostic::is_error), "{found:#?}");
}
