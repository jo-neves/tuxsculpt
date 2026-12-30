//! Checks this computer before anything is changed.

use std::{fs, path::Path, time::Duration};

use super::{
    Failure, TARGET,
    command::{self, Runner},
    succeeded,
    target::storage::{Storage, VOLUME_PREFIX, partial_image},
    target::{alpine, apt, chroot::Chroot, kernel, system::PACMAN_LOCK},
    tools::{self, HostManager},
};
use crate::{
    config::system::DistroName,
    diagnostic::Diagnostic,
    plan::{Action, Plan},
    readiness::secure_boot,
    resolve::Resolved,
};

/// Below this, a laptop could turn off during the install.
const MIN_BATTERY_PERCENT: u8 = 30;
const ARCH_MIRROR: &str = "https://geo.mirror.pkgbuild.com/";
const NETWORK_TIMEOUT: Duration = Duration::from_secs(10);
const NETWORK_ATTEMPTS: u32 = 4;

/// Checks everything, and returns every problem at once. Installs missing programs when
/// `install_tools` is set.
pub(super) fn check(
    runner: &dyn Runner,
    plan: &Plan,
    resolved: &Resolved,
    install_tools: bool,
) -> Result<Vec<Diagnostic>, Failure> {
    let mut problems = Vec::new();
    problems.extend(network(runner, resolved)?);
    let missing_tools = missing_tools(runner, plan, resolved, install_tools)?;
    let target_disk = target_disk(resolved);
    // Reading the disk takes some of those tools, and root access.
    if missing_tools.is_none() && target_disk.is_none() && is_root() {
        let storage = Storage::new(runner, resolved, plan, None);
        problems.extend(storage.shared_disk_problems()?);
    }
    problems.extend(missing_tools);
    problems.extend(battery(Path::new("/")));
    problems.extend(secure_boot(resolved));
    problems.extend(target_disk);
    problems.extend(files(plan));
    problems.extend(kernel_files(resolved, None));
    problems.extend(leftovers(Path::new("/"), resolved));
    Ok(problems)
}

/// Checks the running system before a change, and returns every problem at once.
pub(super) fn check_change(
    runner: &dyn Runner,
    plan: &Plan,
    resolved: &Resolved,
) -> Result<Vec<Diagnostic>, Failure> {
    let mut problems = Vec::new();
    if uses_network(plan) {
        problems.extend(network(runner, resolved)?);
    }
    let path = command::search_path();
    let missing = tools::missing_for_change(resolved, plan, &path);
    if let Some(manager) = HostManager::find(&path, Path::new("/")).filter(|_| !missing.is_empty())
    {
        let names: Vec<_> = missing.iter().map(|tool| tool.program.as_ref()).collect();
        let message = format!("These programs are missing: {}.", names.join(", "));
        problems.push(
            Diagnostic::general("missing_tools", message)
                .fix(manager.install_advice(&missing, false)),
        );
    }
    problems.extend(battery(Path::new("/")));
    problems.extend(files(plan));
    if compiles_kernel(plan) {
        problems.extend(kernel_files(resolved, Some(Path::new("/"))));
        problems.extend(build_space(resolved, free_bytes(Path::new("/var/lib"))));
    }
    problems.extend(busy(runner, plan, resolved)?);
    Ok(problems)
}

/// Returns whether a step downloads something.
fn uses_network(plan: &Plan) -> bool {
    plan.steps.iter().any(|step| {
        matches!(
            step.action,
            Action::AddRepo { .. }
                | Action::BuildKernel { .. }
                | Action::InstallPackages { .. }
                | Action::InstallRelease { .. }
                | Action::InstallTool { .. }
                | Action::InstallWithMise { .. }
                | Action::RunInstaller { .. }
                | Action::CloneRepository { .. }
                | Action::ApplyDotfiles { .. }
        )
    })
}

/// Finds another program that's changing packages.
fn busy(
    runner: &dyn Runner,
    plan: &Plan,
    resolved: &Resolved,
) -> Result<Option<Diagnostic>, Failure> {
    let changes_packages = plan.steps.iter().any(|step| {
        matches!(
            step.action,
            Action::BuildKernel { .. }
                | Action::InstallPackages { .. }
                | Action::RemovePackages { .. }
        )
    });
    // The others wait for each other, and leave no lock behind.
    if !changes_packages || resolved.target.distro != DistroName::Arch {
        return Ok(None);
    }
    let lock = Chroot { runner }.run("test", ["-e", PACMAN_LOCK]);
    Ok(succeeded(lock)?.then(|| {
        let message = "Another program is installing packages.".to_owned();
        Diagnostic::general("package_manager_busy", message).fix(format!(
            "Wait until it finishes, then try again. If nothing is installing packages, delete {PACMAN_LOCK}."
        ))
    }))
}

