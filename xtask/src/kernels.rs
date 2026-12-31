//! Installs systems that compile their kernel in virtual machines, and checks that they start it,
//! and that the distro's own kernel is still in the menu.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    e2e::{
        AGREE, LABEL, PASSWORD, USER, build, folder, is_unmounted, new_disk, prepare, secrets,
        share_login, step, write,
    },
    manage::build_for_alpine,
    vm::{CONSOLE_PARAMETERS, Firmware, Setup, Vm},
};

const LIVE: &str = "live-kernels";
const DISK_BYTES: u64 = 40 << 30;
const MEMORY: &str = "4G";
const VERSION: &str = "7.3.11";
/// What the kernel is compiled as afterwards, on the systems that do.
const OTHER_VERSION: &str = "6.18.71";
/// Where the shared folder is on an installed system.
const TOOLS: &str = "/mnt/shared";
/// Without debug information, compiling takes less than half as long.
const FRAGMENT: &str = "CONFIG_DEBUG_INFO_NONE=y\nCONFIG_IKCONFIG=y\nCONFIG_IKCONFIG_PROC=y\n";
/// The kernel says this while it starts.
const PATCH: &str = r#"--- /dev/null
+++ b/lib/planted.c
@@ -0,0 +1,10 @@
+// SPDX-License-Identifier: GPL-2.0
+#include <linux/init.h>
+#include <linux/printk.h>
+
+static int __init planted(void)
+{
+	pr_info("planted patch\n");
+	return 0;
+}
+late_initcall(planted);
--- a/lib/Makefile
+++ b/lib/Makefile
@@ -1,4 +1,5 @@
 # SPDX-License-Identifier: GPL-2.0
+obj-y += planted.o
 #
 # Makefile for some libs needed in the kernel.
 #
"#;

struct System {
    name: &'static str,
    distro: &'static str,
    base: &'static str,
    filesystem: &'static str,
    loader: &'static str,
    /// The files with the boot menu, which list the distro's own kernel too.
    menu: &'static str,
    /// What that kernel is called there.
    fallback: &'static str,
    /// Compiles another version on the installed system, and then goes back to the distro's kernel.
    changes: bool,
}

const SYSTEMS: [System; 7] = [
    System {
        name: "kernel-arch",
        distro: "arch",
        base: "localmodconfig",
        filesystem: "btrfs",
        loader: "systemd-boot",
        menu: "/boot/loader/entries",
        fallback: "linux /vmlinuz-linux-lts$",
        changes: true,
    },
    System {
        name: "kernel-debian",
        distro: "debian",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "grub",
        menu: "/boot/grub/grub.cfg",
        fallback: "vmlinuz-[^ ]*-amd64 ",
        changes: false,
    },
    System {
        name: "kernel-ubuntu",
        distro: "ubuntu",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "grub",
        menu: "/boot/grub/grub.cfg",
        fallback: "vmlinuz-[^ ]*-generic ",
        changes: false,
    },
    System {
        name: "kernel-fedora",
        distro: "fedora",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "grub",
        menu: "/boot/loader/entries",
        fallback: "vmlinuz-[^ ]*\\.fc[0-9]",
        changes: false,
    },
    System {
        name: "kernel-alpine",
        distro: "alpine",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "grub",
        menu: "/boot/grub/grub.cfg",
        fallback: "vmlinuz-lts ",
        changes: false,
    },
    System {
        name: "kernel-gentoo",
        distro: "gentoo",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "grub",
        menu: "/boot/grub/grub.cfg",
        fallback: "vmlinuz-[^ ]*-gentoo-dist-bin ",
        changes: true,
    },
    System {
        name: "kernel-gentoo-boot",
        distro: "gentoo",
        base: "localmodconfig",
        filesystem: "ext4",
        loader: "systemd-boot",
        menu: "/boot/efi/loader/entries",
        fallback: "linux .*-gentoo-dist-bin/",
        changes: true,
    },
];

impl System {
    /// Returns the distro's own kernel to go back to, and a part of its name.
    fn own_kernel(&self) -> (Value, &'static str) {
        if self.distro == "gentoo" {
            return (json!({ "build": "precompiled" }), "gentoo-dist");
        }
        (json!({ "build": "precompiled", "variant": "lts" }), "lts")
    }

