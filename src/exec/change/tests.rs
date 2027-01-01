use std::{cell::RefCell, fmt::Write as _, time::Duration};

use serde_json::{Value, json};

use super::*;
use crate::{
    catalog::{CATALOG_VERSION, Catalog},
    exec::{
        Format,
        command::{Cmd, Files, Written},
        session::journal::Layout,
        testing::{TODAY, apple_silicon, config, plan_for, resolved},
    },
    readiness::Secrets,
};

/// An Arch computer with real files in a temporary folder, and pretended packages and services.
struct Computer {
    root: tempfile::TempDir,
    packages: RefCell<BTreeSet<String>>,
    services: RefCell<BTreeSet<String>>,
    /// Fails the commands that contain this.
    broken: RefCell<Option<&'static str>>,
    lines: RefCell<Vec<String>>,
    /// Whether its disk can be read, which the bootloader needs.
    has_disk: bool,
}

impl Computer {
    /// Returns one with the system that `setup` installs.
    fn new(setup: &Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["var/lib/tuxsculpt", "etc", "boot"] {
            fs::create_dir_all(root.path().join(folder)).unwrap();
        }
        let (plan, resolved) = (plan_for(setup), resolved(setup));
        let state = State::new(
            &plan,
            &resolved,
            Layout::default(),
            Files::new(),
            Software::default(),
        );
        let applied = plan::Applied::new(&plan, &resolved.config);
        let packages = applied.packages(&[plan::Manager::Native]);
        let packages: BTreeSet<_> = packages.into_iter().map(str::to_owned).collect();
        let services = applied.services().into_iter().map(str::to_owned);
        let services: BTreeSet<_> = services.collect();
        let software = Software {
            packages: packages.clone(),
            services: services.clone(),
        };
        state.with_software(software).save(root.path()).unwrap();
        Self {
            root,
            packages: RefCell::new(packages),
            services: RefCell::new(services),
            broken: RefCell::new(None),
            lines: RefCell::default(),
            has_disk: false,
        }
    }

    fn managed(&self) -> Managed<'_> {
        Managed {
            root: self.root.path().to_owned(),
            runner: self,
            cancel: Cancel::default(),
            hardware: None,
            today: TODAY,
            state: State::read(self.root.path()).unwrap().unwrap(),
            is_new: false,
            check: |_, _, _| Ok(Vec::new()),
            look_up: |_| None,
        }
    }

    #[track_caller]
    fn apply(&self, setup: &Value) -> Changed {
        self.try_apply(setup)
            .unwrap_or_else(|stop| panic!("{stop:#?}"))
    }

    fn try_apply(&self, setup: &Value) -> Result<Changed, Stop> {
        let config = config(setup);
        let request = Request {
            config: Some(&config),
            ..request(&NO_SECRETS)
        };
        Ok(self.managed().apply(&request)?.unwrap())
    }

    fn undo(&self, number: Option<u32>) -> Result<Changed, Stop> {
        self.managed().undo(number, &request(&NO_SECRETS))
    }

    fn state(&self) -> State {
        self.managed().state
    }

    /// Makes it look like the install wrote a file.
    fn wrote(&self, path: &str, file: &Written) {
        let state = self.root.path().join(&STATE_FILE[1..]);
        let mut saved: Value = serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        saved["files"][path] = json!(file);
        fs::write(state, saved.to_string()).unwrap();
    }

    fn has(&self, package: &str) -> bool {
        self.packages.borrow().contains(package)
    }

    /// Returns every file outside the records of `tuxsculpt`, with its contents.
    fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        let mut folders = vec![self.root.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(self.root.path()).unwrap();
                if name.starts_with("var/lib/tuxsculpt") {
                    continue;
                }
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let text = fs::read_to_string(&path).unwrap();
                    files.insert(name.display().to_string(), text);
                }
            }
        }
        files
    }

    fn pacman(&self, args: &[&str]) -> Result<String, Failure> {
        let mut packages = self.packages.borrow_mut();
        let names = args.iter().skip_while(|arg| **arg != "--").skip(1);
        let names = names.map(|name| (*name).to_owned());
        let list = |end: &str| {
            packages.iter().fold(String::new(), |mut text, name| {
                writeln!(text, "{name}{end}").unwrap();
                text
            })
        };
        if args.contains(&"--groups") {
            return Err(Failure::problem("command_failed", "No group.".to_owned()));
        }
        if args.contains(&"--query") {
            let is_short = args.contains(&"--quiet");
            return Ok(list(if is_short { "" } else { " 1" }));
        }
        if args.contains(&"--remove") {
            names.for_each(|name| {
                packages.remove(&name);
            });
        } else if args.contains(&"--sync") {
            packages.extend(names);
        }
        Ok(String::new())
    }

    fn systemctl(&self, args: &[&str]) -> String {
        // The services of the system and of its users are in 1 list here.
        let args = args.strip_prefix(&["--global"]).unwrap_or(args);
        let mut services = self.services.borrow_mut();
        let names = args.iter().skip_while(|arg| **arg != "--").skip(1);
        let names = names.map(|name| (*name).to_owned());
        match args[0] {
            "enable" => services.extend(names),
            "disable" => names.for_each(|name| {
                services.remove(&name);
            }),
            _ => {
                let lines = services.iter().map(|name| format!("{name} enabled\n"));
                return lines.collect();
            }
        }
        String::new()
    }
}

impl Runner for Computer {
    fn run(&self, command: &Cmd) -> Result<String, Failure> {
        let line = command.to_string();
        self.lines.borrow_mut().push(line.clone());
        if self.broken.borrow().is_some_and(|part| line.contains(part)) {
            let message = format!("{line} failed.");
            return Err(Failure::problem("command_failed", message));
        }
        let (program, args, input) = command.parts();
        let last = args.last().copied().unwrap_or_default();
        let path = self.root.path().join(last.trim_start_matches('/'));
        if command.writes().is_some() {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, input).unwrap();
            return Ok(String::new());
        }
        match program {
            "cat" => return Ok(fs::read_to_string(path).unwrap_or_default()),
            "pacman" => return self.pacman(&args),
            "systemctl" => return Ok(self.systemctl(&args)),
            "sfdisk" if self.has_disk => return Ok(partitions()),
            // It has a kernel, in the 2 places where distros keep them.
            "find" if self.has_disk && line.contains("find /boot") => {
                return Ok("vmlinuz-7.3\n".to_owned());
            }
            "find" if self.has_disk && line.contains("find /usr/lib/modules") => {
                return Ok("/usr/lib/modules/7.3\n".to_owned());
            }
            "kernel-install" => {
                let boot = self.root.path().join("boot");
                fs::create_dir_all(&boot).unwrap();
                fs::write(
                    boot.join(format!("initramfs-{}.img", args[args.len() - 2])),
                    "x",
                )
                .unwrap();
                return Ok(String::new());
            }
            "blkid" if self.has_disk => return Ok("ABCD-1234\n".to_owned()),
            "test" if !path.exists() => {
                return Err(Failure::problem("command_failed", "No.".to_owned()));
            }
            // Checks that run as a user, in a home folder that is the root folder here.
            "runuser" if args.contains(&"test") && !path.exists() => {
                return Err(Failure::problem("command_failed", "No.".to_owned()));
            }
            "snapper" if !self.has("snapper") => {
                return Err(Failure::problem("command_failed", "No Snapper.".to_owned()));
            }
            "snapper" if args.contains(&"create") => {
                return Ok(format!("{}\n", self.lines.borrow().len()));
            }
            "id" if args.contains(&"--user") => return Ok("1000\n".to_owned()),
            "gpg" if args.contains(&"--show-keys") => {
                let key = &Catalog::get().repo("docker").unwrap().keys[0];
                return Ok(format!("pub:\nfpr:::::::::{key}:\n"));
            }
            _ => {}
        }
        Ok(String::new())
    }

    fn wait(&self, _delay: Duration) -> Result<(), Failure> {
        Ok(())
    }

    fn files(&self) -> Files {
        Files::new()
    }
}

