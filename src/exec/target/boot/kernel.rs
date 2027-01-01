//! Kernels compiled from source: checks where the source comes from, compiles it as a user of its
//! own, and installs it as a package of the distro.

use std::{
    fs, io,
    path::{Path, PathBuf},
    slice, thread,
};

use sha2::{Digest as _, Sha256};

use crate::{
    config::{
        security::AccessControl,
        storage::Filesystem,
        system::{DistroName, Kernel, KernelBase},
    },
    detect::linux,
    exec::{
        Failure, TARGET,
        command::{Cmd, run_with_retries},
        succeeded,
        target::{builder, chroot::Chroot, distros::gentoo},
    },
    resolve::{Resolved, kernel_jobs},
    text::hex,
};

/// The end of the name of every kernel that `tuxsculpt` compiles, in `uname -r`, the boot menu and its
/// packages.
pub(in crate::exec) const NAME: &str = "tuxsculpt";
/// Where copies of the config's own patches and settings stay, for compiling again without the files
/// that it was installed with.
const KEPT: &str = "/var/lib/tuxsculpt/kernel";
const SOURCE: &str = "/var/lib/tuxsculpt/build/linux";
const ARCHIVE: &str = "/var/lib/tuxsculpt/build/linux.tar.xz";
const SIGNATURE: &str = "/var/lib/tuxsculpt/build/linux.tar.sign";
const KEYRING: &str = "/var/lib/tuxsculpt/build/keys.gpg";
const NEEDED: &str = "/var/lib/tuxsculpt/build/needed.config";
const APPARMOR: &str = "/var/lib/tuxsculpt/build/apparmor.config";
const LOADED: &str = "/var/lib/tuxsculpt/build/loaded-modules";
const PACKAGES: &str = "/var/lib/tuxsculpt/build/packages";
const RECIPE: &str = "/var/lib/tuxsculpt/build/recipe";

/// The keys of Linus Torvalds, Greg Kroah-Hartman and Sasha Levin, who sign every release. Their
/// fingerprints are on <https://www.kernel.org/signature.html>.
const KEYS: &[u8] = include_bytes!("../../../../assets/kernel/keys.gpg");
/// The programs that a user finds by default leave out what's for administrators, like "depmod".
const PATH: &str = "PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
const NEEDED_OPTIONS: &str = include_str!("../../../../assets/kernel/needed.config");
/// Turns on `AppArmor`, and before `SELinux`, which the kernel's defaults have instead. Only 1 of them can
/// run.
const APPARMOR_OPTIONS: &str = "\
CONFIG_AUDIT=y
CONFIG_SECURITY=y
CONFIG_SECURITY_APPARMOR=y
CONFIG_DEFAULT_SECURITY_APPARMOR=y
CONFIG_LSM=\"landlock,lockdown,yama,integrity,apparmor,bpf\"
";
const ALPINE_RECIPE: &str = include_str!("../../../../assets/kernel/APKBUILD");

/// Where the headers are in the folder with what was compiled for Gentoo.
const GENTOO_HEADERS: &str = "/usr/src/headers";
/// The starts of the names of the distros' kernel packages. Their dependencies, such as the program
/// that makes an initramfs, have other names.
const KERNEL_PACKAGES: [&str; 7] = [
    "=sys-kernel/gentoo-kernel",
    "kernel",
    "linux-generic",
    "linux-headers-",
    "linux-image-",
    "linux-lts",
    "linux-modules-",
];

/// Compiling fails for reasons that only the output shows.
const SEE_LOG: &str = "The end of its output is in the log.";

/// Returns whether a kernel, or a package, is one that `tuxsculpt` compiled.
pub(in crate::exec) fn is_own(name: &str) -> bool {
    name.contains(NAME)
}

/// Returns the address of a released version's source code, without the end that says what kind of
/// file it is.
pub(in crate::exec) fn release_url(version: &str) -> String {
    let major = version.split('.').next().unwrap_or_default();
    format!("https://cdn.kernel.org/pub/linux/kernel/v{major}.x/linux-{version}.tar")
}

/// Returns the files on this computer that a path in the config stands for, in order.
pub(in crate::exec) fn matching_files(path: &str) -> Vec<PathBuf> {
    // A name can have the characters of a pattern.
    if Path::new(path).is_file() {
        return vec![PathBuf::from(path)];
    }
    let found = glob::glob(path).into_iter().flatten().flatten();
    found.filter(|file| file.is_file()).collect()
}

/// Returns the paths in the config that lead to files, with their fields.
pub(in crate::exec) fn paths(kernel: &Kernel) -> impl Iterator<Item = (&'static str, &str)> {
    let base = match kernel.base() {
        KernelBase::File(path) => Some(("kernel.config.base", path)),
        _ => None,
    };
    let config = kernel.config.as_ref();
    let fragments = config.and_then(|config| config.fragments.as_ref());
    let fragments = fragments.into_iter().flatten();
    let patches = kernel.patches.iter().flatten();
    base.into_iter()
        .chain(fragments.map(|path| ("kernel.config.fragments", path.as_str())))
        .chain(patches.map(|path| ("kernel.patches", path.as_str())))
}

/// Returns the folder with the copies of what a path in the config stands for.
pub(in crate::exec) fn kept_folder(path: &str) -> String {
    format!("{KEPT}/{}", hex(&Sha256::digest(path)))
}

/// Installs packages of the distro.
type InstallPackages<'a> = &'a dyn Fn(&[String]) -> Result<(), Failure>;

/// Compiles the kernel that the config asks for, and installs it.
pub(in crate::exec::target) fn build(
    chroot: Chroot,
    resolved: &Resolved,
    install_packages: InstallPackages,
) -> Result<(), Failure> {
    let Some(kernel) = resolved.compiled_kernel() else {
        return Ok(());
    };
    let build = Build {
        chroot,
        resolved,
        kernel,
        version: kernel.version.as_deref().unwrap_or_default(),
        jobs: jobs(kernel),
    };
    for (_, path) in paths(kernel) {
        build.keep(path)?;
    }
    builder::create(chroot)?;
    let result = build.run(install_packages);
    // Also after a failure, because it takes a lot of space.
    result.and(builder::remove(chroot))
}

/// Counts for the computer that compiles, which isn't always the one that the system is for.
fn jobs(kernel: &Kernel) -> usize {
    let threads = thread::available_parallelism().map_or(1, usize::from);
    kernel_jobs(kernel, threads, linux::memory(Path::new("/")))
}

struct Build<'a> {
    chroot: Chroot<'a>,
    resolved: &'a Resolved,
    kernel: &'a Kernel,
    version: &'a str,
    jobs: usize,
}