pub(super) fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

fn missing_tools(
    runner: &dyn Runner,
    plan: &Plan,
    resolved: &Resolved,
    install: bool,
) -> Result<Option<Diagnostic>, Failure> {
    let path = command::search_path();
    let missing = tools::missing(resolved, plan, &path);
    if missing.is_empty() {
        return Ok(None);
    }
    let manager = HostManager::find(&path, Path::new("/"));
    let names: Vec<_> = missing.iter().map(|tool| tool.program.as_ref()).collect();
    let problem = |fix: String| {
        let message = format!("These programs are missing: {}.", names.join(", "));
        Some(Diagnostic::general("missing_tools", message).fix(fix))
    };
    let Some(manager) = manager else {
        return Ok(problem("Install them, then try again.".to_owned()));
    };
    let unpackaged = manager.unpackaged(&missing);
    if !unpackaged.is_empty() {
        let names: Vec<_> = unpackaged
            .iter()
            .map(|tool| tool.program.as_ref())
            .collect();
        return Ok(problem(format!(
            "This system has no package for {}. Start a live system that does, such as Arch or Fedora, then try again.",
            names.join(", ")
        )));
    }
    let is_live = tools::is_live_system();
    let advice = manager.install_advice(&missing, is_live);
    if !install {
        return Ok(problem(format!(
            "{advice} On a live system, \"--auto-install-tools\" does this for you."
        )));
    }
    if !is_live {
        return Ok(problem(format!(
            "\"--auto-install-tools\" only works on a live system, because it would change this one. {advice}"
        )));
    }
    tools::install(runner, manager, &missing)?;
    let still_missing = tools::missing(resolved, plan, &path);
    if still_missing.is_empty() {
        return Ok(None);
    }
    Ok(problem(
        "Their packages were installed, but the programs still aren't there. Install them yourself."
            .to_owned(),
    ))
}

fn network(runner: &dyn Runner, resolved: &Resolved) -> Result<Option<Diagnostic>, Failure> {
    let distro = resolved.config.distro.as_ref();
    let mirrors = distro.and_then(|distro| distro.mirrors.as_ref());
    let mirror = mirrors.and_then(|mirrors| mirrors.first()).map_or_else(
        || {
            let distro = resolved.target.distro;
            match distro {
                DistroName::Fedora => "https://mirrors.fedoraproject.org/",
                DistroName::Debian | DistroName::Ubuntu => apt::default_mirror(distro),
                DistroName::Alpine => alpine::DEFAULT_MIRROR,
                DistroName::Arch => ARCH_MIRROR,
            }
        },
        |mirror| mirror.as_str(),
    );
    // Mirrors can have variables, such as "$repo". Their start is enough.
    let url = mirror.split('$').next().unwrap_or(mirror);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(NETWORK_TIMEOUT))
        .build()
        .into();
    let mut delay = Duration::from_secs(1);
    for attempt in 1..=NETWORK_ATTEMPTS {
        match agent.head(url).call() {
            // The server answered, so there's a connection.
            Ok(_) | Err(ureq::Error::StatusCode(_)) => return Ok(None),
            Err(error) => tracing::warn!(attempt, url, %error, "Couldn't reach the mirror"),
        }
        if attempt < NETWORK_ATTEMPTS {
            runner.wait(delay.mul_f64(0.5 + fastrand::f64()))?;
            delay *= 2;
        }
    }
    let problem = Diagnostic::general("no_network", format!("Couldn't reach {url}."))
        .fix("Connect to the internet and check this computer's date, then try again.");
    Ok(Some(problem))
}