/// Returns what `sfdisk` says about a disk with the partitions that `tuxsculpt` creates.
fn partitions() -> String {
    let part = |number: u32, kind: &str, name: &str| {
        json!({
            "node": format!("/dev/disk/by-id/x-part{number}"), "start": number * 2048, "size": 2048,
            "type": kind, "uuid": format!("AAAA-{number}"), "name": format!("tuxsculpt-{name}"),
        })
    };
    let partitions = [
        part(1, "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "esp"),
        part(2, "0FC63DAF-8483-4772-8E79-3D69D8477DE4", "root"),
    ];
    let table = json!({ "label": "gpt", "id": "1", "sectorsize": 512, "partitions": partitions });
    json!({ "partitiontable": table }).to_string()
}

static NO_SECRETS: std::sync::LazyLock<Secrets> = std::sync::LazyLock::new(Secrets::default);

fn request(secrets: &Secrets) -> Request<'_> {
    Request {
        config: None,
        mode: None,
        resume: false,
        plan_id: None,
        agreed: vec!["--yes", "--allow-risky-changes"],
        secrets,
        install_tools: false,
        hardware: None,
        format: Format::Text,
    }
}

fn apps(names: &[&str]) -> Value {
    json!({ "apps": { "catalog": names } })
}

fn code(stop: &Stop) -> &str {
    stop.problems[0].code
}

#[test]
fn an_app_is_replaced_and_comes_back() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = (computer.packages.borrow().clone(), computer.files());
    let changed = computer.apply(&apps(&["mpv"]));
    assert!(changed.did_change && computer.has("mpv") && !computer.has("vlc"));
    assert_eq!(changed.change, Some(1));
    assert_eq!(computer.state().changes, [1]);

    let undone = computer.undo(None).unwrap();
    assert_eq!(undone.change, Some(2));
    assert_eq!(
        (computer.packages.borrow().clone(), computer.files()),
        before
    );
    let state = computer.state();
    assert_eq!(
        (state.changes.as_slice(), state.last_change()),
        (&[][..], 2)
    );
    assert_eq!(code(&computer.undo(None).unwrap_err()), "nothing_to_undo");
}

#[test]
fn a_menu_entry_goes_with_its_web_app_and_comes_back() {
    let entry = |computer: &Computer, app: &str| {
        let path = format!("usr/local/share/applications/tuxsculpt-{app}.desktop");
        computer.root.path().join(path).exists()
    };
    let computer = Computer::new(&apps(&["firefox"]));
    computer.apply(&apps(&["firefox", "netflix", "canva"]));
    assert!(entry(&computer, "netflix") && entry(&computer, "canva"));
    computer.apply(&apps(&["firefox", "canva"]));
    assert!(!entry(&computer, "netflix") && entry(&computer, "canva"));
    computer.undo(None).unwrap();
    assert!(entry(&computer, "netflix"));
    computer.apply(&apps(&["firefox"]));
    assert!(!entry(&computer, "netflix") && !entry(&computer, "canva"));
}

#[test]
fn the_same_config_changes_nothing_and_needs_no_consent() {
    let computer = Computer::new(&apps(&["vlc"]));
    let config = config(&apps(&["vlc"]));
    let request = Request {
        config: Some(&config),
        agreed: Vec::new(),
        ..request(&NO_SECRETS)
    };
    let changed = computer.managed().apply(&request).unwrap().unwrap();
    assert!(!changed.did_change);
    assert!(!Record::all(computer.root.path()).exists());
}

#[test]
fn a_change_needs_consent_and_the_plan_that_was_reviewed() {
    let computer = Computer::new(&apps(&["vlc"]));
    let config = config(&apps(&["mpv"]));
    let run = |agreed: Vec<&'static str>, plan_id| {
        let request = Request {
            config: Some(&config),
            agreed,
            plan_id,
            ..request(&NO_SECRETS)
        };
        computer.managed().apply(&request).unwrap_err()
    };
    assert_eq!(run(Vec::new(), None).reason, Reason::NeedsConfirmation);
    assert_eq!(code(&run(vec!["--yes"], Some("other"))), "plan_changed");
    assert!(computer.has("vlc"));
}

#[test]
fn files_come_back_as_they_were_and_unused_ones_go() {
    let computer = Computer::new(&json!({}));
    let fonts = json!({ "fonts": { "rendering": { "hinting": "slight" } } });
    fs::write(computer.root.path().join("etc/hostname"), "old\n").unwrap();
    let before = computer.files();
    let mut setup = fonts;
    json_patch::merge(&mut setup, &json!({ "network": { "hostname": "new" } }));
    computer.apply(&setup);
    let after = computer.files();
    assert_eq!(after["etc/hostname"], "new\n");
    let added: Vec<_> = after
        .keys()
        .filter(|path| !before.contains_key(*path))
        .collect();
    assert!(added.iter().any(|path| path.contains("font")), "{added:?}");

    // Leaving the fonts out removes their file.
    computer.apply(&json!({ "network": { "hostname": "new" } }));
    let without = computer.files();
    assert!(
        !without.keys().any(|path| path.contains("font")),
        "{without:?}"
    );

    computer.undo(None).unwrap();
    assert_eq!(computer.files(), after);
    computer.undo(None).unwrap();
    assert_eq!(computer.files(), before);
}

#[test]
fn leaving_out_one_copied_file_keeps_the_other() {
    let computer = Computer::new(&json!({}));
    let setup = |names: &[&str]| {
        let files = names.iter().map(|name| {
            let source = computer.root.path().join(format!("boot/{name}"));
            fs::write(&source, name).unwrap();
            json!({ "source": source, "destination": format!("/etc/{name}") })
        });
        json!({ "post_install": { "files": files.collect::<Vec<_>>() } })
    };
    computer.apply(&setup(&["one", "two"]));
    computer.apply(&setup(&["two"]));
    let files = computer.files();
    assert!(
        files.contains_key("etc/two") && !files.contains_key("etc/one"),
        "{files:?}"
    );
}

#[test]
fn undoing_an_earlier_change_undoes_the_later_ones_too() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = computer.packages.borrow().clone();
    computer.apply(&apps(&["mpv"]));
    computer.apply(&apps(&["mpv", "firefox"]));
    assert_eq!(code(&computer.undo(Some(7)).unwrap_err()), "unknown_change");
    computer.undo(Some(1)).unwrap();
    assert_eq!(*computer.packages.borrow(), before);
    assert_eq!(computer.state().changes, [0; 0]);
}

/// Guessing would remove drivers and other packages that the hardware needs.
#[test]
fn a_system_with_unknown_hardware_is_not_changed() {
    let stop = found(Err("Couldn't run lsblk.".to_owned())).unwrap_err();
    assert_eq!(
        (stop.reason, code(&stop)),
        (Reason::NotReady, "hardware_unknown")
    );
}

#[test]
fn a_failed_change_blocks_others_and_can_be_continued() {
    let computer = Computer::new(&apps(&["vlc"]));
    *computer.broken.borrow_mut() = Some("--sync");
    let stop = computer.try_apply(&apps(&["mpv"])).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed);
    let fix = stop.problems[0].fix.as_ref().unwrap();
    assert!(
        fix.contains("--resume") && fix.contains("tuxsculpt undo"),
        "{fix}"
    );
    *computer.broken.borrow_mut() = None;
    let stop = computer.try_apply(&apps(&["firefox"])).unwrap_err();
    assert_eq!(code(&stop), "unfinished_change");
    assert_eq!(computer.managed().status().unwrap().unfinished, Some(1));
    let planner = computer.managed().into_planner();
    assert_eq!(code(&planner.err().unwrap()), "unfinished_change");

    let resume = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    let changed = computer.managed().apply(&resume).unwrap().unwrap();
    assert_eq!(changed.change, Some(1));
    assert!(computer.has("mpv") && !computer.has("vlc"));
    assert!(computer.managed().apply(&resume).unwrap().is_none());
}