impl Build<'_> {
    fn distro(&self) -> DistroName {
        self.resolved.target.distro
    }

    fn run(&self, install_packages: InstallPackages) -> Result<(), Failure> {
        match self.kernel.repository() {
            Some(repository) => self.clone_source(repository)?,
            None => self.download()?,
        }
        self.patch()?;
        let borrowed = self.borrow_distro_kernel(install_packages)?;
        let result = self.make_and_install();
        // Also after a failure. A continued install would otherwise take it for one that was there
        // before, and keep it.
        result.and(remove_packages(self.chroot, self.distro(), &borrowed))
    }

    /// Compiles the source code, and replaces an earlier kernel with the result.
    fn make_and_install(&self) -> Result<(), Failure> {
        self.configure()?;
        self.compile()?;
        let release = Self::in_source(&[], "cat", ["include/config/kernel.release"]);
        let release = self.chroot.runner.run(&release)?;
        self.install()?;
        let own = own_packages(self.chroot, self.distro())?;
        // Debian's have the version in their names, so an earlier one is still there.
        let is_old = |name: &&String| self.distro().uses_apt() && !name.ends_with(release.trim());
        let old: Vec<_> = own.iter().filter(is_old).cloned().collect();
        remove_packages(self.chroot, self.distro(), &old)
    }

    /// Installs the distro's kernel for its configuration, when the config doesn't want it otherwise.
    /// Returns the packages to remove afterwards. Never the ones that were there before, because this
    /// computer may be running that kernel.
    fn borrow_distro_kernel(
        &self,
        install_packages: InstallPackages,
    ) -> Result<Vec<String>, Failure> {
        let needs_it = matches!(
            self.kernel.base(),
            KernelBase::Distro | KernelBase::Localmodconfig
        );
        if !needs_it || self.kernel.fallback_kernel != Some(false) {
            return Ok(Vec::new());
        }
        let before = installed(self.chroot, self.distro())?;
        install_packages(&[self.distro_package().to_owned()])?;
        let mut added = installed(self.chroot, self.distro())?;
        added.retain(|name| {
            let is_kernel = KERNEL_PACKAGES.iter().any(|start| name.starts_with(start));
            is_kernel && !before.contains(name)
        });
        Ok(added)
    }

    /// Returns the package with the distro's own kernel.
    fn distro_package(&self) -> &'static str {
        match self.distro() {
            DistroName::Arch | DistroName::Alpine => "linux-lts",
            DistroName::Debian => "linux-image-amd64",
            DistroName::Ubuntu => "linux-generic",
            DistroName::Fedora => "kernel",
            DistroName::Gentoo => "sys-kernel/gentoo-kernel-bin",
        }
    }

    /// Copies what a path in the config stands for to the new system. Nothing changes when the files
    /// aren't on this computer anymore.
    fn keep(&self, path: &str) -> Result<(), Failure> {
        let files = matching_files(path);
        if files.is_empty() {
            return Ok(());
        }
        // Before the old copies go, because they're all that's left if a file can't be read.
        let read = |file: PathBuf| {
            let contents = fs::read(&file).map_err(|error| unreadable(&file, &error))?;
            Ok((file, contents))
        };
        let files = files.into_iter().map(read);
        let files = files.collect::<Result<Vec<_>, Failure>>()?;
        let folder = kept_folder(path);
        self.chroot
            .run("rm", ["--recursive", "--force", "--", &folder])?;
        let create = ["--directory", "--mode", "0755", "--", KEPT, &folder];
        self.chroot.run("install", create)?;
        for (index, (file, contents)) in files.into_iter().enumerate() {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            // The kernel's script that merges options splits names at spaces.
            let is_safe = |character: char| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
            };
            let name = name.replace(|character| !is_safe(character), "_");
            // The number keeps their order.
            let copy = format!("{folder}/{index:04}-{name}");
            builder::write(self.chroot, &copy, contents)?;
        }
        Ok(())
    }

    /// Returns the copies that [`Self::keep`] made, in order.
    fn kept(&self, path: &str) -> Result<Vec<String>, Failure> {
        let folder = kept_folder(path);
        let find = Chroot::command("find", [folder.as_str(), "-type", "f"]);
        let mut files = match self.chroot.runner.run(&find) {
            Ok(files) => files.lines().map(str::to_owned).collect(),
            Err(Failure::Problem(_)) => Vec::new(),
            Err(cancelled @ Failure::Cancelled) => return Err(cancelled),
        };
        if files.is_empty() {
            let message = format!("There's no file at {path}.");
            return Err(Failure::in_config("file_not_found", message));
        }
        files.sort_unstable();
        Ok(files)
    }

    /// Returns a command that runs in the folder with the source code. `variables` are the ones that
    /// the packaging of a distro needs.
    fn in_source<'b>(
        variables: &[&'b str],
        program: &'b str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Cmd {
        const VARIABLES: [&str; 5] = [
            PATH,
            // Set but empty, so that the name of a kernel from Git doesn't get a "+".
            "LOCALVERSION=",
            "KBUILD_BUILD_USER=tuxsculpt",
            "KBUILD_BUILD_HOST=localhost",
            // Without it, the modules on Fedora can take several GB.
            "INSTALL_MOD_STRIP=1",
        ];
        let args = VARIABLES
            .into_iter()
            .chain(variables.iter().copied())
            .chain([program])
            .chain(args);
        builder::command(SOURCE, "env", args)
    }

    fn make(&self, target: &str) -> Result<String, Failure> {
        let make = Self::in_source(&[], "make", ["--silent", target]);
        self.chroot.runner.run(&make)
    }

    fn clone_source(&self, repository: &str) -> Result<(), Failure> {
        let branch = format!("--branch={}", self.version);
        let args = [
            "clone",
            "--quiet",
            "--depth=1",
            "--single-branch",
            &branch,
            "--",
            repository,
            SOURCE,
        ];
        let clone = builder::command(builder::HOME, "git", args);
        let cloned = run_with_retries(self.chroot.runner, &clone);
        instead(cloned, || {
            let message = format!("Couldn't download \"{}\" from {repository}.", self.version);
            Failure::in_config("kernel_not_downloaded", message)
        })
    }

    /// Downloads the source code of a release, and refuses it unless one of the kernel's maintainers
    /// signed it.
    fn download(&self) -> Result<(), Failure> {
        let url = release_url(self.version);
        // The signature is for the archive before it was compressed.
        for (kind, path) in [("xz", ARCHIVE), ("sign", SIGNATURE)] {
            let (url, file) = (format!("{url}.{kind}"), format!("{TARGET}{path}"));
            let args = [
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--output",
                &file,
                "--",
                &url,
            ];
            // With this computer's curl, because the new system may not have one.
            let downloaded = run_with_retries(self.chroot.runner, &Cmd::new("curl", args));
            instead(downloaded, || {
                let message = format!("Couldn't download Linux {} from {url}.", self.version);
                Failure::problem("kernel_not_downloaded", message)
            })?;
            self.chroot.run("chmod", ["0644", "--", path])?;
        }
        builder::write(self.chroot, KEYRING, KEYS)?;
        let verify = format!(
            "xz --decompress --stdout -- {ARCHIVE} | gpgv --keyring {KEYRING} -- {SIGNATURE} -"
        );
        let verify = builder::command(builder::HOME, "sh", ["-c", &verify]);
        instead(self.chroot.runner.run(&verify), || {
            let message = format!(
                "The source code of Linux {} isn't signed by the kernel's maintainers, so it wasn't used.",
                self.version
            );
            Failure::problem("wrong_signature", message)
        })?;
        let run = |program, args: &[&str]| {
            let command = builder::command(builder::HOME, program, args.iter().copied());
            self.chroot.runner.run(&command)
        };
        run("mkdir", &["--", SOURCE])?;
        let unpack = [
            "--extract",
            "--xz",
            "--file",
            ARCHIVE,
            "--directory",
            SOURCE,
            "--strip-components=1",
        ];
        run("tar", &unpack)?;
        self.chroot
            .run("rm", ["--force", "--", ARCHIVE])
            .map(|_| ())
    }

    fn patch(&self) -> Result<(), Failure> {
        for path in self.kernel.patches.iter().flatten() {
            for file in self.kept(path)? {
                let input = format!("--input={file}");
                let args = ["--batch", "--forward", "--strip=1", &input];
                let patched = self.chroot.runner.run(&Self::in_source(&[], "patch", args));
                instead(patched, || {
                    let name = file.rsplit('/').next().unwrap_or(&file);
                    let name = name.split_once('-').map_or(name, |(_, name)| name);
                    let message = format!(
                        "The patch {name} doesn't fit Linux {}, so it wasn't compiled.",
                        self.version
                    );
                    Failure::in_config("patch_failed", message)
                })?;
            }
        }
        Ok(())
    }

    /// Writes the configuration of the kernel: the base, then what a system needs, then the config's
    /// own fragments, which win.
    fn configure(&self) -> Result<(), Failure> {
        let config = format!("{SOURCE}/.config");
        match self.kernel.base() {
            KernelBase::Defconfig => {
                self.make("defconfig")?;
            }
            KernelBase::File(path) => {
                for file in self.kept(path)? {
                    self.copy_config(&file, &config)?;
                }
            }
            KernelBase::Distro => self.distro_config(&config)?,
            KernelBase::Localmodconfig => {
                self.distro_config(&config)?;
                self.keep_loaded_modules()?;
            }
        }
        builder::write(self.chroot, NEEDED, NEEDED_OPTIONS)?;
        // "-y" keeps what's built in, which the initramfs of a distro can depend on.
        self.merge(&["-y"], slice::from_ref(&NEEDED.to_owned()))?;
        if self.lacks_apparmor() {
            builder::write(self.chroot, APPARMOR, APPARMOR_OPTIONS)?;
            self.merge(&[], slice::from_ref(&APPARMOR.to_owned()))?;
        }
        let own = self.kernel.config.as_ref();
        for path in own
            .and_then(|config| config.fragments.as_ref())
            .into_iter()
            .flatten()
        {
            self.merge(&[], &self.kept(path)?)?;
        }
        let name = format!("-{NAME}");
        let settings = [
            "--set-str",
            "LOCALVERSION",
            &name,
            "--disable",
            "LOCALVERSION_AUTO",
            // The distro's own keys aren't in the source code. The kernel makes one for its modules.
            "--set-str",
            "SYSTEM_TRUSTED_KEYS",
            "",
            "--set-str",
            "SYSTEM_REVOCATION_KEYS",
            "",
            "--set-str",
            "MODULE_SIG_KEY",
            "certs/signing_key.pem",
        ];
        let set = Self::in_source(&[], "scripts/config", settings);
        self.chroot.runner.run(&set)?;
        self.make("olddefconfig")?;
        let options = self.chroot.run("cat", ["--", &config])?;
        let missing = missing_options(&options, self.resolved);
        if missing.is_empty() {
            return Ok(());
        }
        let message = format!(
            "The kernel's configuration leaves out {}, which this system needs to start.",
            missing.join(", ")
        );
        Err(Failure::in_config("kernel_option_missing", message))
    }

    /// Returns whether the config asks for `AppArmor` and the base may not have it. The distros' own
    /// options do.
    fn lacks_apparmor(&self) -> bool {
        let security = self.resolved.config.security.as_ref();
        let access_control = security.and_then(|security| security.access_control);
        access_control == Some(AccessControl::Apparmor)
            && matches!(
                self.kernel.base(),
                KernelBase::Defconfig | KernelBase::File(_)
            )
    }

    fn copy_config(&self, from: &str, to: &str) -> Result<(), Failure> {
        // By root, because /boot can be closed to others.
        let contents = self.chroot.run("cat", ["--", from])?;
        builder::write(self.chroot, to, contents)?;
        // The build changes it.
        self.chroot.run("chmod", ["0666", "--", to]).map(|_| ())
    }

    /// Uses the settings of the newest kernel that the distro installed.
    fn distro_config(&self, config: &str) -> Result<(), Failure> {
        let (folder, name) = match self.distro() {
            DistroName::Arch => ("/usr/lib/modules", "vmlinuz"),
            DistroName::Fedora => ("/usr/lib/modules", "config"),
            // With systemd-boot, there's none in /boot.
            DistroName::Gentoo => ("/usr/src", ".config"),
            DistroName::Debian | DistroName::Ubuntu | DistroName::Alpine => ("/boot", "config-*"),
        };
        let found = self
            .chroot
            .run("find", [folder, "-maxdepth", "2", "-name", name])?;
        let sorted = self
            .chroot
            .run_with_input("sort", ["--version-sort"], found)?;
        let Some(newest) = sorted.lines().rfind(|path| !is_own(path)) else {
            let message =
                "The distro's own kernel isn't installed, so its configuration can't be used.";
            return Err(Failure::problem("no_kernel_config", message.to_owned()));
        };
        if self.distro() != DistroName::Arch {
            return self.copy_config(newest, config);
        }
        // Arch's package only has it inside the kernel.
        let extract = "scripts/extract-ikconfig \"$1\" > .config";
        let extract = Self::in_source(&[], "sh", ["-c", extract, "sh", newest]);
        self.chroot.runner.run(&extract).map(|_| ())
    }

    /// Leaves out the modules that this computer doesn't use now.
    fn keep_loaded_modules(&self) -> Result<(), Failure> {
        let path = Path::new("/proc/modules");
        let loaded = fs::read(path).map_err(|error| unreadable(path, &error))?;
        builder::write(self.chroot, LOADED, loaded)?;
        // It asks about options that are new since the distro's kernel. Empty answers mean the default.
        let reduce = format!("yes '' | make --silent LSMOD={LOADED} localmodconfig");
        let reduce = Self::in_source(&[], "sh", ["-c", &reduce]);
        self.chroot.runner.run(&reduce).map(|_| ())
    }

    /// Changes the configuration to what `fragments` say, in order.
    fn merge(&self, options: &[&str], fragments: &[String]) -> Result<(), Failure> {
        let args = ["-m", "-Q"]
            .into_iter()
            .chain(options.iter().copied())
            .chain([".config"])
            .chain(fragments.iter().map(String::as_str));
        let merge = Self::in_source(&[], "scripts/kconfig/merge_config.sh", args);
        self.chroot.runner.run(&merge).map(|_| ())
    }

    /// Compiles the kernel and puts it in packages of the distro.
    fn compile(&self) -> Result<(), Failure> {
        let (jobs, folder) = (
            format!("--jobs={}", self.jobs),
            format!("PKGDEST={PACKAGES}"),
        );
        let run = |variables: &[&str], target: &str| {
            let make = Self::in_source(variables, "make", ["--silent", &jobs, target]);
            instead(self.chroot.runner.run(&make), || {
                let message = format!("Linux {} couldn't be compiled. {SEE_LOG}", self.version);
                Failure::in_config("kernel_not_compiled", message)
            })
        };
        let output = ["--parents", "--", PACKAGES];
        let output = builder::command(builder::HOME, "mkdir", output);
        self.chroot.runner.run(&output)?;
        match self.distro() {
            DistroName::Arch => run(
                &[
                    "PACMAN_PKGBASE=linux-tuxsculpt",
                    "PACMAN_EXTRAPACKAGES=headers",
                    &folder,
                ],
                "pacman-pkg",
            ),
            DistroName::Debian | DistroName::Ubuntu => run(
                &[
                    "DEB_BUILD_PROFILES=pkg.linux-upstream.nokerneldbg",
                    "KDEB_CHANGELOG_DIST=unstable",
                ],
                "bindeb-pkg",
            ),
            DistroName::Fedora => {
                self.rename_fedora_package()?;
                run(&["RPMOPTS=--without debuginfo"], "binrpm-pkg")
            }
            DistroName::Alpine => {
                run(&[], "all")?;
                self.package_for_alpine()
            }
            DistroName::Gentoo => {
                run(&[], "all")?;
                let folder = format!("INSTALL_MOD_PATH={PACKAGES}/usr");
                run(&[&folder], "modules_install")?;
                let script = format!(
                    "KBUILD_RUN_COMMAND=${{srctree}}/scripts/package/install-extmod-build {PACKAGES}{GENTOO_HEADERS}"
                );
                let headers = Self::in_source(&[], "make", ["--silent", "run-command", &script]);
                self.chroot.runner.run(&headers).map(|_| ())
            }
        }
    }

    /// Gives the kernel's package for Fedora a name of its own. `dnf` would otherwise take it for an
    /// old one of Fedora's kernels, and remove it after a few updates.
    fn rename_fedora_package(&self) -> Result<(), Failure> {
        const SPEC: &str = "scripts/package/kernel.spec";
        let rename = [
            "--in-place",
            "--expression=s/^Name: kernel$/Name: kernel-tuxsculpt/",
            "--expression=s/^%description -n kernel-devel$/%description devel/",
            SPEC,
        ];
        self.chroot
            .runner
            .run(&Self::in_source(&[], "sed", rename))?;
        let check = ["--quiet", "--line-regexp", "Name: kernel-tuxsculpt", SPEC];
        self.chroot
            .runner
            .run(&Self::in_source(&[], "grep", check))
            .map(|_| ())
    }

    /// The kernel's own source code has no recipe for Alpine.
    fn package_for_alpine(&self) -> Result<(), Failure> {
        let create = ["--directory", "--mode", "0777", "--", RECIPE];
        self.chroot.run("install", create)?;
        builder::write(self.chroot, &format!("{RECIPE}/APKBUILD"), ALPINE_RECIPE)?;
        // `abuild` signs every package. Nothing trusts this key, and it's removed with the user.
        let key = builder::command(builder::HOME, "env", [PATH, "abuild-keygen", "-a", "-n"]);
        self.chroot.runner.run(&key)?;
        let version = alpine_version(&self.make("kernelversion")?);
        let args = [
            PATH,
            "LOCALVERSION=",
            &format!("KERNEL_SOURCE={SOURCE}"),
            &format!("KERNEL_VERSION={version}"),
            "abuild",
            "-d",
            "-P",
            PACKAGES,
            "rootpkg",
        ];
        let package = builder::command(RECIPE, "env", args);
        self.chroot.runner.run(&package).map(|_| ())
    }

    /// Installs the packages with the kernel and its headers, also over the same or a newer version.
    fn install(&self) -> Result<(), Failure> {
        if self.distro() == DistroName::Gentoo {
            return self.install_on_gentoo();
        }
        let kind = match self.distro() {
            DistroName::Arch => "*.pkg.tar*",
            DistroName::Debian | DistroName::Ubuntu => "*.deb",
            DistroName::Fedora => "*.rpm",
            DistroName::Alpine | DistroName::Gentoo => "*.apk",
        };
        let args = [builder::HOME, "-type", "f", "-name", kind];
        let found = self.chroot.run("find", args)?;
        let packages: Vec<_> = found.lines().filter(|path| is_wanted(path)).collect();
        if packages.is_empty() {
            let message = format!("Compiling Linux {} left no packages.", self.version);
            return Err(Failure::problem("kernel_not_compiled", message));
        }
        let (program, options): (_, &[&str]) = match self.distro() {
            DistroName::Arch => ("pacman", &["--upgrade", "--noconfirm", "--"]),
            DistroName::Debian | DistroName::Ubuntu => (
                "env",
                &[
                    "DEBIAN_FRONTEND=noninteractive",
                    "apt-get",
                    "install",
                    "--yes",
                    "--reinstall",
                    "--allow-downgrades",
                    "--no-install-recommends",
                    "--",
                ],
            ),
            // `dnf` skips a package whose version is installed already. Nobody signed these, because
            // they were made here.
            DistroName::Fedora => (
                "rpm",
                &[
                    "--upgrade",
                    "--nosignature",
                    "--oldpackage",
                    "--replacepkgs",
                    "--",
                ],
            ),
            // The key that signed them isn't trusted. They were made here too.
            DistroName::Alpine | DistroName::Gentoo => ("apk", &["add", "--allow-untrusted", "--"]),
        };
        let install = Chroot::command(program, options.iter().copied().chain(packages));
        self.chroot.runner.run(&install.must_finish()).map(|_| ())
    }

    /// Installs the kernel without a package, as people on Gentoo do: its tool also builds the initramfs
    /// and adds the kernel to the boot menu.
    fn install_on_gentoo(&self) -> Result<(), Failure> {
        let release = Self::in_source(&[], "cat", ["include/config/kernel.release"]);
        let release = self.chroot.runner.run(&release)?;
        let release = release.trim();
        // Only 1 stays, and an earlier one can have another version.
        remove_from_gentoo(self.chroot, NAME)?;
        let modules = format!("{PACKAGES}/usr/lib/modules/{release}");
        let from = format!("{PACKAGES}{GENTOO_HEADERS}");
        let headers = format!("/usr/src/linux-{release}");
        for (from, to) in [(&*modules, "/usr/lib/modules/"), (&*from, &*headers)] {
            let copy = ["--recursive", "--no-preserve=ownership", "--", from, to];
            finish(self.chroot, "cp", copy)?;
        }
        let image = format!("{SOURCE}/arch/x86/boot/bzImage");
        // Where every distro's tools look for the kernel of these modules.
        let kernel = format!("/usr/lib/modules/{release}/vmlinuz");
        let args = ["--mode", "0644", "--", &image, &kernel];
        finish(self.chroot, "install", args)?;
        // They led to the folder of the build, which is removed.
        for link in ["build", "source"] {
            let link = format!("/usr/lib/modules/{release}/{link}");
            let options = ["--symbolic", "--force", "--no-dereference", "--"];
            let args = options.into_iter().chain([&*headers, &*link]);
            finish(self.chroot, "ln", args)?;
        }
        let symbols = format!("{SOURCE}/System.map");
        finish(self.chroot, "installkernel", [release, &image, &symbols])
    }
}

