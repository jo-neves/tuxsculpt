#!/bin/sh
# Finishes the toolbox for Macs with a T2 chip. live-build runs it inside.
set -eu

systemctl enable tuxsculpt-apple-firmware.service
# The kernel is set up before initramfs-tools, which then only updates an initramfs that exists.
update-initramfs -c -k all
# They only serve to compile drivers, and the toolbox compiles none.
rm -rf /usr/src/linux-headers-*