#[test]
fn a_failed_change_can_be_undone_even_when_that_fails_once() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = computer.packages.borrow().clone();
    *computer.broken.borrow_mut() = Some("--sync");
    computer.try_apply(&apps(&["mpv"])).unwrap_err();
    assert!(!computer.has("vlc"));
    let stop = computer.undo(None).unwrap_err();
    assert_eq!(stop.problems[0].fix.as_deref(), Some(RESUME_UNDO));
    *computer.broken.borrow_mut() = None;
    computer.undo(None).unwrap();
    assert_eq!(*computer.packages.borrow(), before);
    assert_eq!(computer.managed().status().unwrap().unfinished, None);
}

#[test]
fn only_what_changed_outside_is_drift() {
    let computer = Computer::new(&apps(&["vlc"]));
    computer.apply(&json!({ "network": { "hostname": "new" }, "apps": { "catalog": ["mpv"] } }));
    assert_eq!(computer.managed().status().unwrap().drift, Drift::default());
    computer.packages.borrow_mut().insert("htop".to_owned());
    fs::write(computer.root.path().join("etc/hostname"), "mine\n").unwrap();
    let drift = computer.managed().status().unwrap().drift;
    assert_eq!(drift.packages.added, ["htop"]);
    assert_eq!(drift.files, ["/etc/hostname"]);
}

#[test]
fn an_edited_file_is_only_replaced_after_agreeing() {
    let computer = Computer::new(&json!({}));
    computer.apply(&json!({ "network": { "hostname": "one" } }));
    let file = computer.root.path().join("etc/hostname");
    fs::write(&file, "mine\n").unwrap();
    let stop = computer
        .try_apply(&json!({ "network": { "hostname": "two" } }))
        .unwrap_err();
    assert_eq!(stop.reason, Reason::NeedsConfirmation);
    let fix = stop.problems[0].fix.as_ref().unwrap();
    assert!(fix.contains("--overwrite-edited-files"), "{fix}");
    assert_eq!(fs::read_to_string(file).unwrap(), "mine\n");
}

fn with_snapshots(names: &[&str]) -> Value {
    json!({
        "disk": { "filesystem": "btrfs" }, "snapshots": { "tool": "snapper" },
        "apps": { "catalog": names },
    })
}

#[test]
fn a_change_is_undone_from_its_snapshot_unless_packages_changed_since() {
    let computer = Computer::new(&with_snapshots(&["vlc"]));
    computer.apply(&with_snapshots(&["mpv"]));
    let record = Record::read(computer.root.path(), 1).unwrap();
    let (before, after) = (record.snapshot.unwrap(), record.snapshot_after.unwrap());
    for number in [before, after] {
        let folder = format!(".snapshots/{number}/snapshot");
        fs::create_dir_all(computer.root.path().join(folder)).unwrap();
    }
    let restores = || {
        let plan = computer.managed().plan_undo(None).unwrap();
        plan.steps.iter().any(|step| step.id == "snapshot.restore")
    };
    assert!(restores());
    computer.packages.borrow_mut().insert("htop".to_owned());
    assert!(!restores());
    computer.packages.borrow_mut().remove("htop");
    fs::remove_dir_all(computer.root.path().join(".snapshots")).unwrap();
    assert!(!restores());
}

#[test]
fn a_change_that_removes_snapper_finishes_and_is_undone_without_it() {
    let computer = Computer::new(&with_snapshots(&["vlc"]));
    let before = computer.packages.borrow().clone();
    computer.apply(&json!({ "disk": { "filesystem": "btrfs" }, "apps": { "catalog": ["vlc"] } }));
    assert!(!computer.has("snapper"));
    computer.undo(None).unwrap();
    assert_eq!(*computer.packages.borrow(), before);
}

#[test]
fn a_change_without_its_copy_of_boot_is_not_undone_from_the_snapshot() {
    let computer = Computer::new(&with_snapshots(&["vlc"]));
    let kernel = computer.root.path().join("boot/vmlinuz-linux");
    fs::write(&kernel, "kernel").unwrap();
    // The snapshot is there, and copying /boot fails.
    *computer.broken.borrow_mut() = Some("cp --archive");
    computer.try_apply(&with_snapshots(&["mpv"])).unwrap_err();
    *computer.broken.borrow_mut() = None;
    let record = Record::read(computer.root.path(), 1).unwrap();
    let folder = format!(".snapshots/{}/snapshot", record.snapshot.unwrap());
    fs::create_dir_all(computer.root.path().join(folder)).unwrap();

    let plan = computer.managed().plan_undo(None).unwrap();
    assert!(plan.steps.iter().all(|step| step.id != "snapshot.restore"));
    computer.undo(None).unwrap();
    assert!(kernel.exists() && computer.has("vlc"));
}

#[test]
fn an_undo_that_never_started_does_not_hide_the_unfinished_change() {
    let computer = Computer::new(&apps(&["vlc"]));
    *computer.broken.borrow_mut() = Some("--sync");
    computer.try_apply(&apps(&["mpv"])).unwrap_err();
    // Stopped between creating the folder and writing the journal.
    fs::create_dir_all(Record::folder(computer.root.path(), 2)).unwrap();
    assert_eq!(computer.managed().status().unwrap().unfinished, Some(1));
}

#[test]
fn a_file_that_another_setting_takes_over_stays() {
    let computer = Computer::new(&json!({}));
    computer.apply(&json!({ "network": { "hostname": "new" } }));
    let source = computer.root.path().join("boot/hostname");
    fs::write(&source, "new\n").unwrap();
    let files = json!([{ "source": source, "destination": "/etc/hostname" }]);
    let changed = computer.apply(&json!({ "post_install": { "files": files } }));
    assert_eq!(changed.kept, [""; 0]);
    assert_eq!(computer.files()["etc/hostname"], "new\n");
}

#[test]
fn switching_the_clock_sync_off_turns_off_its_service() {
    let computer = Computer::new(&json!({ "locale": { "ntp": true } }));
    let service = "systemd-timesyncd".to_owned();
    computer.services.borrow_mut().insert(service.clone());
    computer.apply(&json!({ "locale": { "ntp": false } }));
    assert!(!computer.services.borrow().contains(&service));
    computer.undo(None).unwrap();
    assert!(computer.services.borrow().contains(&service));
}

#[test]
fn replacing_pipewire_on_gentoo_turns_off_what_starts_it_for_each_user() {
    let setup = |server: &str| json!({ "distro": { "name": "gentoo" }, "gentoo": { "accept_licenses": ["intel-ucode", "linux-fw-redistributable"] }, "init": "systemd", "audio": { "server": server } });
    let computer = Computer::new(&setup("pipewire"));
    let units = [
        "pipewire.socket",
        "pipewire-pulse.socket",
        "wireplumber.service",
    ];
    let chosen = computer.root.path().join("var/lib/portage/world");
    fs::create_dir_all(chosen.parent().unwrap()).unwrap();
    fs::write(chosen, "media-video/pipewire\n").unwrap();
    let are_on = || units.map(|unit| computer.services.borrow().contains(unit));
    computer
        .services
        .borrow_mut()
        .extend(units.map(str::to_owned));
    computer.apply(&setup("pulseaudio"));
    assert_eq!(are_on(), [false; 3]);
    // They can't be turned off anymore once their package is gone.
    let lines = computer.lines.borrow().clone();
    let position = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
    assert!(position("--global disable") < position("emerge --depclean"));
    computer.undo(None).unwrap();
    assert_eq!(are_on(), [true; 3]);
}

