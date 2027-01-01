//! What the wizard asks, in order. Choices and help texts come from the schema and the catalog, so
//! only the order and the kind of each question are listed here.

use crate::{
    catalog::{Catalog, ValueHelp, explain},
    detect::Hardware,
};

/// How a question is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// One value from a list.
    Choice,
    /// Any number of values from a list.
    Many,
    /// Like `Many`, for a map whose keys are the values.
    Keys,
    /// Yes, no or not set.
    Toggle,
    /// Typed text.
    Line,
    /// Typed values, separated by commas.
    List,
    /// Typed values, separated by spaces, for values that may contain commas.
    Words,
    /// A typed whole number.
    Number,
    /// Whether to set a secret with this name. Its value is asked when installing.
    Secret(&'static str),
    /// A built-in preset.
    Preset,
    /// A disk in this computer, a disk image, or a typed path.
    Disk,
}

/// One question about one config field.
#[derive(Debug, Clone, Copy)]
pub(super) struct Field {
    /// The config field. A number stands for that item of a list.
    pub(super) path: &'static str,
    pub(super) kind: Kind,
}

/// The questions shown together.
#[derive(Debug)]
pub(super) struct Page {
    /// Names its words in the Fluent files.
    pub(super) id: &'static str,
    pub(super) fields: &'static [Field],
}

/// Shortens the list below.
const fn f(path: &'static str, kind: Kind) -> Field {
    Field { path, kind }
}

use Kind::{Choice, Keys, Line, List, Many, Number, Secret, Toggle, Words};

