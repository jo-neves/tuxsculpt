#!/bin/sh
# Finishes the toolbox. live-build runs it inside.
set -eu

passwd --lock root
echo tuxsculpt > /etc/hostname
printf '127.0.0.1 localhost tuxsculpt\n::1 localhost\n' > /etc/hosts
# Each start gets its own.
: > /etc/machine-id
rm -f /var/lib/dbus/machine-id /etc/ssh/ssh_host_*

systemctl enable NetworkManager.service NetworkManager-wait-online.service \
    tuxsculpt-prepare.service tuxsculpt-unattended.service espeakup.service brltty.service
# They'd change disks or packages while installing.
systemctl mask apt-daily.timer apt-daily-upgrade.timer dpkg-db-backup.timer fstrim.timer \
    e2scrub_all.timer sleep.target suspend.target hibernate.target