#[test]
fn a_downloaded_release_goes_when_nothing_asks_for_it() {
    let computer = Computer::new(&json!({ "gaming": { "proton_ge": true } }));
    computer.apply(&json!({}));
    let commands = computer.lines.borrow();
    let removes =
        |line: &String| line.contains("rm --recursive") && line.contains("tuxsculpt-proton-ge");
    assert!(commands.iter().any(removes), "{commands:#?}");
}

#[test]
fn undoing_an_unfinished_change_removes_its_release() {
    let computer = Computer::new(&json!({}));
    *computer.broken.borrow_mut() = Some("tar -xzf");
    let setup = json!({ "gaming": { "proton_ge": true } });
    computer.try_apply(&setup).unwrap_err();
    *computer.broken.borrow_mut() = None;
    computer.lines.borrow_mut().clear();
    computer.undo(None).unwrap();
    let commands = computer.lines.borrow();
    let removes =
        |line: &String| line.contains("rm --recursive") && line.contains("tuxsculpt-proton-ge");
    assert!(commands.iter().any(removes), "{commands:#?}");
}

#[test]
fn a_removed_theme_leaves_the_environment_file_as_it_was() {
    let desktop = json!({ "desktop": { "environments": ["sway"] } });
    let computer = Computer::new(&desktop);
    let file = computer.root.path().join("etc/environment");
    fs::write(&file, "EDITOR=nvim\n").unwrap();
    let mut themed = desktop.clone();
    json_patch::merge(&mut themed, &json!({ "themes": { "theme": "nord" } }));
    computer.apply(&themed);
    let text = || fs::read_to_string(&file).unwrap();
    assert!(text().contains("qt6ct"));
    computer.apply(&desktop);
    assert_eq!(text(), "EDITOR=nvim\n");
    let path = "/etc/environment";
    assert!(computer.state().file(path).is_none());
}

#[test]
fn a_change_protects_the_other_system_s_fallback_bootloader() {
    let mut setup = json!({
        "disk": { "scheme": "dual-boot" }, "dual_boot": { "system": "windows" },
        "network": { "hostname": "old" },
    });
    let computer = Computer::new(&setup);
    let file = computer.root.path().join("boot/efi/EFI/BOOT/BOOTX64.EFI");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "windows").unwrap();
    setup["network"]["hostname"] = json!("new");
    computer.apply(&setup);
    let has = |text: &str| {
        let lines = computer.lines.borrow();
        lines.iter().any(|line| line.contains(text))
    };
    assert!(has("BOOTX64.EFI.new") && !has("BOOTX64.EFI.tuxsculpt /boot"));

    // The copy is there while the change runs, and goes back at the end.
    fs::write(file.with_extension("EFI.tuxsculpt"), "windows").unwrap();
    setup["network"]["hostname"] = json!("newer");
    computer.apply(&setup);
    assert!(has("BOOTX64.EFI.tuxsculpt /boot/efi/EFI/BOOT/BOOTX64.EFI"));
}

/// mkinitcpio fails for modules that aren't there.
#[test]
fn a_removed_proxy_is_not_trusted_anymore() {
    let computer = Computer::new(&json!({}));
    let source = computer.root.path().join("corp.crt");
    fs::write(&source, "certificate").unwrap();
    let proxy = json!({ "http": "http://proxy:8080", "ca_certificate": source });
    computer.apply(&json!({ "network": { "proxy": proxy } }));
    let trusted = computer
        .root
        .path()
        .join("etc/ca-certificates/trust-source/anchors/tuxsculpt-proxy.crt");
    assert!(trusted.exists());
    let updates = || {
        let lines = computer.lines.borrow();
        let is_update = |line: &&String| line.contains("trust extract-compat");
        lines.iter().filter(is_update).count()
    };
    assert_eq!(updates(), 1);
    computer.apply(&json!({}));
    assert!(!trusted.exists());
    assert_eq!(updates(), 2);
    computer.undo(None).unwrap();
    assert!(trusted.exists());
    assert!(updates() > 2);
}

#[test]
fn the_settings_of_a_removed_driver_go_before_the_initramfs_is_built() {
    let nvidia =
        json!({ "graphics": { "gpus": [{ "match": "nvidia", "driver": "nvidia-open" }] } });
    let computer = Computer::new(&nvidia);
    let path = "/etc/mkinitcpio.conf.d/tuxsculpt-graphics.conf";
    let file = computer.root.path().join(&path[1..]);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "MODULES+=(nvidia)\n").unwrap();
    let written = Written {
        steps: BTreeSet::from(["configure.graphics".to_owned()]),
        is_new: true,
        digest: crate::exec::files::digest(&file).unwrap(),
    };
    computer.wrote(path, &written);
    // Reading the disk fails here, right before the initramfs is built.
    let stop = computer.try_apply(&json!({})).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed, "{stop:#?}");
    assert!(!file.exists());
}

#[test]
fn the_settings_of_a_macs_keys_go_before_the_initramfs_is_built() {
    let computer = Computer::new(&json!({ "apple": { "fn_keys": "function" } }));
    let path = "/etc/modprobe.d/tuxsculpt-apple.conf";
    let file = computer.root.path().join(&path[1..]);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "options hid_apple fnmode=2\n").unwrap();
    let written = Written {
        steps: BTreeSet::from(["configure.apple".to_owned()]),
        is_new: true,
        digest: crate::exec::files::digest(&file).unwrap(),
    };
    computer.wrote(path, &written);
    // Reading the disk fails here, right before the initramfs is built.
    let stop = computer.try_apply(&json!({})).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed, "{stop:#?}");
    assert!(!file.exists());
}

#[test]
fn apple_silicon_forgets_the_keys_in_its_initramfs_too() {
    let computer = asahi();
    let config = fedora(&json!({ "apple": { "fn_keys": "function" } }));
    let state = taken_over(&config, &apple_silicon()).unwrap();
    let apply = |config: &Config, state: State, is_new: bool| {
        let request = Request {
            config: Some(config),
            ..request(&NO_SECRETS)
        };
        on_mac(&computer, state, is_new).apply(&request).unwrap();
    };
    apply(&config, state, true);
    computer.lines.borrow_mut().clear();
    let saved = State::read(computer.root.path()).unwrap().unwrap();
    apply(&fedora(&json!({})), saved, false);
    let file = computer
        .root
        .path()
        .join("etc/modprobe.d/tuxsculpt-apple.conf");
    assert!(!file.exists());
    let lines = computer.lines.borrow();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("dracut --force --regenerate-all")),
        "{lines:?}"
    );
}

#[test]
fn asking_for_this_system_never_continues_an_install() {
    let computer = Computer::new(&json!({}));
    let resume = Request {
        resume: true,
        mode: Some(Mode::Manage),
        ..request(&NO_SECRETS)
    };
    let stop = computer.managed().apply(&resume).unwrap_err();
    assert_eq!(code(&stop), "nothing_to_resume");
}

#[test]
fn a_config_for_another_disk_is_for_a_new_system() {
    let state = Computer::new(&json!({})).state();
    let is_for = |config: Value| is_for(&state, &serde_json::from_value(config).unwrap());
    assert!(is_for(json!({})));
    assert!(is_for(json!({ "disk": { "target": "/dev/disk/by-id/x" } })));
    assert!(!is_for(
        json!({ "disk": { "target": "/dev/disk/by-id/y" } })
    ));
    let image = json!({ "disk": { "target": "image", "image": { "path": "/a.raw" } } });
    assert!(!is_for(image));
}

#[test]
fn forgetting_deletes_only_the_records() {
    let computer = Computer::new(&apps(&["vlc"]));
    computer.apply(&json!({ "network": { "hostname": "new" } }));
    let files = computer.files();
    let root = computer.root.path();
    computer.state().back_up(root).unwrap();
    let stop = forget_in(root, &[]).unwrap_err();
    assert_eq!(stop.reason, Reason::NeedsConfirmation);
    assert!(State::read(root).unwrap().is_some());
    forget_in(root, &["--yes"]).unwrap();
    assert_eq!(State::read(root).unwrap(), None);
    assert_eq!(computer.files(), files);
    assert!(!root.join(BACKUPS).exists());
    assert_eq!(
        code(&forget_in(root, &["--yes"]).unwrap_err()),
        "not_managed"
    );
}