/// Every page in order. The last one has no questions: it shows the plan.
pub(super) const PAGES: &[Page] = &[
    Page {
        id: "preset",
        fields: &[f("extends", Kind::Preset)],
    },
    Page {
        id: "distro",
        fields: &[f("distro.name", Choice), f("distro.release", Line)],
    },
    Page {
        id: "disk",
        fields: &[
            f("disk.target", Kind::Disk),
            f("disk.image.path", Line),
            f("disk.image.format", Choice),
            f("disk.image.size", Line),
            f("disk.scheme", Choice),
            f("disk.filesystem", Choice),
            f("disk.swap.type", Choice),
            f("disk.swap.size", Line),
            f("disk.lvm", Toggle),
        ],
    },
    Page {
        id: "encryption",
        fields: &[
            f("encryption.luks", Toggle),
            f("encryption.unlock", Many),
            f("encryption.passphrase", Secret("disk_passphrase")),
            f("encryption.keyfile", Secret("disk_key")),
            f("encryption.recovery_key", Toggle),
            f("encryption.encrypted_boot", Toggle),
            f("encryption.hibernation", Toggle),
            f("encryption.home", Choice),
        ],
    },
    Page {
        id: "dual-boot",
        fields: &[
            f("dual_boot.system", Choice),
            f("dual_boot.linux_size", Line),
            f("dual_boot.clock", Choice),
        ],
    },
    Page {
        id: "kernel",
        fields: &[
            f("kernel.build", Choice),
            f("kernel.source", Choice),
            f("kernel.variant", Choice),
            f("kernel.version", Line),
            f("kernel.from", Line),
            f("kernel.config.base", Line),
            f("kernel.config.fragments", List),
            f("kernel.patches", List),
            f("kernel.jobs", Number),
            f("kernel.fallback_kernel", Toggle),
            f("init", Choice),
        ],
    },
    Page {
        id: "boot",
        fields: &[
            f("boot.loader", Choice),
            f("boot.firmware", Choice),
            f("boot.secure_boot", Choice),
            f("boot.splash", Toggle),
            f("boot.timeout_seconds", Number),
            f("boot.kernel_parameters", Words),
        ],
    },
    Page {
        id: "locale",
        fields: &[
            f("locale.language", Line),
            f("locale.timezone", Line),
            f("locale.keyboard_layouts", List),
            f("locale.console_keymap", Line),
            f("locale.input_method.framework", Choice),
            f("locale.input_method.engines", Many),
            f("locale.ntp", Toggle),
        ],
    },
    Page {
        id: "graphics",
        fields: &[
            f("graphics.policy", Choice),
            f("graphics.hybrid", Choice),
            f("graphics.video_acceleration", Toggle),
            f("graphics.lib32", Toggle),
            f("graphics.compute", Many),
        ],
    },
    Page {
        id: "hardware",
        fields: &[
            f("hardware.microcode", Toggle),
            f("hardware.firmware_updates", Toggle),
            f("hardware.bluetooth", Toggle),
            f("hardware.power", Choice),
            f("hardware.fingerprint", Toggle),
            f("hardware.guest_tools", Toggle),
            f("hardware.surface", Toggle),
            f("hardware.mobile_broadband", Toggle),
        ],
    },
    Page {
        id: "connections",
        fields: &[
            f("network.hostname", Line),
            f("network.manager", Choice),
            f("audio.server", Choice),
            f("audio.pro_audio", Toggle),
            f("printing.cups", Toggle),
            f("printing.scanning", Toggle),
            f("printing.discovery", Toggle),
        ],
    },
    Page {
        id: "desktop",
        fields: &[
            f("desktop.environments", Many),
            f("desktop.display_manager", Choice),
            f("desktop.file_managers", Many),
        ],
    },
    Page {
        id: "shell",
        fields: &[f("shell.profile", Choice), f("shell.desktop_shell", Choice)],
    },
    Page {
        id: "appearance",
        fields: &[
            f("fonts.families", Many),
            f("fonts.monospace", Choice),
            f("fonts.rendering.hinting", Choice),
            f("fonts.rendering.subpixel", Choice),
            f("themes.theme", Choice),
            f("themes.flavor", Choice),
        ],
    },
    Page {
        id: "dotfiles",
        fields: &[
            f("dotfiles.repo", Line),
            f("dotfiles.ref", Line),
            f("dotfiles.method", Choice),
            f("dotfiles.user", Line),
            f("dotfiles.replace_builtin", Toggle),
        ],
    },
    Page {
        id: "apps",
        fields: &[
            f("apps.catalog", Many),
            f("apps.custom.pacman", List),
            f("apps.file", Line),
            f("package_management.aur_helper", Choice),
            f("package_management.flatpak", Toggle),
            f("package_management.flathub", Toggle),
            f("package_management.snap", Toggle),
            f("package_management.homebrew", Toggle),
        ],
    },
    Page {
        id: "dev",
        fields: &[
            f("dev_envs.envs", Keys),
            f("dev_envs.version_manager", Choice),
            f("dev_envs.language_servers", Toggle),
        ],
    },
    Page {
        id: "security",
        fields: &[
            f("security.firewall", Choice),
            f("security.access_control", Choice),
            f("security.automatic_updates", Toggle),
            f("security.fail2ban", Toggle),
            f("security.usbguard", Toggle),
            f("security.hardened_sysctls", Toggle),
            f("security.ssh.enable", Toggle),
            f("security.ssh.password_login", Toggle),
            f("privacy.tor", Choice),
            f("privacy.randomize_mac", Toggle),
            f("privacy.randomize_hostname", Toggle),
            f("privacy.amnesic.home", Choice),
            f("privacy.amnesic.volatile_journal", Toggle),
        ],
    },
    Page {
        id: "gaming",
        fields: &[
            f("gaming.launchers", Many),
            f("gaming.gamemode", Toggle),
            f("gaming.mangohud", Toggle),
            f("gaming.proton_ge", Toggle),
            f("gaming.wine", Toggle),
            f("gaming.controller_rules", Toggle),
        ],
    },
    Page {
        id: "management",
        fields: &[
            f("config_management.ansible.install", Toggle),
            f("config_management.nix.install", Toggle),
            f("snapshots.tool", Choice),
            f("snapshots.boot_entries", Toggle),
            f("post_install.scripts", List),
        ],
    },
    Page {
        id: "users",
        fields: &[
            f("users.accounts.0.name", Line),
            f("users.accounts.0.password", Secret("password")),
            f("users.accounts.0.admin", Toggle),
            f("users.accounts.0.login_shell", Choice),
            f("users.accounts.0.ssh_keys", List),
            f("users.privilege_tool", Choice),
        ],
    },
    Page {
        id: "review",
        fields: &[],
    },
];

