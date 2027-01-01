//! Gentoo, where the config chooses how packages are made.

use super::Checker;
use crate::{
    catalog::{Availability, Catalog, Source},
    config::{
        system::{DistroName, Gentoo, GentooPackages, Libc},
        text::LicenseName,
    },
    diagnostic::Diagnostic,
};

/// Gentoo's group of licenses that let it share compiled packages, and the ones of the catalog in it.
const REDISTRIBUTABLE: (&str, [&str; 5]) = (
    "@BINARY-REDISTRIBUTABLE",
    [
        "Broadcom",
        "NVIDIA-2025",
        "intel-ucode",
        "linux-fw-redistributable",
        VIDEO_LICENSE,
    ],
);
/// The license of Intel's driver for `graphics.video_acceleration`.
const VIDEO_LICENSE: &str = "no-source-code";
const LICENSES: &str = "gentoo.accept_licenses";

impl Checker<'_> {
    pub(super) fn gentoo(&mut self) {
        let default = Gentoo::default();
        let options = self.config.gentoo.as_ref();
        if self.distro != DistroName::Gentoo {
            if options.is_some_and(|options| *options != default) {
                self.report(
                    Diagnostic::error(
                        "only_on_gentoo",
                        "gentoo",
                        format!(
                            "These options are only for Gentoo, not for {}.",
                            self.distro
                        ),
                    )
                    .fix("Remove \"gentoo\", or set \"distro.name\" to \"gentoo\"."),
                );
            }
            return;
        }
        let options = options.unwrap_or(&default);
        self.compiled_packages(options);
        self.licenses(options);
        self.testing_versions(options);
        if self.resolved.target.is_musl {
            self.needs_glibc();
        }
    }

    /// Says which choices leave few of Gentoo's ready-made packages to use.
    fn compiled_packages(&mut self, options: &Gentoo) {
        let compiles_all = options.packages == Some(GentooPackages::Compile);
        let libc = self.config.system_libs.as_ref().and_then(|libs| libs.libc);
        let has_flags = options
            .use_flags
            .as_ref()
            .is_some_and(|flags| !flags.is_empty());
        let causes = [
            (
                compiles_all,
                "gentoo.packages",
                "Every package is compiled on this computer.",
            ),
            (
                options.hardened == Some(true),
                "gentoo.hardened",
                "Gentoo has few ready-made packages for a hardened system, so most are compiled on this computer.",
            ),
            (
                libc == Some(Libc::Musl),
                "system_libs.libc",
                "Gentoo has few ready-made packages for musl, so most are compiled on this computer.",
            ),
            (
                has_flags && !compiles_all,
                "gentoo.use",
                "Packages that these USE flags change are compiled on this computer.",
            ),
        ];
        for (is_used, path, message) in causes {
            if is_used {
                self.report(
                    Diagnostic::warning(
                        "compiles_packages",
                        path,
                        format!("{message} It can take many hours."),
                    )
                    .fix("Nothing to change if you have the time. Keep the computer plugged in."),
                );
            }
        }
        if options.cflags.is_some() && !compiles_all {
            self.report(
                Diagnostic::warning(
                    "cflags_not_for_all",
                    "gentoo.cflags",
                    "Gentoo's ready-made packages weren't compiled with these options.".to_owned(),
                )
                .fix("Set \"gentoo.packages\" to \"compile\" to use them for every package."),
            );
        }
    }

    fn licenses(&mut self, options: &Gentoo) {
        let accepted = options.accept_licenses.as_deref().unwrap_or_default();
        let entries = self
            .resolved
            .selections
            .iter()
            .filter_map(|selection| Catalog::get().entry(&selection.key))
            .flat_map(|entry| entry.licenses.iter().map(String::as_str));
        let graphics = self.config.graphics.as_ref();
        let has_video = graphics.is_some_and(|graphics| graphics.video_acceleration == Some(true))
            && self.resolved.has("graphics.gpus.driver.mesa");
        let mut missing: Vec<_> = entries
            .chain(has_video.then_some(VIDEO_LICENSE))
            .filter(|license| !is_accepted(license, accepted))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if missing.is_empty() {
            return;
        }
        let names: Vec<_> = missing.iter().map(|name| format!("\"{name}\"")).collect();
        self.report(
            Diagnostic::error(
                "license_not_accepted",
                LICENSES,
                format!(
                    "Some packages in this config aren't free software. You have to accept their licenses: {}.",
                    names.join(", ")
                ),
            )
            .fix(format!(
                "Read them at https://gitweb.gentoo.org/repo/gentoo.git/tree/licenses. If you agree, add them to \"{LICENSES}\"."
            )),
        );
    }

    fn testing_versions(&mut self, options: &Gentoo) {
        if options.testing == Some(true) {
            return;
        }
        let allowed = options.testing_packages.as_deref().unwrap_or_default();
        for selection in &self.resolved.selections {
            let entry = Catalog::get().entry(&selection.key);
            let packages = entry.map(|entry| &entry.testing).into_iter().flatten();
            for package in packages {
                if allowed.iter().any(|name| name.as_str() == package) {
                    continue;
                }
                self.report(
                    Diagnostic::error(
                        "needs_testing_version",
                        &selection.field,
                        format!("Gentoo is still testing every version of {package}."),
                    )
                    .fix(format!(
                        "To use it anyway, add \"{package}\" to \"gentoo.testing_packages\"."
                    )),
                );
            }
        }
    }

    fn needs_glibc(&mut self) {
        for selection in &self.resolved.selections {
            let Some(entry) = Catalog::get().entry(&selection.key) else {
                continue;
            };
            // Apps from Flathub bring their own glibc.
            let is_from_gentoo = match self.resolved.availability(selection, entry) {
                Availability::Available(sources) => sources
                    .iter()
                    .any(|source| !matches!(source, Source::Flatpak(_))),
                Availability::Unavailable(_) => false,
            };
            if !entry.needs_glibc || !is_from_gentoo {
                continue;
            }
            let name = selection.key.rsplit('.').next().unwrap_or_default();
            self.report(
                Diagnostic::error(
                    "needs_glibc",
                    &selection.field,
                    format!("\"{name}\" only works with glibc, and this system uses musl."),
                )
                .fix("Choose something else, or set \"system_libs.libc\" to \"glibc\"."),
            );
        }
    }
}

fn is_accepted(license: &str, accepted: &[LicenseName]) -> bool {
    let (group, members) = REDISTRIBUTABLE;
    accepted.iter().any(|name| {
        name.as_str() == license || (name.as_str() == group && members.contains(&license))
    })
}