const ASAHI: &str = "NAME=\"Fedora Linux Asahi Remix\"\nID=fedora-asahi-remix\nID_LIKE=fedora\n";

/// Returns a computer that Asahi's installer just set up, with the system as `apply` sees it.
fn asahi() -> Computer {
    let computer = Computer::new(&json!({}));
    fs::remove_file(computer.root.path().join("var/lib/tuxsculpt/state.json")).unwrap();
    fs::write(computer.root.path().join("etc/os-release"), ASAHI).unwrap();
    computer
}

fn fedora(changes: &Value) -> Config {
    // Without a password, nothing has to be typed.
    let users = json!([{ "name": "ana", "admin": true }]);
    let mut setup = json!({ "distro": { "name": "fedora" }, "users": { "accounts": users } });
    json_patch::merge(&mut setup, changes);
    config(&setup)
}

fn on_mac(computer: &Computer, state: State, is_new: bool) -> Managed<'_> {
    Managed {
        root: computer.root.path().to_owned(),
        runner: computer,
        cancel: Cancel::default(),
        hardware: Some(apple_silicon()),
        today: TODAY,
        state,
        is_new,
        check: |_, _, _| Ok(Vec::new()),
        look_up: |_| None,
    }
}

#[test]
fn only_a_system_from_asahi_is_taken_over() {
    let computer = asahi();
    let root = computer.root.path();
    let config = fedora(&json!({}));
    let mac = apple_silicon();
    assert!(has_asahi(root) && taken_over(&config, &mac).is_some());

    let mut pc = mac.clone();
    pc.product = Some("Example PC".to_owned());
    assert!(taken_over(&config, &pc).is_none());
    // Another Linux on the same Mac.
    fs::write(root.join("etc/os-release"), "ID=debian\nID_LIKE=\n").unwrap();
    assert!(!has_asahi(root));
}

#[test]
fn the_first_setup_after_asahi_can_be_continued_and_undone() {
    let computer = asahi();
    let config = fedora(&json!({ "network": { "hostname": "mac" } }));
    let state = taken_over(&config, &apple_silicon()).unwrap();
    let first = Request {
        config: Some(&config),
        ..request(&NO_SECRETS)
    };
    *computer.broken.borrow_mut() = Some("etc/hostname");
    let stop = on_mac(&computer, state, true).apply(&first).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed, "{:#?}", stop.problems);

    // The next command finds what the first one started from.
    *computer.broken.borrow_mut() = None;
    let saved = || State::read(computer.root.path()).unwrap().unwrap();
    let resumed = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    let changed = on_mac(&computer, saved(), false).apply(&resumed).unwrap();
    assert!(changed.unwrap().did_change);
    assert_eq!(computer.files()["etc/hostname"], "mac\n");
    assert_eq!(saved().changes, [1]);

    let undo = request(&NO_SECRETS);
    on_mac(&computer, saved(), false).undo(None, &undo).unwrap();
    assert!(!computer.files().contains_key("etc/hostname"));
}

fn with_key(git: &Value) -> Value {
    let mut setup = json!({
        "users": { "accounts": [{ "name": "me", "admin": true, "password": { "secret": "login" } }] },
        "apps": { "git": {
            "user": "me", "name": "Me", "email": "me@example.com", "ssh_key": "generate",
            "ssh_key_passphrase": { "secret": "git_key" },
        } },
    });
    json_patch::merge(&mut setup["apps"]["git"], git);
    setup
}

fn made_a_key(computer: &Computer) -> bool {
    let lines = computer.lines.borrow();
    lines.iter().any(|line| line.contains("ssh-keygen"))
}

#[test]
fn a_change_of_other_git_settings_only_reports_a_missing_key() {
    for passphrase in [json!({ "secret": "git_key" }), json!("none")] {
        let old = with_key(&json!({ "ssh_key_passphrase": passphrase }));
        let new = with_key(&json!({ "ssh_key_passphrase": passphrase, "editor": "nvim" }));
        for is_missing in [true, false] {
            let computer = Computer::new(&old);
            if !is_missing {
                fs::create_dir_all(computer.root.path().join(".ssh")).unwrap();
                fs::write(computer.root.path().join(".ssh/id_ed25519"), "").unwrap();
            }
            let changed = computer.apply(&new);
            assert_eq!(changed.git.unwrap().ssh_key_missing, is_missing);
            assert!(!made_a_key(&computer));
        }
    }
}

#[test]
fn a_change_of_the_key_creates_it_and_undoing_does_not() {
    let unprotected = json!({ "ssh_key_passphrase": "none" });
    let without = with_key(&json!({ "ssh_key": "none", "ssh_key_passphrase": null }));
    let computer = Computer::new(&without);
    computer.apply(&with_key(&unprotected));
    assert!(made_a_key(&computer));

    let computer = Computer::new(&with_key(&unprotected));
    computer.apply(&without);
    let undone = computer.undo(None).unwrap();
    assert!(undone.git.unwrap().ssh_key_missing);
    assert!(!made_a_key(&computer));
}

#[test]
fn a_continued_change_still_creates_the_key() {
    let computer = Computer::new(&with_key(
        &json!({ "ssh_key": "none", "ssh_key_passphrase": null }),
    ));
    computer.broken.replace(Some("ssh-keygen"));
    let new = with_key(&json!({ "ssh_key_passphrase": "none" }));
    computer.try_apply(&new).unwrap_err();
    computer.broken.replace(None);
    computer.lines.borrow_mut().clear();
    let resume = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    computer.managed().apply(&resume).unwrap();
    assert!(made_a_key(&computer));
}

#[test]
fn a_kernel_is_compiled_again_with_the_same_or_another_version() {
    let kernel = json!({ "kernel": { "build": "source", "version": "7.3.11", "jobs": 2 } });
    let computer = Computer::new(&kernel);
    for version in [None, Some("7.3.12")] {
        let plan = computer.managed().plan_rebuild(version).unwrap();
        let step = |id: &str| plan.steps.iter().position(|step| step.id == id);
        assert!(step("kernel.build").unwrap() < step("boot.install").unwrap());
        assert_eq!(step("system.remove"), None);
        assert_eq!(step("system.packages"), None);
        let compiles = &plan.steps[step("kernel.build").unwrap()];
        let version = version.unwrap_or("7.3.11");
        assert_eq!(compiles.description, format!("Compile Linux {version}"));
    }
    let stop = computer.managed().plan_rebuild(Some("5.4")).unwrap_err();
    assert_eq!(code(&stop), "invalid_version");

    let stop = Computer::new(&json!({}))
        .managed()
        .plan_rebuild(None)
        .unwrap_err();
    assert_eq!(code(&stop), "no_compiled_kernel");
}

#[test]
fn a_rebuild_needs_consent_and_is_recorded_with_its_version() {
    let kernel = json!({ "kernel": { "build": "source", "version": "7.3.11" } });
    let computer = Computer::new(&kernel);
    let unasked = Request {
        agreed: Vec::new(),
        ..request(&NO_SECRETS)
    };
    let stop = computer
        .managed()
        .rebuild(Some("7.3.12"), &unasked)
        .unwrap_err();
    assert_eq!(code(&stop), "needs_confirmation");

    // The pretended compiler makes nothing, which stops the change.
    let agreed = request(&NO_SECRETS);
    let stop = computer
        .managed()
        .rebuild(Some("7.3.12"), &agreed)
        .unwrap_err();
    assert!(stop.log.is_some(), "{stop:#?}");
    let (record, _) = computer.managed().unfinished().unwrap().unwrap();
    let version = |state: &State| state.config().kernel.clone().unwrap().version;
    assert_eq!(version(&record.interrupted()).as_deref(), Some("7.3.12"));
    assert_eq!(version(&record.into_before()).as_deref(), Some("7.3.11"));
}