/// The page for Macs, after the one about hardware. Each kind only has the options that fit it.
static INTEL_MAC: Page = Page {
    id: "apple",
    fields: &[
        f("apple.fn_keys", Choice),
        f("apple.broadcom_wifi", Toggle),
        f("apple.wifi_firmware", Toggle),
        f("apple.fan_control", Toggle),
        f("apple.facetime_camera", Toggle),
    ],
};
static APPLE_SILICON: Page = Page {
    id: "apple",
    fields: &[f("apple.experimental", Toggle), f("apple.fn_keys", Choice)],
};

/// The page for Gentoo, after the one that chooses it. Its options decide how packages are made.
static GENTOO: Page = Page {
    id: "gentoo",
    fields: &[
        f("gentoo.packages", Choice),
        f("system_libs.libc", Choice),
        f("gentoo.hardened", Toggle),
        f("gentoo.use", Words),
        f("gentoo.cflags", Line),
        f("gentoo.jobs", Number),
        f("gentoo.testing", Toggle),
        f("gentoo.testing_packages", List),
        f("gentoo.accept_licenses", List),
    ],
};

/// The first page for an installed system. It says how that system is.
static OVERVIEW: Page = Page {
    id: "overview",
    fields: &[],
};

/// Returns the pages to install a system, or to change one. That one has no preset to start from,
/// because it already has a config.
pub(super) fn pages(
    is_change: bool,
    hardware: Option<&Hardware>,
    distro: Option<&str>,
) -> Vec<&'static Page> {
    let mac = hardware
        .filter(|hardware| hardware.is_mac())
        .map(|hardware| {
            if hardware.is_apple_silicon() {
                &APPLE_SILICON
            } else {
                &INTEL_MAC
            }
        });
    let mut pages: Vec<_> = is_change.then_some(&OVERVIEW).into_iter().collect();
    for page in PAGES
        .iter()
        .filter(|page| !is_change || page.id != "preset")
    {
        pages.push(page);
        pages.extend(mac.filter(|_| page.id == "hardware"));
        if page.id == "distro" && distro == Some("gentoo") {
            pages.push(&GENTOO);
        }
    }
    pages
}

/// Returns the path that explains a field, without list positions. Problems write a position as
/// `[0]`, and the form as `.0`.
pub(super) fn help_path(path: &str) -> String {
    let path = path.replace('[', ".").replace(']', "");
    let parts: Vec<_> = path
        .split('.')
        .filter(|part| part.parse::<usize>().is_err())
        .collect();
    parts.join(".")
}

/// Returns the values a field accepts. `chosen` returns the value of another field, for lists that
/// depend on one.
pub(super) fn values<'a>(
    field: &Field,
    chosen: impl Fn(&str) -> Option<&'a str>,
) -> Vec<ValueHelp> {
    match field.path {
        "kernel.source" => kernel_sources(),
        // Each source and framework has its own list in the catalog.
        "kernel.variant" => {
            let source = chosen("kernel.source").unwrap_or("official");
            children(&format!("kernel.{source}"))
        }
        "locale.input_method.engines" => {
            let framework = chosen("locale.input_method.framework").unwrap_or("fcitx5");
            children(&format!("{}.{framework}", field.path))
        }
        path => {
            explain(&help_path(path)).map_or_else(|_| Vec::new(), |explanation| explanation.values)
        }
    }
}

/// Returns the catalog entries directly below `parent`.
fn children(parent: &str) -> Vec<ValueHelp> {
    Catalog::get()
        .children(parent)
        .map(|(id, entry)| ValueHelp {
            value: id.to_owned(),
            summary: entry.summary.clone().unwrap_or_default(),
            recommended: Catalog::get().recommends(&format!("{parent}.{id}")),
        })
        .collect()
}