/// Removes the kernels whose name contains `name`, which no package has.
fn remove_from_gentoo(chroot: Chroot, name: &str) -> Result<(), Failure> {
    let pattern = format!("*{name}*");
    // Only systemd-boot has it. Its menu and copies of the kernels are on the EFI partition.
    if succeeded(chroot.run("test", ["-e", "/etc/kernel/entry-token"]))? {
        let folder = "/usr/lib/modules";
        let find = [
            folder,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-name",
            &pattern,
        ];
        let kernels = chroot.run("find", find)?;
        for version in kernels.lines().filter_map(|path| path.rsplit('/').next()) {
            finish(chroot, "kernel-install", ["remove", version])?;
        }
    }
    for (folder, kind) in [("/usr/lib/modules", "d"), ("/usr/src", "d"), ("/boot", "f")] {
        let args = [
            folder,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-type",
            kind,
            "-name",
            &pattern,
            "-exec",
            "rm",
            "--recursive",
            "--force",
            "--",
            "{}",
            "+",
        ];
        finish(chroot, "find", args)?;
    }
    Ok(())
}

/// Runs a command that has to finish, because stopping between the old kernel and the new one could
/// leave the system without any.
fn finish<'a>(
    chroot: Chroot,
    program: &'a str,
    args: impl IntoIterator<Item = &'a str>,
) -> Result<(), Failure> {
    let command = Chroot::command(program, args).must_finish();
    chroot.runner.run(&command).map(|_| ())
}