/// Makes it look like an older `tuxsculpt` installed this system, whose catalog had the app `vlc` as
/// the package `old-vlc`. Returns the state's text.
fn age(computer: &Computer) -> String {
    let file = computer.root.path().join(&STATE_FILE[1..]);
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    state["catalog_version"] = json!(CATALOG_VERSION - 1);
    state["version"] = json!("0.9.0");
    let steps = state["steps"].to_string().replace("\"vlc\"", "\"old-vlc\"");
    state["steps"] = serde_json::from_str(&steps).unwrap();
    let text = state.to_string();
    fs::write(file, &text).unwrap();
    let mut packages = computer.packages.borrow_mut();
    if packages.remove("vlc") {
        packages.insert("old-vlc".to_owned());
    }
    text
}

fn state_text(computer: &Computer) -> String {
    fs::read_to_string(computer.root.path().join(&STATE_FILE[1..])).unwrap()
}

fn backup(computer: &Computer) -> Option<String> {
    let folder = computer.root.path().join("var/lib/tuxsculpt/backups");
    fs::read_to_string(folder.join("state.0.9.0.json")).ok()
}

#[test]
fn a_system_from_an_older_catalog_only_changes_after_its_migration() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = age(&computer);
    let stop = computer.try_apply(&apps(&["mpv"])).unwrap_err();
    assert_eq!(
        (stop.reason, code(&stop)),
        (Reason::NeedsMigration, "needs_migration")
    );
    let stop = computer.managed().into_planner().err().unwrap();
    assert_eq!(code(&stop), "needs_migration");
    let stop = computer
        .managed()
        .plan(&config(&apps(&["mpv"])))
        .unwrap_err();
    assert_eq!(code(&stop), "needs_migration");
    let stop = computer.managed().plan_rebuild(None).unwrap_err();
    assert_eq!(code(&stop), "needs_migration");
    assert!(computer.managed().status().unwrap().needs_migration);
    assert_eq!(state_text(&computer), before);
}

#[test]
fn a_migration_replaces_packages_and_can_be_undone() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = age(&computer);
    let plan = computer.managed().plan_migration(None).unwrap();
    let ids: Vec<_> = plan.steps.iter().map(|step| step.id.as_str()).collect();
    assert!(ids.contains(&"packages.remove"), "{ids:?}");
    assert_eq!(state_text(&computer), before);

    let migrated = computer.managed().migrate(&request(&NO_SECRETS)).unwrap();
    assert!(migrated.did_change && migrated.change == Some(1));
    assert!(computer.has("vlc") && !computer.has("old-vlc"));
    assert!(!computer.managed().status().unwrap().needs_migration);
    assert_eq!(backup(&computer).unwrap(), before);
    computer.apply(&apps(&["vlc", "mpv"]));

    computer.undo(Some(1)).unwrap();
    assert!(computer.has("old-vlc") && !computer.has("vlc") && !computer.has("mpv"));
    assert!(computer.managed().status().unwrap().needs_migration);
}

#[test]
fn a_migration_needs_consent_and_the_plan_that_was_reviewed() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = age(&computer);
    let run = |agreed: Vec<&'static str>, plan_id| {
        let request = Request {
            plan_id,
            agreed,
            ..request(&NO_SECRETS)
        };
        computer.managed().migrate(&request).unwrap_err()
    };
    assert_eq!(run(Vec::new(), None).reason, Reason::NeedsConfirmation);
    assert_eq!(code(&run(vec!["--yes"], Some("other"))), "plan_changed");
    assert_eq!((state_text(&computer), backup(&computer)), (before, None));
}

#[test]
fn a_failed_migration_leaves_the_old_state_and_can_be_continued() {
    let computer = Computer::new(&apps(&["vlc"]));
    let before = age(&computer);
    *computer.broken.borrow_mut() = Some("--sync");
    let stop = computer.managed().migrate(&request(&NO_SECRETS));
    assert_eq!(stop.unwrap_err().reason, Reason::Failed);
    assert_eq!(state_text(&computer), before);

    *computer.broken.borrow_mut() = None;
    let stop = computer.managed().migrate(&request(&NO_SECRETS));
    assert_eq!(code(&stop.unwrap_err()), "unfinished_change");
    let resume = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    computer.managed().apply(&resume).unwrap().unwrap();
    assert!(computer.has("vlc") && !computer.has("old-vlc"));
    assert!(!computer.managed().status().unwrap().needs_migration);
}

/// Only the records change then, so there's nothing to agree to.
#[test]
fn a_migration_without_steps_only_saves_the_records() {
    let computer = Computer::new(&apps(&["mpv"]));
    let before = age(&computer);
    let request = Request {
        agreed: Vec::new(),
        ..request(&NO_SECRETS)
    };
    let migrated = computer.managed().migrate(&request).unwrap();
    assert!(!migrated.did_change && migrated.change.is_none());
    assert!(!computer.state().is_outdated());
    assert_eq!(backup(&computer).unwrap(), before);

    // There's nothing left to do.
    let saved = state_text(&computer);
    assert!(!computer.managed().migrate(&request).unwrap().did_change);
    assert_eq!(state_text(&computer), saved);
}

/// The old catalog planned it, so its packages still have to be replaced.
#[test]
fn a_change_that_an_older_version_started_does_not_replace_the_migration() {
    let computer = Computer::new(&apps(&["vlc"]));
    *computer.broken.borrow_mut() = Some("--sync");
    computer.try_apply(&apps(&["vlc", "mpv"])).unwrap_err();
    *computer.broken.borrow_mut() = None;
    age(&computer);
    let file = Record::folder(computer.root.path(), 1).join("change.json");
    let mut record: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    record["catalog_version"] = json!(CATALOG_VERSION - 1);
    fs::write(file, record.to_string()).unwrap();
    let resume = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    computer.managed().apply(&resume).unwrap().unwrap();
    assert!(computer.managed().status().unwrap().needs_migration);
}

#[test]
fn a_migration_can_use_another_config_when_the_saved_one_is_refused() {
    let computer = Computer::new(&apps(&["vlc"]));
    let file = computer.root.path().join(&STATE_FILE[1..]);
    let old = age(&computer).replace("[\"vlc\"]", "[\"no-such-app\"]");
    fs::write(file, old).unwrap();
    let stop = computer
        .managed()
        .migrate(&request(&NO_SECRETS))
        .unwrap_err();
    assert_eq!(stop.reason, Reason::InvalidConfig);
    let error = stop.problems.iter().find(|problem| problem.is_error());
    let fix = error.unwrap().fix.as_ref().unwrap();
    assert!(fix.contains("tuxsculpt migrate -c"), "{fix}");
    let config = config(&apps(&["vlc"]));
    let request = Request {
        config: Some(&config),
        ..request(&NO_SECRETS)
    };
    computer.managed().migrate(&request).unwrap();
    assert!(computer.has("vlc") && !computer.state().is_outdated());
}

/// Returns a computer with a release of another distro. It answers Arch's commands too, which the
/// other distros don't use.
fn with_release(distro: &str, release: &str, changes: &Value) -> Computer {
    let mut setup = json!({ "distro": { "name": distro, "release": release } });
    json_patch::merge(&mut setup, changes);
    let mut computer = Computer::new(&setup);
    computer.has_disk = true;
    computer.start_release(distro, release);
    computer
}

impl Computer {
    /// Makes the system say which release it is.
    fn start_release(&self, distro: &str, release: &str) {
        let text = format!("ID={distro}\nVERSION_ID=\"{release}\"\n");
        fs::write(self.root.path().join("etc/os-release"), text).unwrap();
    }

    fn upgrade(&self, release: Option<&str>) -> Result<Changed, Stop> {
        self.managed().upgrade(release, &request(&NO_SECRETS))
    }