/// Returns the groups of kernels in the catalog.
fn kernel_sources() -> Vec<ValueHelp> {
    let mut names: Vec<_> = Catalog::get()
        .entries()
        .filter_map(|(path, _)| path.strip_prefix("kernel."))
        .filter_map(|rest| rest.split_once('.').map(|(source, _)| source.to_owned()))
        // What compiles one.
        .filter(|source| source != "build")
        .collect();
    names.dedup();
    names
        .into_iter()
        .map(|value| ValueHelp {
            recommended: Catalog::get().recommends(&format!("kernel.source.{value}")),
            value,
            summary: String::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wizard::text::Text;

    fn fields() -> impl Iterator<Item = &'static Field> {
        let others = [&INTEL_MAC, &APPLE_SILICON, &GENTOO];
        PAGES.iter().chain(others).flat_map(|page| page.fields)
    }

    /// Returns the Fluent key of a field's label.
    fn label(path: &str) -> String {
        format!("field-{}", help_path(path).replace('.', "-"))
    }

    fn mac() -> Hardware {
        let disk = "Disk Size: 500 GB (500000000000 Bytes)";
        crate::detect::macos::apple_silicon("Apple M2", "1", disk, "/dev/nvme0n1").unwrap()
    }

    #[test]
    fn only_macs_have_their_page() {
        let apple = |hardware: &Hardware| {
            let pages = pages(false, Some(hardware), None);
            let place = pages.iter().position(|page| page.id == "apple")?;
            assert_eq!(pages[place - 1].id, "hardware");
            Some(
                pages[place]
                    .fields
                    .iter()
                    .map(|field| field.path)
                    .collect::<Vec<_>>(),
            )
        };
        let mut computer = mac();
        assert_eq!(
            apple(&computer),
            Some(vec!["apple.experimental", "apple.fn_keys"])
        );
        computer.product = Some("Apple Inc. MacBookPro14,1".to_owned());
        computer.cpu.architecture = "x86_64".to_owned();
        let fields = apple(&computer).unwrap();
        assert!(fields.contains(&"apple.fan_control") && !fields.contains(&"apple.experimental"));
        computer.product = Some("Example PC".to_owned());
        assert_eq!(apple(&computer), None);
        assert_eq!(pages(false, None, None).len(), PAGES.len());
    }

    #[test]
    fn only_gentoo_has_its_page() {
        for (distro, expected) in [
            (None, None),
            (Some("arch"), None),
            (Some("gentoo"), Some("distro")),
        ] {
            let pages = pages(false, None, distro);
            let place = pages.iter().position(|page| page.id == "gentoo");
            assert_eq!(
                place.map(|place| pages[place - 1].id),
                expected,
                "{distro:?}"
            );
        }
    }

    #[test]
    fn every_page_and_field_has_words() {
        let text = Text::english();
        for page in PAGES {
            assert!(text.has(&format!("page-{}", page.id)), "{}", page.id);
        }
        for field in fields() {
            assert!(text.has(&label(field.path)), "{}", field.path);
        }
        for page in pages(true, Some(&mac()), Some("gentoo"))
            .into_iter()
            .chain([&INTEL_MAC])
        {
            assert!(text.has(&format!("page-{}", page.id)), "{}", page.id);
        }
        for outside in super::super::system::Outside::ALL {
            assert!(text.has(outside.key()), "{outside:?}");
        }
        for name in crate::config::layers::preset_names() {
            assert!(text.has(&format!("preset-{name}")), "{name}");
        }
    }

    #[test]
    fn every_field_is_a_known_option() {
        for field in fields().filter(|field| field.path != "apps.custom.pacman") {
            let path = help_path(field.path);
            assert!(explain(&path).is_ok(), "{path}");
        }
    }

    #[test]
    fn every_list_question_has_values() {
        for field in fields().filter(|field| matches!(field.kind, Choice | Many | Keys)) {
            assert!(!values(field, |_| None).is_empty(), "{}", field.path);
        }
    }

    #[test]
    fn list_positions_are_left_out_however_they_are_written() {
        assert_eq!(help_path("users.accounts.0.name"), "users.accounts.name");
        assert_eq!(help_path("users.accounts[0].name"), "users.accounts.name");
        assert_eq!(help_path("gaming.launchers[2]"), "gaming.launchers");
    }

    #[test]
    fn kernel_variants_follow_the_source() {
        let variant = f("kernel.variant", Choice);
        let names: Vec<_> = values(&variant, |_| None)
            .into_iter()
            .map(|v| v.value)
            .collect();
        assert!(names.contains(&"lts".to_owned()), "{names:?}");
    }
}