/// Returns a kernel's version the way Alpine writes it. A fork can add a name of its own, which `abuild`
/// refuses.
fn alpine_version(version: &str) -> String {
    let version = version.trim();
    let is_other = |character: char| !character.is_ascii_digit() && character != '.';
    let end = version.find(is_other).unwrap_or(version.len());
    let (number, rest) = version.split_at(end);
    let candidate: String = rest
        .strip_prefix("-rc")
        .into_iter()
        .flat_map(str::chars)
        .take_while(char::is_ascii_digit)
        .collect();
    if candidate.is_empty() {
        return number.to_owned();
    }
    format!("{number}_rc{candidate}")
}

/// Returns whether a package is the kernel or its headers. The source code also makes packages with
/// headers for programs, which the distro has its own of.
fn is_wanted(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    is_own(name)
        && !name.starts_with("kernel-tuxsculpt-headers-")
        && !name.contains("-dbg_")
        && !name.contains("-debuginfo-")
}

/// Returns the options that a system with this disk can't start without, and that `config` leaves
/// out.
fn missing_options(config: &str, resolved: &Resolved) -> Vec<&'static str> {
    let filesystem = match resolved.filesystem {
        Filesystem::Ext4 => Some("CONFIG_EXT4_FS"),
        Filesystem::Btrfs => Some("CONFIG_BTRFS_FS"),
        Filesystem::Xfs => Some("CONFIG_XFS_FS"),
        Filesystem::F2fs => Some("CONFIG_F2FS_FS"),
        // Not a part of the kernel, or never the root filesystem.
        Filesystem::Zfs | Filesystem::Vfat => None,
    };
    let encryption = resolved.config.encryption.as_ref();
    let is_encrypted = encryption.is_some_and(|encryption| encryption.luks == Some(true));
    let has = |option: &str| {
        let mut values = config.lines().filter_map(|line| line.split_once('='));
        values.any(|(name, value)| name == option && matches!(value, "y" | "m"))
    };
    ["CONFIG_MODULES", "CONFIG_BLK_DEV_INITRD", "CONFIG_DEVTMPFS"]
        .into_iter()
        .chain(filesystem)
        .chain(is_encrypted.then_some("CONFIG_DM_CRYPT"))
        .filter(|option| !has(option))
        .collect()
}