    fn resume(&self) -> Result<Changed, Stop> {
        let resume = Request {
            resume: true,
            ..request(&NO_SECRETS)
        };
        self.managed().apply(&resume).map(Option::unwrap)
    }

    fn ran(&self, text: &str) -> bool {
        self.lines.borrow().iter().any(|line| line.contains(text))
    }

    fn release(&self) -> String {
        self.state()
            .config()
            .distro
            .clone()
            .unwrap()
            .release
            .unwrap()
    }
}

/// On Debian, the pretended upgrade never changes the release, unless a test does.
#[test]
fn an_upgrade_that_changes_nothing_is_a_failure() {
    let computer = with_release("debian", "12", &json!({}));
    let stop = computer.upgrade(None).unwrap_err();
    assert_eq!(code(&stop), "upgrade_not_installed");
    assert!(computer.ran("full-upgrade --yes"));
    assert_eq!(computer.release(), "12");

    computer.start_release("debian", "13");
    computer.resume().unwrap();
    assert_eq!(computer.release(), "13");
    let sources = "etc/apt/sources.list.d/debian.sources";
    assert!(computer.files()[sources].contains("Suites: trixie trixie-updates\n"));

    // The repos belong to the system, so the next change keeps them.
    computer.apply(&json!({
        "distro": { "name": "debian", "release": "13" }, "network": { "hostname": "new" },
    }));
    assert!(computer.files().contains_key(sources));
}

#[test]
fn an_upgrade_is_only_undone_while_the_packages_are_the_old_ones() {
    let computer = with_release("debian", "12", &json!({}));
    let sources = computer
        .root
        .path()
        .join("etc/apt/sources.list.d/debian.sources");
    fs::create_dir_all(sources.parent().unwrap()).unwrap();
    fs::write(&sources, "Suites: bookworm\n").unwrap();
    *computer.broken.borrow_mut() = Some("non-free-firmware");
    computer.upgrade(None).unwrap_err();
    assert!(fs::read_to_string(&sources).unwrap().contains("trixie"));
    *computer.broken.borrow_mut() = None;
    computer.undo(None).unwrap();
    assert_eq!(fs::read_to_string(&sources).unwrap(), "Suites: bookworm\n");
    assert_eq!(computer.release(), "12");

    // Once it started, nothing says which packages are new.
    computer.upgrade(None).unwrap_err();
    let stop = computer.undo(None).unwrap_err();
    assert_eq!(code(&stop), "needs_snapshot");
    let fix = stop.problems[0].fix.as_ref().unwrap();
    assert!(fix.contains("--resume"), "{fix}");
    computer.start_release("debian", "13");
    computer.resume().unwrap();
    assert_eq!(code(&computer.undo(None).unwrap_err()), "needs_snapshot");
}

#[test]
fn fedora_finishes_its_upgrade_after_a_restart() {
    let computer = with_release("fedora", "44", &json!({}));
    let ready = computer.upgrade(None).unwrap();
    assert!(ready.reboot_required);
    assert!(computer.ran("dnf offline reboot") && !computer.ran("grub"));
    assert_eq!(computer.release(), "44");
    assert!(computer.managed().status().unwrap().unfinished.is_some());

    // Nothing was installed, for example because it's still the same start.
    computer.lines.borrow_mut().clear();
    assert!(computer.resume().unwrap().reboot_required);
    assert!(computer.ran("dnf offline reboot"));

    computer.start_release("fedora", "45");
    let done = computer.resume().unwrap();
    assert!(!done.reboot_required);
    assert_eq!(computer.release(), "45");
    assert_eq!(code(&computer.undo(None).unwrap_err()), "needs_snapshot");
}

#[test]
fn an_upgrade_that_waits_for_a_restart_can_be_cancelled() {
    let computer = with_release("fedora", "44", &json!({}));
    computer.upgrade(None).unwrap();
    computer.undo(None).unwrap();
    assert!(computer.ran("dnf offline clean"));
    assert_eq!(computer.release(), "44");
    assert_eq!(computer.managed().status().unwrap().unfinished, None);
}

#[test]
fn arch_updates_every_package() {
    let computer = Computer::new(&json!({ "network": { "manager": "networkmanager" } }));
    let updated = computer.upgrade(None).unwrap();
    assert!(updated.did_change && !updated.reboot_required);
    assert!(computer.ran("pacman --sync --sysupgrade"));
    let planned = computer.managed().plan_undo(None).unwrap();
    let warnings: Vec<_> = planned.warnings.iter().map(|found| found.code).collect();
    assert_eq!(warnings, ["packages_stay_new"]);
    // The result says it too, because not everyone looks at the plan first.
    let undone = computer.undo(None).unwrap();
    assert_eq!(undone.warnings, planned.warnings);
    assert_eq!(computer.state().changes, [0; 0]);
}

#[test]
fn a_system_with_the_newest_release_stays_as_it_is() {
    let computer = with_release("debian", "13", &json!({}));
    let unasked = Request {
        agreed: Vec::new(),
        ..request(&NO_SECRETS)
    };
    let changed = computer.managed().upgrade(None, &unasked).unwrap();
    assert!(!changed.did_change);
    let plan = computer.managed().plan_upgrade(None).unwrap();
    assert_eq!(plan.steps, []);
}

#[test]
fn an_upgrade_is_undone_from_its_snapshot_after_the_old_release_ended() {
    let computer = with_release("debian", "12", &with_snapshots(&[]));
    computer.packages.borrow_mut().insert("snapper".to_owned());
    computer.upgrade(None).unwrap_err();
    computer.start_release("debian", "13");
    computer.resume().unwrap();
    let record = Record::read(computer.root.path(), 1).unwrap();
    for number in [record.snapshot.unwrap(), record.snapshot_after.unwrap()] {
        let folder = format!(".snapshots/{number}/snapshot");
        fs::create_dir_all(computer.root.path().join(folder)).unwrap();
    }

    // The copy of /boot from before the change, and the system's own.
    fs::create_dir_all(
        computer
            .root
            .path()
            .join("var/lib/tuxsculpt/changes/1/boot"),
    )
    .unwrap();
    fs::create_dir_all(computer.root.path().join("boot")).unwrap();

    let later = Managed {
        today: jiff::civil::date(2028, 7, 1),
        ..computer.managed()
    };
    let undone = later.undo(None, &request(&NO_SECRETS)).unwrap();
    assert!(undone.did_change);
    assert_eq!(computer.release(), "12");
}

/// Its release may have ended, and then nothing else could be installed for the migration.
#[test]
fn an_upgrade_includes_the_migration() {
    let computer = with_release("debian", "12", &json!({}));
    age(&computer);
    computer.upgrade(None).unwrap_err();
    computer.start_release("debian", "13");
    computer.resume().unwrap();
    assert!(!computer.managed().status().unwrap().needs_migration);
    assert!(backup(&computer).is_some());
}

/// Otherwise a disk that the upgrade filled would keep it from being finished.
#[test]
fn a_continued_upgrade_only_checks_what_is_left() {
    let computer = with_release("fedora", "44", &json!({}));
    let resume = Request {
        resume: true,
        ..request(&NO_SECRETS)
    };
    let full = || Managed {
        check: |_, plan, _| {
            let mut actions = plan.steps.iter().map(|step| &step.action);
            let is_upgrade = actions.any(|action| matches!(action, Action::PrepareUpgrade { .. }));
            let problem = Diagnostic::general("not_enough_free_space", "Full.".to_owned());
            Ok(is_upgrade.then_some(problem).into_iter().collect())
        },
        ..computer.managed()
    };
    let stop = full().upgrade(None, &request(&NO_SECRETS)).unwrap_err();
    assert_eq!(code(&stop), "not_enough_free_space");
    computer.upgrade(None).unwrap();
    // The upgrade has to be prepared again when the restart didn't install it.
    let stop = full().apply(&resume).unwrap_err();
    assert_eq!(code(&stop), "not_enough_free_space");
    computer.start_release("fedora", "45");
    full().apply(&resume).unwrap().unwrap();
    assert_eq!(computer.release(), "45");
}

