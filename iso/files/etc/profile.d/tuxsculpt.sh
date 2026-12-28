# Opens the wizard on the first console. Leaving it leads to a shell.
if [ "$(tty)" = /dev/tty1 ] && [ -z "${TUXSCULPT_OPENED:-}" ] && ! grep -q 'tuxsculpt\.config=' /proc/cmdline; then
    export TUXSCULPT_OPENED=1
    if grep -qw 'tuxsculpt\.accessible' /proc/cmdline; then
        tuxsculpt wizard --plain
    else
        tuxsculpt wizard
    fi
    echo 'Run "tuxsculpt" to open the wizard again, "nmtui" to connect to Wi-Fi, or "tuxsculpt rescue" to repair a system.'
fi
