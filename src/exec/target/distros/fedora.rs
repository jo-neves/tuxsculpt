//! Fedora.

use crate::{
    config::system::{Init, Locale},
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        target::{chroot::Chroot, init::enable_systemd_only, system},
    },
    resolve::Resolved,
};

/// Where the repos for the first packages are written, outside the new system.
const REPOS_FOLDER: &str = "/run/tuxsculpt/dnf";
const KEYS_FOLDER: &str = "/usr/share/distribution-gpg-keys/rpmfusion";
pub(in crate::exec) const SELINUX_CONTEXTS: &str =
    "/etc/selinux/targeted/contexts/files/file_contexts";
/// What the next steps need. Fedora labels its files for `SELinux`, so it comes with its policy.
pub(in crate::exec::target) const BASE_PACKAGES: [&str; 14] = [
    "bash",
    "chrony",
    "coreutils",
    "dbus-broker",
    "dnf5",
    "dracut",
    "fedora-release",
    "filesystem",
    "passwd",
    "selinux-policy-targeted",
    "systemd",
    // systemd only recommends it, and without it nobody who signs in gets a session.
    "systemd-pam",
    // Unpacks the releases that no package has, such as Limine's.
    "tar",
    "util-linux",
];
/// Fedora's repos, and their names on a mirror.
const REPOS: [(&str, &str, &str); 2] = [
    (
        "fedora",
        "fedora-$releasever",
        "releases/$releasever/Everything",
    ),
    (
        "updates",
        "updates-released-f$releasever",
        "updates/$releasever/Everything",
    ),
];

/// Installs the smallest bootable system, and the files that the next steps need.
pub(in crate::exec::target) fn bootstrap(
    chroot: Chroot,
    resolved: &Resolved,
    fstab: &str,
    crypttab: &str,
    kernel_options: &str,
) -> Result<(), Failure> {
    let folder = Cmd::new("mkdir", ["--parents", "--", REPOS_FOLDER]);
    chroot.runner.run(&folder)?;
    let file = format!("{REPOS_FOLDER}/fedora.repo");
    let write = Cmd::new("install", ["--mode", "0644", "--", "/dev/stdin", &file]);
    chroot.runner.run(&write.input(repos(resolved)))?;

    let root = format!("--installroot={TARGET}");
    let release = format!("--releasever={}", resolved.target.release);
    let folder = format!("--setopt=reposdir={REPOS_FOLDER}");
    let options = [
        root.as_str(),
        &release,
        // Without it, the repos would be looked for in the new system, which has none yet.
        "--use-host-config",
        &folder,
        "--setopt=install_weak_deps=False",
        "--assumeyes",
        "install",
    ];
    let args = options
        .into_iter()
        .chain(BASE_PACKAGES)
        .chain(["shadow-utils"]);
    run_with_retries(chroot.runner, &Cmd::new("dnf5", args))?;

    // Most programs can also ask systemd, but Nix can't.
    chroot.share_dns()?;
    // Administrators use sudo or doas.
    chroot.run("passwd", ["--lock", "root"])?;
    chroot.write("/etc/fstab", "0644", fstab)?;
    if !crypttab.is_empty() {
        chroot.write("/etc/crypttab", "0600", crypttab)?;
    }
    // The kernel package builds its boot entry and initramfs, so these come first.
    chroot.write("/etc/kernel/cmdline", "0644", format!("{kernel_options}\n"))?;
    let keymap = resolved
        .config
        .locale
        .as_ref()
        .and_then(|locale| locale.console_keymap.as_deref());
    let keymap = format!("KEYMAP={}\n", keymap.unwrap_or("us"));
    chroot.write("/etc/vconsole.conf", "0644", keymap)?;
    // What this computer needs can't be found out reliably from inside the new system.
    chroot.write(
        "/etc/dracut.conf.d/10-tuxsculpt.conf",
        "0644",
        "hostonly=\"no\"\n",
    )
}

