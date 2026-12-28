#!/bin/sh
# Written by tuxsculpt. Gives the computer a new name each time it starts. Windows names computers
# like this too, so it doesn't stand out.
set -eu
name="desktop-$(tr -dc a-z0-9 < /dev/urandom | head -c 7)"
echo "$name" > /proc/sys/kernel/hostname
echo "$name" > /etc/hostname
hosts=$(grep -v '^127\.0\.1\.1' /etc/hosts || true)
printf '%s\n127.0.1.1 %s\n' "$hosts" "$name" > /etc/hosts