/// Replaces the problem of a command with one that says more to the user.
fn instead(
    result: Result<String, Failure>,
    problem: impl FnOnce() -> Failure,
) -> Result<(), Failure> {
    match result {
        Ok(_) => Ok(()),
        Err(Failure::Problem(_)) => Err(problem()),
        Err(cancelled @ Failure::Cancelled) => Err(cancelled),
    }
}

fn unreadable(file: &Path, error: &io::Error) -> Failure {
    let message = format!("Couldn't read {}: {error}.", file.display());
    Failure::problem("file_not_found", message)
}

/// Returns the names of the installed packages.
fn installed(chroot: Chroot, distro: DistroName) -> Result<Vec<String>, Failure> {
    let list = match distro {
        DistroName::Arch => chroot.run("pacman", ["--query", "--quiet"])?,
        DistroName::Debian | DistroName::Ubuntu => {
            let format = "--showformat=${db:Status-Status} ${Package}\\n";
            let list = chroot.run("dpkg-query", ["--show", format])?;
            let names = list
                .lines()
                .filter_map(|line| line.strip_prefix("installed "));
            names.collect::<Vec<_>>().join("\n")
        }
        DistroName::Fedora => {
            chroot.run("rpm", ["--query", "--all", "--queryformat", "%{NAME}\\n"])?
        }
        DistroName::Alpine => chroot.run("apk", ["info"])?,
        DistroName::Gentoo => gentoo::installed(chroot)?,
    };
    Ok(list.lines().map(str::to_owned).collect())
}

/// Returns the packages with kernels that `tuxsculpt` compiled.
fn own_packages(chroot: Chroot, distro: DistroName) -> Result<Vec<String>, Failure> {
    let is_kernel = |name: &str| name.starts_with("linux-") || name.starts_with("kernel-");
    let mut names = installed(chroot, distro)?;
    names.retain(|name| is_kernel(name) && is_own(name));
    Ok(names)
}

/// Removes every kernel that `tuxsculpt` compiled.
pub(in crate::exec) fn remove(chroot: Chroot, distro: DistroName) -> Result<(), Failure> {
    let own = own_packages(chroot, distro)?;
    remove_packages(chroot, distro, &own)?;
    if distro == DistroName::Gentoo {
        return remove_from_gentoo(chroot, NAME);
    }
    if distro != DistroName::Alpine {
        return Ok(());
    }
    // No package has it.
    let initramfs = format!("/boot/initramfs-{NAME}");
    chroot.run("rm", ["--force", "--", &initramfs]).map(|_| ())
}