fn battery(root: &Path) -> Option<Diagnostic> {
    let supplies = fs::read_dir(root.join("sys/class/power_supply")).ok()?;
    let read = |folder: &Path, name: &str| {
        let text = fs::read_to_string(folder.join(name)).ok()?;
        Some(text.trim().to_owned())
    };
    let low = supplies.flatten().find_map(|supply| {
        let folder = supply.path();
        // Mice and headphones have batteries too.
        let is_laptop_battery = read(&folder, "type")? == "Battery"
            && read(&folder, "scope").as_deref() != Some("Device")
            && read(&folder, "status")? == "Discharging";
        let percent: u8 = read(&folder, "capacity")?.parse().ok()?;
        (is_laptop_battery && percent < MIN_BATTERY_PERCENT).then_some(percent)
    })?;
    let message =
        format!("The battery is at {low}%. Losing power now would leave the system unfinished.");
    Some(Diagnostic::general("low_battery", message).fix("Plug in the charger, then try again."))
}

/// Planning allows a disk that isn't here, because the plan may be for another computer.
fn target_disk(resolved: &Resolved) -> Option<Diagnostic> {
    let disk = resolved.config.disk.as_ref()?.target.as_ref()?.as_str();
    if resolved.is_image() || Path::new(disk).exists() {
        return None;
    }
    let message = format!("{disk} isn't in this computer.");
    let problem = Diagnostic::error("disk_not_found", "disk.target", message);
    Some(problem.fix("Run \"tuxsculpt detect\" to list its disks."))
}

/// Finds files that the plan needs and that aren't there.
fn files(plan: &Plan) -> Vec<Diagnostic> {
    let not_found = |field: &str, message: String| {
        Diagnostic::error("file_not_found", field, message).fix("Check the path in the config.")
    };
    plan.steps
        .iter()
        .filter_map(|step| match &step.action {
            Action::CopyFile { source, .. } if !Path::new(source).is_file() => Some(not_found(
                "post_install.files",
                format!("There's no file at {source}."),
            )),
            Action::RunScript { path } if !Path::new(path).is_file() => Some(not_found(
                "post_install.scripts",
                format!("There's no script at {path}."),
            )),
            Action::CreateImage { path, .. } => {
                let folder = Path::new(path).parent()?;
                let exists = folder.as_os_str().is_empty() || folder.is_dir();
                (!exists).then(|| {
                    not_found(
                        "disk.image.path",
                        format!("There's no folder at {}.", folder.display()),
                    )
                })
            }
            _ => None,
        })
        .collect()
}

fn compiles_kernel(plan: &Plan) -> bool {
    let mut actions = plan.steps.iter().map(|step| &step.action);
    actions.any(|action| matches!(action, Action::BuildKernel { .. }))
}

/// Finds patches and kernel settings that aren't there. A system that compiled its kernel before, in
/// the folder `installed`, has copies of them.
fn kernel_files(resolved: &Resolved, installed: Option<&Path>) -> Vec<Diagnostic> {
    let has_copy = |path: &str| {
        installed.is_some_and(|root| {
            let folder = kernel::kept_folder(path);
            root.join(folder.trim_start_matches('/')).is_dir()
        })
    };
    let paths = resolved.compiled_kernel().map(kernel::paths);
    paths
        .into_iter()
        .flatten()
        .filter(|(_, path)| kernel::matching_files(path).is_empty() && !has_copy(path))
        .map(|(field, path)| {
            let message = format!("There's no file at {path}.");
            Diagnostic::error("file_not_found", field, message).fix("Check the path in the config.")
        })
        .collect()
}

fn free_bytes(folder: &Path) -> Option<u64> {
    let space = rustix::fs::statvfs(folder).ok()?;
    Some(space.f_bavail.saturating_mul(space.f_frsize))
}

/// Checks that there's room to compile a kernel on a system in use. For an install, the size of the
/// disk says it. `free` is unknown when it can't be read.
fn build_space(resolved: &Resolved, free: Option<u64>) -> Option<Diagnostic> {
    const GB: u64 = 1_000_000_000;
    let needed = resolved.compiled_kernel()?.base().build_gigabytes();
    let free = free? / GB;
    if free >= needed {
        return None;
    }
    let message =
        format!("Compiling the kernel needs {needed} GB of free space, and there's {free} GB.");
    Some(
        Diagnostic::error("not_enough_free_space", "kernel.build", message)
            .fix("Delete files you don't need, then try again."),
    )
}