/// Returns the repo file for the first packages. The new system gets Fedora's own.
fn repos(resolved: &Resolved) -> String {
    let distro = resolved.config.distro.as_ref();
    let mirrors = distro.and_then(|distro| distro.mirrors.as_ref());
    let repo = |(id, list, path): (&str, &str, &str)| {
        let source = match mirrors {
            Some(mirrors) => {
                let urls: Vec<_> = mirrors
                    .iter()
                    .map(|mirror| {
                        let mirror = mirror.as_str().trim_end_matches('/');
                        format!("{mirror}/{path}/$basearch/os/")
                    })
                    .collect();
                format!("baseurl={}", urls.join(" "))
            }
            None => format!(
                "metalink=https://mirrors.fedoraproject.org/metalink?repo={list}&arch=$basearch"
            ),
        };
        format!(
            "[{id}]\nname={id}\n{source}\ngpgcheck=1\n\
             gpgkey=file:///usr/share/distribution-gpg-keys/fedora/RPM-GPG-KEY-fedora-$releasever-primary\n"
        )
    };
    REPOS.map(repo).join("\n")
}

/// Installs packages from the repos that are on. Updates the others too.
pub(in crate::exec::target) fn install_packages(
    chroot: Chroot,
    packages: &[String],
) -> Result<(), Failure> {
    let dnf = |options: &[&'static str], names: &[String]| {
        let names = names.iter().map(String::as_str);
        Chroot::command("dnf", options.iter().copied().chain(names))
    };
    let download = [
        "install",
        "--assumeyes",
        "--setopt=install_weak_deps=False",
        "--downloadonly",
        "--",
    ];
    run_with_retries(chroot.runner, &dnf(&download, packages))?;
    let updates = ["upgrade", "--assumeyes", "--downloadonly"];
    run_with_retries(chroot.runner, &dnf(&updates, &[]))?;
    // Stopping these would leave packages that aren't set up.
    let upgrade = dnf(&["upgrade", "--assumeyes"], &[]).must_finish();
    chroot.runner.run(&upgrade)?;
    let install = [
        "install",
        "--assumeyes",
        "--setopt=install_weak_deps=False",
        "--",
    ];
    chroot
        .runner
        .run(&dnf(&install, packages).must_finish())
        .map(|_| ())
}

/// Installs the updates of every package.
pub(in crate::exec::target) fn update(chroot: Chroot) -> Result<(), Failure> {
    let update = Chroot::command("dnf", ["upgrade", "--refresh", "--assumeyes"]);
    run_with_retries(chroot.runner, &update.must_finish()).map(|_| ())
}

/// Downloads every package of `release`.
pub(in crate::exec::target) fn download_upgrade(
    chroot: Chroot,
    release: &str,
) -> Result<(), Failure> {
    let release = format!("--releasever={release}");
    let args = ["system-upgrade", "download", "--assumeyes", &release];
    run_with_retries(chroot.runner, &Chroot::command("dnf", args)).map(|_| ())
}

/// Makes the next restart install what was downloaded. dnf would restart right away.
pub(in crate::exec::target) fn upgrade_at_restart(chroot: Chroot) -> Result<(), Failure> {
    let command = [
        "DNF_SYSTEM_UPGRADE_NO_REBOOT=1",
        "dnf",
        "offline",
        "reboot",
        "--assumeyes",
    ];
    chroot.run("env", command).map(|_| ())
}

/// Removes what was downloaded, so that the next restart is a normal one.
pub(in crate::exec) fn cancel_upgrade(chroot: Chroot) -> Result<(), Failure> {
    chroot
        .run("dnf", ["offline", "clean", "--assumeyes"])
        .map(|_| ())
}

/// The parts of RPM Fusion.
const RPM_FUSION: [&str; 2] = ["free", "nonfree"];

/// Returns the addresses of the packages that add RPM Fusion to `release`.
pub(in crate::exec) fn rpm_fusion_packages(release: &str) -> [String; 2] {
    RPM_FUSION.map(|kind| {
        format!(
            "https://mirrors.rpmfusion.org/{kind}/fedora/rpmfusion-{kind}-release-{release}.noarch.rpm"
        )
    })
}

/// Adds RPM Fusion, which has the NVIDIA driver. Fedora ships RPM Fusion's signing keys, so the
/// release packages are checked against them instead of being trusted for coming from the web.
pub(in crate::exec::target) fn add_rpm_fusion(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    install_packages(chroot, &["distribution-gpg-keys".to_owned()])?;
    for kind in RPM_FUSION {
        let key = format!("{KEYS_FOLDER}/RPM-GPG-KEY-rpmfusion-{kind}-fedora-2020");
        chroot.run("rpm", ["--import", "--", &key])?;
    }
    let packages = rpm_fusion_packages(&resolved.target.release);
    let options = [
        "install",
        "--assumeyes",
        "--setopt=localpkg_gpgcheck=1",
        "--",
    ];
    let args = options
        .into_iter()
        .chain(packages.iter().map(String::as_str));
    run_with_retries(chroot.runner, &Chroot::command("dnf", args)).map(|_| ())
}