    fn config(&self) -> Value {
        // Alpine's own shell doesn't tell the console when it's ready.
        let shell = (self.distro == "alpine").then_some("bash");
        json!({
            "distro": { "name": self.distro },
            "init": (self.name == "kernel-gentoo-boot").then_some("systemd"),
            "gentoo": (self.distro == "gentoo").then(|| json!({
                "accept_licenses": ["@BINARY-REDISTRIBUTABLE"],
            })),
            "disk": {
                "target": format!("/dev/disk/by-id/virtio-{}", self.name),
                "filesystem": self.filesystem,
                "swap": { "type": "zram" },
            },
            "kernel": {
                "build": "source",
                "version": VERSION,
                "config": { "base": self.base, "fragments": ["./planted.config"] },
                "patches": ["./*.patch"],
            },
            "boot": {
                "loader": self.loader,
                "timeout_seconds": 1,
                "kernel_parameters": CONSOLE_PARAMETERS,
            },
            "locale": { "language": "en_US", "timezone": "UTC" },
            "network": { "hostname": "planted-host", "manager": "networkmanager" },
            "users": { "accounts": [{
                "name": USER,
                "admin": true,
                "password": { "secret": "e2e_user" },
                "login_shell": shell,
            }] },
        })
    }
}

/// Refuses a misspelled name, which would otherwise check nothing and report success.
fn chosen(names: &[&str]) -> Result<Vec<&'static System>, String> {
    let is_known = |name: &str| SYSTEMS.iter().any(|system| system.name == name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        return Err(format!("There's no system named \"{name}\"."));
    }
    let is_chosen = |system: &&System| names.is_empty() || names.contains(&system.name);
    Ok(SYSTEMS.iter().filter(is_chosen).collect())
}

/// Creates the folder that the machines see. Other runs have their own, because a machine that's
/// running can't see its files change.
fn share(root: &Path, systems: &[&System]) -> Result<PathBuf, String> {
    let names: Vec<_> = systems.iter().map(|system| system.name).collect();
    let shared = root.join(format!("shared-{}", names.join("-")));
    fs::create_dir_all(&shared).map_err(|error| format!("Couldn't create a folder: {error}."))?;
    build(&shared)?;
    if systems.iter().any(|system| system.distro == "alpine") {
        build_for_alpine(&shared)?;
    }
    share_login(&shared)?;
    write(&shared.join("planted.config"), FRAGMENT)?;
    write(&shared.join("planted.patch"), PATCH)?;
    for system in systems {
        let config = format!("{:#}\n", system.config());
        write(&shared.join(format!("{}.json", system.name)), &config)?;
    }
    Ok(shared)
}

/// Installs the systems in `names`, or all of them, and checks them.
pub(crate) fn run(iso: &Path, names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, &systems)?;
    for system in systems {
        install(&root, iso, &shared, system)?;
        starts(&root, &shared, system)?;
    }
    Ok("Every compiled kernel works.".to_owned())
}

/// Starts the systems that the last run installed, and checks them.
pub(crate) fn check(names: &[&str]) -> Result<String, String> {
    let systems = chosen(names)?;
    let root = folder();
    let shared = share(&root, &systems)?;
    for system in systems {
        starts(&root, &shared, system)?;
    }
    Ok("Every compiled kernel works.".to_owned())
}

fn machine(root: &Path, shared: &Path, system: &System, iso: Option<&Path>) -> Result<Vm, String> {
    let live = format!("{LIVE}-{}", system.name);
    let start = format!("start-{}", system.name);
    Vm::start(
        root,
        &Setup {
            name: if iso.is_some() { &live } else { &start },
            firmware: Firmware::Uefi,
            same_computer_as: iso.is_none().then_some(&live),
            iso,
            network_start: None,
            shared: Some((shared, LABEL)),
            usb_stick: None,
            usb_disk: None,
            has_sata: false,
            disks: &[root.join(format!("{}.img", system.name))],
            has_graphics: false,
            saves_traffic: false,
            memory: MEMORY,
        },
    )
}

/// Runs a command that compiles a kernel, which can take longer than others may.
fn compile(vm: &mut Vm, command: &str) -> Result<(), String> {
    vm.begin(command)?;
    match vm.finish(Duration::from_hours(3))? {
        (0, _) => Ok(()),
        (code, output) => Err(format!("\"{command}\" returned {code}:\n{output}")),
    }
}

fn install(root: &Path, iso: &Path, shared: &Path, system: &System) -> Result<(), String> {
    let name = system.name;
    step(&format!("Installing: {name}"));
    new_disk(&root.join(format!("{name}.img")), DISK_BYTES)?;
    let mut live = machine(root, shared, system, Some(iso))?;
    live.log_in("root", None)?;
    prepare(&mut live)?;
    // The debug build takes much of the live system's space in memory, and tools need some too.
    live.run("mount -o remount,size=2G /run/archiso/cowspace")?;
    live.run("cp shared/planted.* .")?;
    let result = compile(
        &mut live,
        &format!(
            "{} tuxsculpt apply -c {name}.json {AGREE} --auto-install-tools",
            secrets()
        ),
    );
    if result.is_err()
        && let Ok(log) = live.run("tail -c 6000 /run/tuxsculpt/tuxsculpt.log")
    {
        step(&log);
    }
    result?;
    is_unmounted(&mut live)?;
    live.power_off()
}