/// Removes kernels by name. The package managers' other ways keep the one that's running.
fn remove_packages(chroot: Chroot, distro: DistroName, names: &[String]) -> Result<(), Failure> {
    if names.is_empty() {
        return Ok(());
    }
    let (program, options): (_, &[&str]) = match distro {
        DistroName::Arch => ("pacman", &["--remove", "--noconfirm", "--"]),
        DistroName::Debian | DistroName::Ubuntu => (
            "env",
            &[
                "DEBIAN_FRONTEND=noninteractive",
                "apt-get",
                "purge",
                "--yes",
                "--",
            ],
        ),
        DistroName::Fedora => ("rpm", &["--erase", "--"]),
        DistroName::Alpine => ("apk", &["del", "--"]),
        DistroName::Gentoo => ("emerge", &["--unmerge", "--ask=n", "--quiet", "--"]),
    };
    let names = names.iter().map(String::as_str);
    let remove = Chroot::command(program, options.iter().copied().chain(names));
    chroot.runner.run(&remove.must_finish()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt as _, time::Duration};

    use serde_json::{Value, json};

    use super::*;
    use crate::exec::{
        command::{Files, Runner},
        target::system,
        testing::{Recorder, resolved},
    };

    const OPTIONS: &str = "CONFIG_MODULES=y\nCONFIG_BLK_DEV_INITRD=y\nCONFIG_DEVTMPFS=y\nCONFIG_EXT4_FS=m\nCONFIG_BTRFS_FS=m\n";
    const RELEASE: &str = "7.3.11-tuxsculpt";

    /// Returns a computer on which everything that compiling needs goes well.
    fn computer() -> Recorder {
        Recorder::default()
            .answer("cat -- /var/lib/tuxsculpt/build/linux/.config", OPTIONS)
            // Only a build writes the whole name. "make kernelrelease" leaves out the end before it.
            .answer("kernelrelease", "7.3.11\n")
            .answer("include/config/kernel.release", RELEASE)
            .answer("kernelversion", "7.3.11\n")
            .answer("-name config", "/boot/config-6.12-amd64\n")
            .answer("-name vmlinuz", "/usr/lib/modules/7.3.9-arch1-1/vmlinuz\n")
            .answer(
                "sort --version-sort",
                "/boot/config-6.12-amd64\n/boot/config-7.3.11-tuxsculpt\n",
            )
            .answer(
                "find /var/lib/tuxsculpt/build -type f",
                "/var/lib/tuxsculpt/build/linux-tuxsculpt-7.3.11.pkg\n/var/lib/tuxsculpt/build/linux-libc-dev_7.3.11.deb\n",
            )
    }

    fn setup(distro: &str, kernel: &Value) -> Value {
        let mut settings = json!({ "build": "source", "version": "7.3.11", "jobs": 3 });
        json_patch::merge(&mut settings, kernel);
        json!({ "distro": { "name": distro }, "kernel": settings })
    }

    fn try_build(runner: &Recorder, changes: &Value) -> Result<(), Failure> {
        let chroot = Chroot { runner };
        build(chroot, &resolved(changes), &|packages| {
            system::install_packages(chroot, packages)
        })
    }

    #[track_caller]
    fn built(distro: &str, kernel: &Value) -> Recorder {
        let runner = computer();
        try_build(&runner, &setup(distro, kernel)).unwrap();
        runner
    }

    #[track_caller]
    fn problem(runner: &Recorder, changes: &Value) -> &'static str {
        try_build(runner, changes)
            .unwrap_err()
            .into_diagnostic()
            .code
    }

    #[track_caller]
    fn position(runner: &Recorder, text: &str) -> usize {
        let lines = runner.lines();
        let found = lines.iter().position(|line| line.contains(text));
        found.unwrap_or_else(|| panic!("no {text} in {lines:#?}"))
    }

    #[test]
    fn the_source_code_is_checked_before_it_is_unpacked() {
        let runner = built("arch", &json!({}));
        runner.find("https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.3.11.tar.xz");
        runner.find("https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.3.11.tar.sign");
        assert!(position(&runner, "gpgv --keyring") < position(&runner, "tar --extract"));

        let runner = computer().fail("gpgv");
        assert_eq!(
            problem(&runner, &setup("arch", &json!({}))),
            "wrong_signature"
        );
        assert!(!runner.lines().concat().contains("tar --extract"));
    }

    #[test]
    fn a_fork_is_cloned_at_its_tag() {
        let fork = json!({ "from": "https://example.com/linux.git", "version": "v7.4-rc1" });
        let runner = built("arch", &fork);
        runner.find("git clone --quiet --depth=1 --single-branch --branch=v7.4-rc1 -- https://example.com/linux.git");
        assert!(!runner.lines().concat().contains("gpgv --keyring"));
    }

    #[test]
    fn nothing_is_compiled_as_root() {
        for distro in ["arch", "debian", "ubuntu", "fedora", "alpine", "gentoo"] {
            let runner = built(distro, &json!({}));
            for line in runner.lines() {
                let compiles = line.contains(" make ") || line.contains(" abuild ");
                assert!(
                    !compiles || line.contains("runuser --user tuxsculpt-build"),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn each_distro_gets_a_package_of_its_own_kind() {
        for (distro, compiles, installs) in [
            ("arch", "PACMAN_PKGBASE=linux-tuxsculpt", "pacman --upgrade"),
            ("debian", "bindeb-pkg", "apt-get install --yes --reinstall"),
            ("ubuntu", "bindeb-pkg", "apt-get install --yes --reinstall"),
            (
                "fedora",
                "binrpm-pkg",
                "rpm --upgrade --nosignature --oldpackage",
            ),
            ("alpine", "abuild -d -P", "apk add --allow-untrusted"),
        ] {
            let runner = built(distro, &json!({}));
            runner.find(compiles);
            runner.find("make --silent --jobs=3");
            let install = runner.find(installs);
            assert!(!install.can_be_stopped());
            let install = install.to_string();
            assert!(install.contains("linux-tuxsculpt-7.3.11.pkg"), "{install}");
            // The distro has its own.
            assert!(!install.contains("linux-libc-dev"), "{install}");
        }
    }

    #[test]
    fn fedoras_package_gets_another_name_than_fedoras_kernel() {
        let runner = built("fedora", &json!({}));
        assert!(position(&runner, "Name: kernel-tuxsculpt/") < position(&runner, "binrpm-pkg"));
        assert!(!is_wanted("/x/kernel-tuxsculpt-headers-7.3.11.rpm"));
        assert!(is_wanted("/x/kernel-tuxsculpt-devel-7.3.11.rpm"));
    }

    #[test]
    fn the_configuration_starts_from_its_base() {
        let base = |distro: &str, base: &str| built(distro, &json!({ "config": { "base": base } }));
        // Not the newer one, which was compiled here.
        base("debian", "distro").find("cat -- /boot/config-6.12-amd64");
        let default = base("arch", "defconfig");
        default.find("make --silent defconfig");
        assert!(!default.lines().concat().contains("extract-ikconfig"));
        let lines = built("arch", &json!({ "config": { "base": "defconfig" } })).lines();
        assert!(!lines.concat().contains("localmodconfig"));
    }

    #[test]
    fn arch_has_its_configuration_inside_the_kernel() {
        let kernel = "/usr/lib/modules/7.3.9-arch1-1/vmlinuz\n";
        let runner = Recorder::default().answer("sort --version-sort", kernel);
        let result = try_build(&runner, &setup("arch", &json!({})));
        // The recorded kernel has no options at all.
        assert_eq!(
            result.unwrap_err().into_diagnostic().code,
            "kernel_option_missing"
        );
        let extract = runner.find("scripts/extract-ikconfig").to_string();
        assert!(extract.ends_with(kernel.trim()), "{extract}");
    }

    #[test]
    fn what_the_system_needs_is_added_after_leaving_out_modules() {
        let runner = Recorder::default()
            .answer("sort --version-sort", "/boot/config-6.12-amd64\n")
            .answer("cat -- /var/lib/tuxsculpt/build/linux/.config", OPTIONS)
            .answer(
                "find /var/lib/tuxsculpt/build -type f",
                "/x/linux-image-7.3.11-tuxsculpt_1.deb\n",
            );
        let local = json!({ "config": { "base": "localmodconfig" } });
        try_build(&runner, &setup("debian", &local)).unwrap();
        let loaded = fs::read_to_string("/proc/modules").unwrap();
        let first = loaded.lines().next().unwrap_or_default();
        assert!(runner.find("/build/loaded-modules").has_input(first));
        let reduces = position(&runner, "loaded-modules localmodconfig");
        let adds = position(&runner, "merge_config.sh -m -Q -y .config");
        let completes = position(&runner, "make --silent olddefconfig");
        assert!(reduces < adds && adds < completes);
    }

    #[test]
    fn own_fragments_win_and_patches_come_first() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["b.patch", "a.patch", "my.config"] {
            fs::write(folder.path().join(name), name).unwrap();
        }
        let path = |name: &str| folder.path().join(name).display().to_string();
        let (patches, fragment) = (path("*.patch"), path("my.config"));
        let (kept_patches, kept_fragment) = (kept_folder(&patches), kept_folder(&fragment));
        let [first, second] =
            ["0000-a.patch", "0001-b.patch"].map(|name| format!("{kept_patches}/{name}"));
        let copy = format!("{kept_fragment}/0000-my.config");
        let kernel = json!({ "patches": [patches], "config": { "fragments": [fragment] } });
        let find =
            |folder: &str| -> &'static str { Box::leak(format!("find {folder}").into_boxed_str()) };
        let runner = computer()
            // In the order of the disk, not of their names.
            .answer(find(&kept_patches), &format!("{second}\n{first}\n"))
            .answer(find(&kept_fragment), &format!("{copy}\n"));
        try_build(&runner, &setup("arch", &kernel)).unwrap();
        assert!(
            runner
                .find(&format!("/dev/stdin {first}"))
                .has_input("a.patch")
        );
        let patches = [&first, &second].map(|file| position(&runner, &format!("--input={file}")));
        assert!(patches[0] < patches[1]);
        assert!(patches[1] < position(&runner, "olddefconfig"));
        let own = position(&runner, &format!("merge_config.sh -m -Q .config {copy}"));
        assert!(
            position(&runner, "needed.config") < own && own < position(&runner, "olddefconfig")
        );

        let runner = computer()
            .answer(find(&kept_patches), &format!("{first}\n"))
            .fail("--input=");
        assert_eq!(problem(&runner, &setup("arch", &kernel)), "patch_failed");
    }

    #[test]
    fn copies_replace_files_that_are_gone() {
        let gone = "/no/such/fix.patch";
        let copy = format!("{}/0000-fix.patch", kept_folder(gone));
        let runner = computer().answer("0755 -- /never", "");
        let kernel = json!({ "patches": [gone] });
        assert_eq!(problem(&runner, &setup("arch", &kernel)), "file_not_found");
        let find: &'static str = Box::leak(format!("find {}", kept_folder(gone)).into_boxed_str());
        let runner = computer().answer(find, &format!("{copy}\n"));
        try_build(&runner, &setup("arch", &kernel)).unwrap();
        runner.find(&format!("--input={copy}"));
        // Nothing takes their place.
        assert!(
            !runner
                .lines()
                .concat()
                .contains("rm --recursive --force -- /var/lib/tuxsculpt/kernel")
        );
    }

    #[test]
    fn a_configuration_that_cannot_start_the_system_is_refused() {
        let encrypted = json!({ "encryption": { "luks": true, "passphrase": { "secret": "p" } } });
        assert_eq!(missing_options(OPTIONS, &resolved(&json!({}))), [""; 0]);
        assert_eq!(
            missing_options(OPTIONS, &resolved(&encrypted)),
            ["CONFIG_DM_CRYPT"]
        );
        let xfs = resolved(&json!({ "disk": { "filesystem": "xfs" } }));
        assert_eq!(missing_options(OPTIONS, &xfs), ["CONFIG_XFS_FS"]);
        let off = OPTIONS.replace("CONFIG_DEVTMPFS=y", "# CONFIG_DEVTMPFS is not set");
        assert_eq!(
            missing_options(&off, &resolved(&json!({}))),
            ["CONFIG_DEVTMPFS"]
        );
    }

    #[test]
    fn what_a_system_needs_is_in_the_built_in_options() {
        for filesystem in ["ext4", "btrfs", "xfs", "f2fs"] {
            let changes = json!({
                "disk": { "filesystem": filesystem },
                "encryption": { "luks": true, "passphrase": { "secret": "p" } },
            });
            assert_eq!(
                missing_options(NEEDED_OPTIONS, &resolved(&changes)),
                [""; 0]
            );
        }
    }

    /// Arch's hooks stop when one is missing, also on a system that doesn't use it.
    #[test]
    fn the_modules_that_an_initramfs_asks_for_are_there() {
        for option in [
            "CRYPTO_LZO",
            "CRYPTO_LZ4",
            "DM_CRYPT",
            "DM_INTEGRITY",
            "USB_HID",
        ] {
            let module = format!("CONFIG_{option}=m");
            assert!(
                NEEDED_OPTIONS.lines().any(|line| line == module),
                "{module}"
            );
        }
    }

    #[test]
    fn the_build_folder_goes_even_after_a_failure() {
        let runner = computer().fail("pacman-pkg");
        assert_eq!(
            problem(&runner, &setup("arch", &json!({}))),
            "kernel_not_compiled"
        );
        let last = runner.commands.borrow().last().unwrap().clone();
        assert!(
            last.to_string()
                .ends_with("rm --recursive --force -- /var/lib/tuxsculpt/build")
        );
        assert!(!last.can_be_stopped());
    }

    #[test]
    fn a_borrowed_kernel_only_goes_when_it_was_not_there_before() {
        let kernel = json!({ "fallback_kernel": false });
        // The list never changes here, so the kernel was there before.
        let runner = computer().answer("pacman --query --quiet", "linux-lts\nmkinitcpio\n");
        try_build(&runner, &setup("arch", &kernel)).unwrap();
        assert!(position(&runner, "pacman --sync") < position(&runner, "extract-ikconfig"));
        assert!(!runner.lines().concat().contains("pacman --remove"));

        let with_fallback = built("arch", &json!({}));
        assert!(!with_fallback.lines().concat().contains("pacman --sync"));
    }

    #[test]
    fn a_borrowed_kernel_also_goes_after_a_failure() {
        /// A computer where the distro's kernel is there once it was installed.
        struct Computer(Recorder);

        impl Runner for Computer {
            fn run(&self, command: &Cmd) -> Result<String, Failure> {
                let was_installed = self.0.lines().concat().contains("pacman --sync");
                let output = self.0.run(command)?;
                if was_installed && command.to_string().contains("pacman --query --quiet") {
                    return Ok("linux-lts\nmkinitcpio\n".to_owned());
                }
                Ok(output)
            }

            fn wait(&self, delay: Duration) -> Result<(), Failure> {
                self.0.wait(delay)
            }

            fn files(&self) -> Files {
                self.0.files()
            }
        }

        let runner = Computer(computer().fail("pacman-pkg"));
        let chroot = Chroot { runner: &runner };
        let config = resolved(&setup("arch", &json!({ "fallback_kernel": false })));
        let result = build(chroot, &config, &|packages| {
            system::install_packages(chroot, packages)
        });
        assert_eq!(
            result.unwrap_err().into_diagnostic().code,
            "kernel_not_compiled"
        );
        let removal = position(&runner.0, "pacman --remove --noconfirm -- linux-lts");
        assert!(position(&runner.0, "pacman-pkg") < removal);
    }

    #[test]
    fn an_unreadable_file_does_not_cost_the_copies() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("fix.patch");
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&file).is_ok() {
            // Nothing is unreadable for root.
            return;
        }
        let runner = computer();
        let kernel = json!({ "patches": [file.display().to_string()] });
        assert_eq!(problem(&runner, &setup("arch", &kernel)), "file_not_found");
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn copies_have_names_without_spaces() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("my options*.config");
        fs::write(&file, "").unwrap();
        let path = file.display().to_string();
        let runner = computer();
        let kernel = json!({ "config": { "fragments": [path] } });
        // The copy isn't really there.
        assert_eq!(problem(&runner, &setup("arch", &kernel)), "file_not_found");
        let copy = format!("{}/0000-my_options_.config", kept_folder(&path));
        runner.find(&format!("/dev/stdin {copy}"));
    }

    #[test]
    fn apparmor_is_added_to_a_base_without_it() {
        let built = |base: &str, access_control: &str| {
            let mut changes = setup("debian", &json!({ "config": { "base": base } }));
            changes["security"] = json!({ "access_control": access_control });
            let runner = computer();
            try_build(&runner, &changes).unwrap();
            runner
        };
        let runner = built("defconfig", "apparmor");
        assert!(
            runner
                .find("/dev/stdin /var/lib/tuxsculpt/build/apparmor.config")
                .has_input("CONFIG_SECURITY_APPARMOR=y")
        );
        let merges = position(&runner, "merge_config.sh -m -Q .config");
        assert!(merges < position(&runner, "olddefconfig"));
        for runner in [built("distro", "apparmor"), built("defconfig", "none")] {
            assert!(!runner.lines().concat().contains("apparmor.config"));
        }
    }

    #[test]
    fn a_kernel_starts_from_cards_and_intels_raid() {
        // The kernel's own defaults have neither.
        for option in ["MMC_BLOCK", "MMC_SDHCI_PCI", "MMC_SDHCI_ACPI", "VMD"] {
            let module = format!("CONFIG_{option}=m");
            assert!(
                NEEDED_OPTIONS.lines().any(|line| line == module),
                "{module}"
            );
        }
    }

    #[test]
    fn alpine_gets_a_version_it_accepts() {
        for (version, expected) in [
            ("7.3.11\n", "7.3.11"),
            ("7.4.0-rc1", "7.4.0_rc1"),
            ("7.4.0-rc1-next", "7.4.0_rc1"),
            ("7.3.11-zen1", "7.3.11"),
            ("7.3.11-rc", "7.3.11"),
        ] {
            assert_eq!(alpine_version(version), expected);
        }
    }

    #[test]
    fn an_earlier_version_goes_after_the_new_one_is_there() {
        let runner = computer().answer(
            "dpkg-query --show",
            "installed linux-image-7.3.11-tuxsculpt\ninstalled linux-image-7.3.9-tuxsculpt\nconfig-files linux-image-7.3.8-tuxsculpt\ninstalled linux-image-amd64\n",
        );
        try_build(&runner, &setup("debian", &json!({}))).unwrap();
        let purge = runner.find("apt-get purge").to_string();
        assert!(
            purge.ends_with("purge --yes -- linux-image-7.3.9-tuxsculpt"),
            "{purge}"
        );
        assert!(position(&runner, "--reinstall") < position(&runner, "apt-get purge"));
    }

    /// `apk` and `depmod` are only in the folders for administrators.
    #[test]
    fn the_tools_that_package_a_kernel_find_the_system_s_programs() {
        let runner = built("alpine", &json!({}));
        for tool in ["abuild-keygen", "rootpkg", "make --silent --jobs"] {
            let command = runner.find(tool).to_string();
            assert!(command.contains(PATH), "{command}");
        }
    }

    #[test]
    fn gentoo_s_settings_come_from_where_every_bootloader_leaves_them() {
        let own = "/usr/src/linux-7.3.11-tuxsculpt/.config";
        let distro = "/usr/src/linux-6.18.71-p2-gentoo-dist-bin/.config";
        let runner = Recorder::default()
            .answer("sort --version-sort", &format!("{distro}\n{own}\n"))
            .answer("cat -- /var/lib/tuxsculpt/build/linux/.config", OPTIONS)
            .answer("include/config/kernel.release", RELEASE);
        try_build(&runner, &setup("gentoo", &json!({}))).unwrap();
        runner.find("find /usr/src -maxdepth 2 -name .config");
        runner.find(&format!("cat -- {distro}"));
    }

    #[test]
    fn gentoo_gets_the_kernel_without_a_package() {
        let runner = computer();
        // `answer` returns the version that the source code says it has.
        try_build(&runner, &setup("gentoo", &json!({}))).unwrap();
        let removes = position(
            &runner,
            "find /usr/lib/modules -mindepth 1 -maxdepth 1 -type d -name *tuxsculpt*",
        );
        let copies = position(&runner, "cp --recursive --no-preserve=ownership");
        let installs = position(&runner, "installkernel");
        assert!(removes < copies && copies < installs);
        // Compiling modules needs the headers, and the folder of the build is gone afterwards.
        let headers = runner.find("run-command").to_string();
        assert!(headers.contains("install-extmod-build"), "{headers}");
        let link = "ln --symbolic --force --no-dereference -- /usr/src/linux-";
        assert!(copies < position(&runner, link) && position(&runner, link) < installs);
        assert!(!runner.lines().concat().contains("apk"));
        // Stopping halfway would leave the system without this kernel.
        for part in [
            " rm --recursive",
            "cp --recursive --no-preserve",
            "arch/x86/boot/bzImage /usr/lib/modules",
            link,
            " installkernel ",
        ] {
            assert!(!runner.find(part).can_be_stopped(), "{part}");
        }
    }

    #[test]
    fn gentoo_s_own_kernel_stays_when_the_compiled_one_is_removed() {
        let runner = Recorder::default();
        remove(Chroot { runner: &runner }, DistroName::Gentoo).unwrap();
        let removes: Vec<_> = runner
            .lines()
            .into_iter()
            .filter(|line| line.contains(" rm "))
            .collect();
        assert_eq!(removes.len(), 3, "{removes:#?}");
        for line in removes {
            assert!(line.contains("-name *tuxsculpt*"), "{line}");
        }
    }

    #[test]
    fn a_compiled_kernel_on_gentoo_leaves_the_menu_of_systemd_boot() {
        let list = "find /usr/lib/modules -mindepth 1 -maxdepth 1 -name *tuxsculpt*";
        let compiled = || Recorder::default().answer(list, "/usr/lib/modules/7.3.11-tuxsculpt\n");
        let runner = compiled();
        remove(Chroot { runner: &runner }, DistroName::Gentoo).unwrap();
        let leaves = position(&runner, "kernel-install remove 7.3.11-tuxsculpt");
        // Its files are still there, because kernel-install looks at them.
        assert!(leaves < position(&runner, " rm "));

        // GRUB's menu is made from the files in /boot.
        let runner = compiled().fail("test -e /etc/kernel/entry-token");
        remove(Chroot { runner: &runner }, DistroName::Gentoo).unwrap();
        assert!(!runner.lines().concat().contains("kernel-install"));
    }

    #[test]
    fn only_compiled_kernels_are_removed() {
        for (distro, list, names, removes) in [
            (
                DistroName::Arch,
                "pacman --query",
                "linux-lts\nlinux-tuxsculpt\nlinux-tuxsculpt-headers\n",
                "pacman --remove --noconfirm -- linux-tuxsculpt linux-tuxsculpt-headers",
            ),
            (
                DistroName::Fedora,
                "rpm --query",
                "kernel-core\nkernel-tuxsculpt\n",
                "rpm --erase -- kernel-tuxsculpt",
            ),
            (
                DistroName::Alpine,
                "apk info",
                "linux-lts\nlinux-tuxsculpt\n",
                "apk del -- linux-tuxsculpt",
            ),
        ] {
            let runner = Recorder::default().answer(list, names);
            remove(Chroot { runner: &runner }, distro).unwrap();
            assert!(runner.find(removes).to_string().ends_with(removes));
        }
    }
}
