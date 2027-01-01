//! Boot menus that a script writes again after each kernel update, where kernels have new names then.

use super::{Startup, add_kernels, entry_token, kernel};
use crate::{
    exec::{Failure, target::chroot::Chroot},
    resolve::Resolved,
};

/// How a bootloader writes its menu.
pub(super) struct Style {
    /// Goes into the names of the scripts.
    pub(super) name: &'static str,
    /// The name of the file with the menu.
    pub(super) menu: &'static str,
    /// What awk does with each of kernel-install's entries. It has the fields in `value`, the paths
    /// of the initramfs images in `modules`, 1 on each line, and the partition in `volume`.
    pub(super) print: &'static str,
}

/// Sets up the menu for the distros where each kernel update has a new name. A script writes the
/// menu again whenever kernel-install adds or removes a kernel. `text` has the name of the partition
/// with the kernels, and what comes before and after the entries.
pub(super) fn keep_menu(
    chroot: Chroot,
    resolved: &Resolved,
    startup: &Startup,
    style: &Style,
    text: (&str, &str, &str),
    folders: &[String],
) -> Result<(), Failure> {
    let entries = format!("{}/loader/entries", startup.kernels);
    let script = menu_script(style, (&entries, &entry_token(resolved)), text, folders);
    let name = style.name;
    // kernel-install runs it after it added or removed a kernel.
    chroot.write(
        &format!("/etc/kernel/install.d/95-{name}.install"),
        "0755",
        script,
    )?;
    if resolved.target.distro.uses_apt() {
        for (path, hook) in apt_hooks(name) {
            chroot.write(&path, "0755", hook)?;
        }
    }
    add_kernels(chroot, resolved, startup)?;
    // kernel-install can succeed when a script of its fails.
    folders.iter().try_for_each(|folder| {
        let menu = format!("{folder}/{}", style.menu);
        let initramfs = ["--quiet", "--extended-regexp", "--"];
        let args = initramfs
            .into_iter()
            .chain(["(initrd|module_path:) ", &menu]);
        chroot.run("grep", args).map(|_| ())
    })
}

/// Debian's and Ubuntu's kernels only tell kernel-install about themselves when systemd-boot's
/// package is there. These do the same after a kernel or its initramfs changed.
fn apt_hooks(name: &str) -> [(String, &'static str); 3] {
    [
        (format!("/etc/kernel/postinst.d/zz-{name}"), ADD_HOOK),
        (format!("/etc/initramfs/post-update.d/{name}"), ADD_HOOK),
        (format!("/etc/kernel/postrm.d/zz-{name}"), REMOVE_HOOK),
    ]
}

const ADD_HOOK: &str = "#!/bin/sh
# Written by tuxsculpt. Adds a kernel to the boot menu.
set -eu
kernel=\"/boot/vmlinuz-$1\"
initramfs=\"/boot/initrd.img-$1\"
# The kernel is installed first, and can't start without its initramfs.
[ -f \"$kernel\" ] && [ -f \"$initramfs\" ] || exit 0
kernel-install add \"$1\" \"$kernel\" \"$initramfs\" >&2
";
const REMOVE_HOOK: &str = "#!/bin/sh
# Written by tuxsculpt. Removes a kernel from the boot menu.
set -eu
kernel-install remove \"$1\" >&2
";

/// Returns the script that turns kernel-install's entries into the menu, and writes it to each of
/// `folders`. The kernel that `tuxsculpt` compiled comes first, and then the newest one.
pub(super) fn menu_script(
    style: &Style,
    (entries, token): (&str, &str),
    (volume, start, end): (&str, &str, &str),
    folders: &[String],
) -> String {
    let folders = folders.join(" ");
    let own = kernel::NAME;
    let Style { menu, print, .. } = style;
    format!(
        r#"#!/bin/sh
# Written by tuxsculpt. Lists every kernel that kernel-install added in the boot menu.
set -eu
umask 077
menu() {{
    cat <<'END'
{start}END
    {{
        find {entries} -name '{token}-*{own}.conf'
        find {entries} -name '{token}-*.conf' ! -name '*{own}.conf' | sort --version-sort --reverse
    }} | while read -r entry; do
        awk -v volume='{volume}' '
            {{ key = $1; sub(/^[^ \t]+[ \t]+/, "") }}
            key == "initrd" {{ modules = modules $0 "\n"; next }}
            {{ value[key] = $0 }}
            END {{
                {print}
            }}' "$entry"
    done
    cat <<'END'
{end}END
}}
for folder in {folders}; do
    # Half a menu would start nothing.
    menu > "$folder/{menu}.new"
    mv "$folder/{menu}.new" "$folder/{menu}"
done
"#
    )
}