/// Gives `sudo` the password, which it forgets after a few minutes.
pub(crate) fn unlock_sudo(vm: &mut Vm) -> Result<(), String> {
    vm.run(&format!("echo {PASSWORD} | sudo -S true"))
        .map(|_| ())
}

/// Starts an installed system and signs in, with administrator access and the shared folder.
fn signs_in(root: &Path, shared: &Path, system: &System) -> Result<Vm, String> {
    let mut vm = machine(root, shared, system, None)?;
    vm.log_in(USER, Some(PASSWORD))?;
    unlock_sudo(&mut vm)?;
    vm.run(&format!(
        "sudo mkdir -p {TOOLS} && sudo mount -o ro /dev/disk/by-label/{LABEL} {TOOLS}"
    ))?;
    Ok(vm)
}

fn runs(vm: &mut Vm, version: &str) -> Result<(), String> {
    for check in [
        &format!("test \"$(uname -r)\" = {version}-tuxsculpt"),
        "sudo dmesg | grep 'planted patch'",
        "zcat /proc/config.gz | grep CONFIG_DEBUG_INFO_NONE=y",
        // The headers, for compiling modules.
        "test -e /lib/modules/$(uname -r)/build/Makefile",
        "test ! -e /var/lib/tuxsculpt/build",
        "! id tuxsculpt-build",
    ] {
        vm.run(check)?;
    }
    Ok(())
}

fn starts(root: &Path, shared: &Path, system: &System) -> Result<(), String> {
    step(&format!("Checking the installed system: {}", system.name));
    let mut vm = signs_in(root, shared, system)?;
    runs(&mut vm, VERSION)?;
    let System { menu, fallback, .. } = system;
    vm.run(&format!("sudo grep -rE '{fallback}' {menu}"))?;
    let program = if system.distro == "alpine" {
        "tuxsculpt-musl"
    } else {
        "tuxsculpt"
    };
    let tuxsculpt = format!("sudo {TOOLS}/{program}");
    vm.run(&format!(
        "{tuxsculpt} status --json | tee status.json; grep -A 3 '\"files\": \\[\\]' status.json"
    ))?;
    vm.run(&format!("{tuxsculpt} kernel rebuild --dry-run"))?;
    if !system.changes {
        return vm.power_off();
    }

    step(&format!("Compiling Linux {OTHER_VERSION}: {}", system.name));
    // Its files aren't on this system. It uses the copies that the install made.
    compile(
        &mut vm,
        &format!("{tuxsculpt} kernel rebuild --version {OTHER_VERSION} --yes"),
    )?;
    // Turning the machine off needs it.
    unlock_sudo(&mut vm)?;
    vm.power_off()?;
    let mut vm = signs_in(root, shared, system)?;
    runs(&mut vm, OTHER_VERSION)?;
    // systemd-boot's copies are in a folder with this name.
    vm.run(&format!(
        "test -z \"$(sudo find /boot /lib/modules -name '*{VERSION}-tuxsculpt*')\""
    ))?;

    step(&format!(
        "Going back to the distro's kernel: {}",
        system.name
    ));
    // What the repair "fallback-kernel" does.
    let (kernel, name) = system.own_kernel();
    vm.run(&format!(
        "sudo python3 -c \"import json; config = json.load(open('status.json'))['config']; \
         config['kernel'] = json.loads('{}'); print(json.dumps(config))\" > fallback.json",
        kernel.to_string().replace('"', "\\\"")
    ))?;
    vm.run(&format!(
        "{tuxsculpt} apply --mode manage -c fallback.json --yes --allow-risky-changes"
    ))?;
    vm.power_off()?;
    let mut vm = signs_in(root, shared, system)?;
    vm.run(&format!("uname -r | grep {name}"))?;
    vm.run("test -z \"$(sudo find /boot /lib/modules -name '*tuxsculpt*')\"")?;
    vm.power_off()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_name_is_refused() {
        assert!(chosen(&["kernel-arhc"]).is_err());
        assert_eq!(chosen(&["kernel-arch"]).unwrap().len(), 1);
        assert_eq!(chosen(&[]).unwrap().len(), SYSTEMS.len());
    }
}