/// Sets the language, time zone, keyboard and clock. Each language needs its own package.
pub(in crate::exec::target) fn configure_locale(
    chroot: Chroot,
    init: Init,
    locale: &Locale,
) -> Result<(), Failure> {
    if let Some(language) = &locale.language {
        let (full, _) = system::full_locale(language);
        let code = full.split(['_', '.', '@']).next().unwrap_or_default();
        // glibc itself has these, and there's no language pack for them.
        if !matches!(code, "C" | "POSIX") {
            install_packages(chroot, &[format!("glibc-langpack-{code}")])?;
        }
        chroot.write("/etc/locale.conf", "0644", format!("LANG={full}\n"))?;
    }
    if let Some(timezone) = &locale.timezone {
        system::set_timezone(chroot, timezone)?;
    }
    system::configure_keyboard(chroot, locale)?;
    if locale.ntp == Some(true) {
        enable_systemd_only(chroot, init, &["chronyd"])?;
    }
    Ok(())
}

/// Labels every file for `SELinux`. Packages installed from another system have no labels, and
/// `SELinux` would block the new system. `labeled` is where its filesystems are mounted, and
/// `unlabeled` is where the ones are that can't have labels, such as FAT.
pub(in crate::exec) fn label_files(
    chroot: Chroot,
    labeled: &[String],
    unlabeled: &[String],
) -> Result<(), Failure> {
    // It can't get a label, because this computer's file covers it. SELinux would then stop
    // NetworkManager from replacing it, and the new system couldn't look up names.
    chroot.stop_sharing_dns()?;
    // These aren't part of the new system.
    let skipped = ["/proc", "/sys", "/dev", "/run"];
    // Without "-m", it leaves out the filesystems that this computer doesn't label.
    let args = ["-m", "-F"]
        .into_iter()
        .chain(
            skipped
                .into_iter()
                .chain(unlabeled.iter().map(String::as_str))
                .flat_map(|folder| ["-e", folder]),
        )
        .chain([SELINUX_CONTEXTS])
        // It never goes from one filesystem to another.
        .chain(labeled.iter().map(String::as_str));
    chroot.run("setfiles", args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn booted(changes: &Value) -> Recorder {
        let runner = Recorder::default();
        let mut config = json!({ "distro": { "name": "fedora" } });
        json_patch::merge(&mut config, changes);
        let chroot = Chroot { runner: &runner };
        bootstrap(
            chroot,
            &resolved(&config),
            "fstab line\n",
            "",
            "root=UUID=1 rw",
        )
        .unwrap();
        runner
    }

    #[test]
    fn fedora_is_installed_into_the_target_with_checked_packages() {
        let runner = booted(&json!({}));
        let line = runner
            .find("dnf5 --installroot=/run/tuxsculpt/target")
            .to_string();
        for part in [
            "--releasever=45",
            "--setopt=reposdir=/run/tuxsculpt/dnf",
            "selinux-policy-targeted",
            // Services talk through it. Nothing else is sure to bring it.
            "dbus-broker",
            // systemd only recommends it, and without it nobody who signs in gets a session.
            "systemd-pam",
        ] {
            assert!(line.contains(part), "{line}");
        }
        let repos = runner.find("/run/tuxsculpt/dnf/fedora.repo");
        assert!(repos.has_input("gpgcheck=1\n"));
        assert!(repos.has_input("repo=updates-released-f$releasever"));
        assert!(runner.find("/etc/fstab").has_input("fstab line\n"));
        // The kernel package builds its boot entry from this.
        assert!(
            runner
                .find("/etc/kernel/cmdline")
                .has_input("root=UUID=1 rw\n")
        );
        runner.find("passwd --lock root");
        // Nix needs it while installing, and the system only writes it when it starts.
        runner.find("/dev/stdin /run/tuxsculpt/target/etc/resolv.conf");
    }

    #[test]
    fn chosen_mirrors_are_used_instead_of_the_list_of_them() {
        let changes = json!({ "distro": { "mirrors": ["https://mirror.example/fedora/"] } });
        let repos = booted(&changes).find("fedora.repo");
        assert!(repos.has_input(
            "baseurl=https://mirror.example/fedora/releases/$releasever/Everything/$basearch/os/\n"
        ));
        assert!(!repos.has_input("metalink="));
    }

    #[test]
    fn packages_are_downloaded_before_anything_changes() {
        let runner = Recorder::default();
        install_packages(Chroot { runner: &runner }, &["htop".to_owned()]).unwrap();
        let lines = runner.lines();
        assert!(
            lines[0].contains("dnf install") && lines[0].contains("--downloadonly -- htop"),
            "{lines:#?}"
        );
        assert!(
            lines[1].ends_with("dnf upgrade --assumeyes --downloadonly"),
            "{lines:#?}"
        );
        assert!(lines[2].ends_with("dnf upgrade --assumeyes"), "{lines:#?}");
        assert!(
            lines[3].contains("--setopt=install_weak_deps=False -- htop"),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_language_needs_its_language_pack() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({ "language": "pt_PT", "ntp": true })).unwrap();
        configure_locale(Chroot { runner: &runner }, Init::Systemd, &locale).unwrap();
        runner.find("-- glibc-langpack-pt");
        assert!(
            runner
                .find("/etc/locale.conf")
                .has_input("LANG=pt_PT.UTF-8\n")
        );
        runner.find("systemctl enable -- chronyd");
    }

    #[test]
    fn the_c_language_needs_no_language_pack() {
        let runner = Recorder::default();
        let locale = serde_json::from_value(json!({ "language": "C.UTF-8" })).unwrap();
        configure_locale(Chroot { runner: &runner }, Init::Systemd, &locale).unwrap();
        assert!(!runner.lines().concat().contains("glibc-langpack"));
        assert!(runner.find("/etc/locale.conf").has_input("LANG=C.UTF-8\n"));
    }

    #[test]
    fn rpm_fusion_is_added_with_the_signing_keys_that_fedora_ships() {
        let runner = Recorder::default();
        let resolved = resolved(&json!({ "distro": { "name": "fedora" } }));
        add_rpm_fusion(Chroot { runner: &runner }, &resolved).unwrap();
        let lines = runner.lines();
        let at = |part: &str| lines.iter().position(|line| line.contains(part)).unwrap();
        let keys = at("-- distribution-gpg-keys");
        let import = at(
            "rpm --import -- /usr/share/distribution-gpg-keys/rpmfusion/RPM-GPG-KEY-rpmfusion-nonfree-fedora-2020",
        );
        let install = at("rpmfusion-nonfree-release-45.noarch.rpm");
        assert!(keys < import && import < install, "{lines:#?}");
        let line = &lines[install];
        assert!(line.contains("--setopt=localpkg_gpgcheck=1"), "{line}");
        assert!(
            line.contains(
                "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-45.noarch.rpm"
            ),
            "{line}"
        );
    }

    fn label(runner: &Recorder, labeled: &[&str], unlabeled: &[&str]) -> Result<(), Failure> {
        let [labeled, unlabeled] = [labeled, unlabeled].map(|paths| {
            paths
                .iter()
                .map(|path| (*path).to_owned())
                .collect::<Vec<_>>()
        });
        label_files(Chroot { runner }, &labeled, &unlabeled)
    }

    #[test]
    fn every_file_gets_its_selinux_label() {
        let runner = Recorder::default();
        label(&runner, &["/", "/home"], &["/boot/efi"]).unwrap();
        let line = runner.find("setfiles").to_string();
        assert!(
            line.contains("/etc/selinux/targeted/contexts/files/file_contexts / /home"),
            "{line}"
        );
        assert!(line.contains("-e /boot/efi"), "{line}");
        assert!(line.contains("setfiles -m "), "{line}");
    }

    #[test]
    fn the_shared_dns_file_is_gone_before_files_are_labeled() {
        let runner = Recorder::default();
        label(&runner, &["/", "/home"], &["/boot/efi"]).unwrap();
        let lines = runner.lines();
        let at = |part: &str| lines.iter().position(|line| line.contains(part)).unwrap();
        let removed =
            "find /run/tuxsculpt/target/etc -maxdepth 1 -name resolv.conf -type f -empty -delete";
        assert!(at(removed) < at("setfiles"), "{lines:#?}");
    }

    #[test]
    fn filesystems_without_labels_are_skipped() {
        let runner = Recorder::default();
        label(&runner, &["/"], &["/boot/efi", "/boot/kernels"]).unwrap();
        runner.find("-e /boot/efi -e /boot/kernels /etc/selinux");
    }
}