/// Finds what's still in use because an earlier install was killed. `root` is this computer's root
/// folder.
fn leftovers(root: &Path, resolved: &Resolved) -> Option<Diagnostic> {
    let mounts = fs::read_to_string(root.join("proc/mounts")).unwrap_or_default();
    let is_mounted = mounts
        .lines()
        .any(|line| line.split(' ').nth(1) == Some(TARGET));
    let mount = is_mounted.then(|| format!("umount --recursive {TARGET}"));
    let volumes = names_in(&root.join("dev/mapper"))
        .into_iter()
        .filter(|name| name.starts_with(VOLUME_PREFIX))
        .map(|name| format!("cryptsetup close {name}"));
    let loops = attached_images(root, resolved)
        .into_iter()
        .map(|name| format!("losetup --detach /dev/{name}"));
    // In this order, because each one is on top of the next.
    let commands: Vec<_> = mount.into_iter().chain(volumes).chain(loops).collect();
    if commands.is_empty() {
        return None;
    }
    let problem = Diagnostic::general(
        "still_mounted",
        "The disk is still in use by an earlier install that didn't finish.".to_owned(),
    );
    Some(problem.fix(format!(
        "Restart this computer, or run \"{}\" as root. Then try again.",
        commands.join(" && ")
    )))
}

/// Returns the loop devices that the unfinished disk image is attached to.
fn attached_images(root: &Path, resolved: &Resolved) -> Vec<String> {
    let disk = resolved.config.disk.as_ref();
    let image = disk
        .and_then(|disk| disk.image.as_ref()?.path.as_ref())
        .filter(|_| resolved.is_image());
    let Some(path) = image else {
        return Vec::new();
    };
    let raw = partial_image(path);
    let Ok(raw) = fs::canonicalize(&raw).or_else(|_| std::path::absolute(&raw)) else {
        return Vec::new();
    };
    let devices = root.join("sys/block");
    let is_attached = |name: &String| {
        let file = fs::read_to_string(devices.join(name).join("loop/backing_file"));
        file.is_ok_and(|file| {
            let file = file.trim_end_matches('\n');
            // The kernel adds this when the file was removed.
            Path::new(file.strip_suffix(" (deleted)").unwrap_or(file)) == raw
        })
    };
    let names = names_in(&devices);
    names.into_iter().filter(is_attached).collect()
}

