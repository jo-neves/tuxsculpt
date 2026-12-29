# Continues what was prepared in Windows or macOS on the first console, or opens the wizard. Leaving it
# leads to a shell.
if [ "$(tty)" = /dev/tty1 ] && [ -z "${TUXSCULPT_OPENED:-}" ] && ! grep -q 'tuxsculpt\.config=' /proc/cmdline; then
    export TUXSCULPT_OPENED=1
    if grep -qw 'tuxsculpt\.accessible' /proc/cmdline; then
        tuxsculpt continue --plain
    else
        tuxsculpt continue
    fi
    echo 'Run "tuxsculpt continue" to go on, "nmtui" to connect to Wi-Fi, or "tuxsculpt rescue" to repair a system.'
fi