/// Only an upgrade is possible then, and one that can't be prepared must not block every other.
#[test]
fn an_upgrade_from_a_release_that_ended_can_be_undone_before_it_starts() {
    let computer = with_release("debian", "12", &json!({}));
    let later = || Managed {
        today: jiff::civil::date(2028, 7, 1),
        ..computer.managed()
    };
    *computer.broken.borrow_mut() = Some("--download-only");
    let stop = later().upgrade(None, &request(&NO_SECRETS)).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed);
    *computer.broken.borrow_mut() = None;
    later().undo(None, &request(&NO_SECRETS)).unwrap();
    assert_eq!(computer.release(), "12");
    assert_eq!(later().status().unwrap().unfinished, None);
}

const UBUNTU_SOURCES: &str = "etc/apt/sources.list.d/ubuntu.sources";

/// Returns an Ubuntu whose own repos are at `mirror`.
fn ended_ubuntu(changes: &Value, mirror: &str) -> Computer {
    let mut setup = json!({ "distro": { "allow_unsupported": true } });
    json_patch::merge(&mut setup, changes);
    let computer = with_release("ubuntu", "25.10", &setup);
    let file = computer.root.path().join(UBUNTU_SOURCES);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("URIs: {mirror}\nSuites: questing\n")).unwrap();
    computer
}

const HAS_MOVED: LookUp =
    |address| Some(address == "https://old-releases.ubuntu.com/ubuntu/dists/questing/InRelease");

#[test]
fn an_old_ubuntu_is_updated_from_where_its_packages_moved() {
    let computer = ended_ubuntu(&json!({}), "http://archive.ubuntu.com/ubuntu");
    let before = computer.files();
    let upgrade = |look_up: LookUp| {
        // The step after the updates.
        *computer.broken.borrow_mut() = Some("--check-dist-upgrade-only");
        let managed = Managed {
            look_up,
            ..computer.managed()
        };
        managed.upgrade(None, &request(&NO_SECRETS)).unwrap_err();
        *computer.broken.borrow_mut() = None;
        computer.files()[UBUNTU_SOURCES].clone()
    };
    // Ubuntu moves a release months after its end, and a server may not answer.
    for look_up in [|_: &str| Some(false), |_: &str| None] {
        assert_eq!(upgrade(look_up), before[UBUNTU_SOURCES]);
        computer.undo(None).unwrap();
    }
    let sources = upgrade(HAS_MOVED);
    let old = "URIs: https://old-releases.ubuntu.com/ubuntu\nSuites: questing";
    assert!(
        sources.contains(&format!("{old} questing-updates\n")),
        "{sources}"
    );
    assert!(sources.contains(&format!("{old}-security\n")), "{sources}");
    computer.undo(None).unwrap();
    assert_eq!(computer.files()[UBUNTU_SOURCES], before[UBUNTU_SOURCES]);

    upgrade(HAS_MOVED);
    computer.start_release("ubuntu", "26.04");
    computer.resume().unwrap();
    let sources = &computer.files()[UBUNTU_SOURCES];
    assert!(
        sources.contains("resolute") && !sources.contains("old-releases"),
        "{sources}"
    );
}

/// Nothing says whether they still have it, and the config can't change on a release that ended.
#[test]
fn chosen_mirrors_have_to_be_replaced_by_hand_when_a_release_moved() {
    let mirrors = json!({ "distro": { "mirrors": ["https://mirror.example/ubuntu"] } });
    let computer = ended_ubuntu(&mirrors, "https://mirror.example/ubuntu");
    let managed = || Managed {
        look_up: HAS_MOVED,
        ..computer.managed()
    };
    let stop = managed().upgrade(None, &request(&NO_SECRETS)).unwrap_err();
    assert_eq!(
        (code(&stop), &stop.reason),
        ("release_moved", &Reason::NotReady)
    );
    assert!(
        stop.problems[0]
            .fix
            .as_ref()
            .unwrap()
            .contains(UBUNTU_SOURCES)
    );
    assert!(!Record::folder(computer.root.path(), 1).exists());

    let by_hand = "URIs: https://old-releases.ubuntu.com/ubuntu\nSuites: questing\n";
    fs::write(computer.root.path().join(UBUNTU_SOURCES), by_hand).unwrap();
    *computer.broken.borrow_mut() = Some("--check-dist-upgrade-only");
    let stop = managed().upgrade(None, &request(&NO_SECRETS)).unwrap_err();
    assert_eq!(stop.reason, Reason::Failed);
    assert_eq!(computer.files()[UBUNTU_SOURCES], by_hand);
}

/// Returns a computer that had Docker's repo, whose file stays without it in the config.
fn with_dropped_repo(distro: &str, release: &str) -> Computer {
    let setup = json!({ "distro": { "name": distro, "release": release } });
    let computer = with_release(distro, release, &json!({}));
    let mut with_repo = setup.clone();
    with_repo["package_management"] = json!({ "third_party_repos": ["docker"] });
    computer.apply(&with_repo);
    computer.apply(&setup);
    computer
}

const DOCKER_SOURCES: &str = "etc/apt/sources.list.d/tuxsculpt-docker.sources";

#[test]
fn a_repo_that_the_config_dropped_is_upgraded_too() {
    let computer = with_dropped_repo("debian", "12");
    assert!(computer.files()[DOCKER_SOURCES].contains("Suites: bookworm\n"));
    computer.upgrade(None).unwrap_err();
    computer.start_release("debian", "13");
    assert_eq!(computer.resume().unwrap().turned_off_repos, [""; 0]);
    let sources = &computer.files()[DOCKER_SOURCES];
    assert!(
        sources.contains("Suites: trixie\n") && !sources.contains("Enabled"),
        "{sources}"
    );
}

#[test]
fn a_dropped_repo_without_the_new_release_is_turned_off() {
    for (distro, old, new, file, off) in [
        (
            "debian",
            "12",
            "13",
            DOCKER_SOURCES,
            "\nEnabled: no\nTypes: deb\n",
        ),
        (
            "ubuntu",
            "24.04",
            "26.04",
            DOCKER_SOURCES,
            "\nEnabled: no\nTypes: deb\n",
        ),
        (
            "fedora",
            "44",
            "45",
            "etc/yum.repos.d/tuxsculpt-docker.repo",
            "\nenabled=0\n",
        ),
    ] {
        let computer = with_dropped_repo(distro, old);
        let before = computer.files()[file].clone();
        let gone = || Managed {
            look_up: |_| Some(false),
            ..computer.managed()
        };
        // Before the distro's own tool runs, which would fail because of it.
        *computer.broken.borrow_mut() = Some(match distro {
            "debian" => "--download-only",
            "ubuntu" => "--check-dist-upgrade-only",
            _ => "system-upgrade download",
        });
        if distro == "debian" {
            // Its updates download too, so stop later.
            *computer.broken.borrow_mut() = Some("--without-new-pkgs");
        }
        gone().upgrade(None, &request(&NO_SECRETS)).unwrap_err();
        assert!(computer.files()[file].contains(off), "{distro}");
        *computer.broken.borrow_mut() = None;
        if distro != "debian" {
            computer.undo(None).unwrap();
            assert_eq!(computer.files()[file], before, "{distro}");
            let _ = gone().upgrade(None, &request(&NO_SECRETS));
        }
        computer.start_release(distro, new);
        let done = computer.resume().unwrap();
        assert_eq!(done.turned_off_repos, ["docker"], "{distro}");
        let text = &computer.files()[file];
        assert_eq!(text.matches(off).count(), 1, "{text}");
        // It was turned off already, so the next upgrade leaves it alone.
        assert_eq!(
            repos_in_use(&computer.state(), computer.root.path()),
            BTreeSet::new()
        );
    }
}