/// Returns the sorted names of what's in a folder. It's empty when the folder can't be read.
fn names_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        detect::Hardware,
        exec::testing::{config, plan_for, resolved, windows_computer},
        resolve::resolve,
    };

    fn battery_at(capacity: &str, status: &str, scope: &str) -> Option<Diagnostic> {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("sys/class/power_supply/BAT0");
        fs::create_dir_all(&folder).unwrap();
        for (name, text) in [
            ("type", "Battery"),
            ("scope", scope),
            ("status", status),
            ("capacity", capacity),
        ] {
            fs::write(folder.join(name), format!("{text}\n")).unwrap();
        }
        battery(root.path())
    }

    #[test]
    fn a_low_battery_needs_a_charger() {
        assert_eq!(
            battery_at("12", "Discharging", "System").unwrap().code,
            "low_battery"
        );
        assert_eq!(battery_at("12", "Charging", "System"), None);
        assert_eq!(battery_at("80", "Discharging", "System"), None);
        assert_eq!(battery_at("12", "Discharging", "Device"), None);
    }

    #[test]
    fn the_disk_must_exist() {
        let found = |target: &str| target_disk(&resolved(&json!({ "disk": { "target": target } })));
        assert_eq!(found("/dev/disk/by-id/x").unwrap().code, "disk_not_found");
        assert_eq!(found("/dev/null"), None);
    }

    #[test]
    fn files_must_exist_before_the_install() {
        let plan = plan_for(&json!({ "post_install": {
            "scripts": ["/no/such/script"],
            "files": [{ "source": "/no/such/file", "destination": "/etc/x" }],
        } }));
        let paths: Vec<_> = files(&plan)
            .into_iter()
            .filter_map(|problem| problem.path)
            .collect();
        assert_eq!(paths, ["post_install.files", "post_install.scripts"]);
        assert_eq!(files(&plan_for(&json!({}))), []);
    }

    #[test]
    fn the_files_for_a_kernel_must_exist_unless_the_system_has_copies() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("fix.patch"), "").unwrap();
        let path = |name: &str| folder.path().join(name).display().to_string();
        let resolved = resolved(&json!({ "kernel": {
            "build": "source",
            "version": "7.3.11",
            "config": { "fragments": [path("my.config")] },
            "patches": [path("*.patch"), path("*.diff")],
        } }));
        let missing = |installed: Option<&Path>| -> Vec<_> {
            let problems = kernel_files(&resolved, installed);
            problems
                .into_iter()
                .filter_map(|found| found.path)
                .collect()
        };
        assert_eq!(missing(None), ["kernel.config.fragments", "kernel.patches"]);
        let copy = kernel::kept_folder(&path("my.config"));
        fs::create_dir_all(folder.path().join(copy.trim_start_matches('/'))).unwrap();
        assert_eq!(missing(Some(folder.path())), ["kernel.patches"]);
        assert_eq!(missing(None).len(), 2);
    }

    #[test]
    fn compiling_a_kernel_needs_room() {
        let resolved = resolved(&json!({ "kernel": { "build": "source", "version": "7.3.11" } }));
        let with = |gigabytes: u64| build_space(&resolved, Some(gigabytes * 1_000_000_000));
        assert_eq!(with(24).unwrap().code, "not_enough_free_space");
        assert_eq!(with(25), None);
        assert_eq!(build_space(&resolved, None), None);
    }

    /// Returns the Secure Boot problem of a config on a computer where it's on.
    fn with_secure_boot(changes: &Value) -> Option<Diagnostic> {
        let hardware = Hardware {
            secure_boot: Some(true),
            ..windows_computer(crate::config::system::Firmware::Uefi)
        };
        secure_boot(&resolve(&config(changes), Some(&hardware)).unwrap())
    }

    #[test]
    fn secure_boot_only_stops_a_system_that_would_not_start() {
        let arch = with_secure_boot(&json!({})).unwrap();
        assert_eq!(arch.code, "secure_boot_on");
        assert!(arch.fix.unwrap().contains("Debian, Ubuntu and Fedora"));
        assert_eq!(
            with_secure_boot(&json!({ "distro": { "name": "debian" } })),
            None
        );
        let xanmod = with_secure_boot(&json!({
            "distro": { "name": "debian" },
            "kernel": { "source": "xanmod" },
        }));
        let message = xanmod.unwrap().message;
        assert!(
            message.contains("This kernel isn't signed by Debian"),
            "{message}"
        );
        // The user says that they'll turn it off.
        assert_eq!(
            with_secure_boot(&json!({ "boot": { "secure_boot": "none" } })),
            None
        );
    }

    /// Returns what to do about the leftovers on a computer with these files.
    fn leftovers_with(files: &[(&str, &str)], changes: &Value) -> Option<String> {
        let root = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        leftovers(root.path(), &resolved(changes))?.fix
    }

    #[test]
    fn a_computer_without_leftovers_is_ready() {
        let files = [
            ("proc/mounts", "/dev/sda1 / ext4 rw 0 0\n"),
            ("dev/mapper/control", ""),
            ("sys/block/loop0/loop/backing_file", "/other.img\n"),
        ];
        assert_eq!(leftovers_with(&files, &json!({})), None);
    }

    #[test]
    fn an_old_mount_and_its_volume_are_undone_in_order() {
        let mounts = format!("/dev/sda1 / ext4 rw 0 0\n/dev/sdb2 {TARGET} ext4 rw 0 0\n");
        let files = [
            ("proc/mounts", mounts.as_str()),
            ("dev/mapper/tuxsculpt-root", ""),
        ];
        let fix = leftovers_with(&files, &json!({})).unwrap();
        let commands =
            format!("\"umount --recursive {TARGET} && cryptsetup close tuxsculpt-root\"");
        assert!(fix.contains(&commands), "{fix}");
    }

    #[test]
    fn an_open_volume_is_found_without_a_mount() {
        let fix = leftovers_with(&[("dev/mapper/tuxsculpt-root", "")], &json!({})).unwrap();
        assert!(fix.contains("\"cryptsetup close tuxsculpt-root\""), "{fix}");
    }

    #[test]
    fn an_image_that_is_still_attached_is_found() {
        let image = json!({ "disk": { "target": "image", "image": { "path": "/no/x.raw", "size": "20G" } } });
        for file in ["/no/x.raw.partial\n", "/no/x.raw.partial (deleted)\n"] {
            let files = [("sys/block/loop7/loop/backing_file", file)];
            let fix = leftovers_with(&files, &image).unwrap();
            assert!(fix.contains("\"losetup --detach /dev/loop7\""), "{fix}");
        }
    }
}
