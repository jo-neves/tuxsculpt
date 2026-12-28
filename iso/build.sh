#!/bin/sh
# Builds the toolbox with live-build. "cargo xtask toolbox" runs it in a Debian container, with this
# folder at /recipe, the static tuxsculpt at /tuxsculpt, and an empty folder for the results at /out.
# /work keeps downloads, so the next build is faster.
set -eu

RELEASE=trixie
APK_VERSION=3.0.15
APK_SHA256=77d2ce97f739b54eb82162b34c66275df37add1c02c2c6a51c0a130d8f198c41
APK_URL="https://gitlab.alpinelinux.org/api/v4/projects/5/packages/generic/v$APK_VERSION/x86_64/apk.static"

apt-get update --quiet=2
apt-get install --quiet=2 --yes --no-install-recommends live-build curl ca-certificates > /dev/null

cd /work
lb clean --all
rm -rf config auto
lb config \
    --distribution "$RELEASE" \
    --architecture amd64 \
    --archive-areas "main non-free-firmware" \
    --backports true \
    --apt-recommends false \
    --apt-indices false \
    --firmware-chroot false \
    --binary-image iso-hybrid \
    --bootloaders "grub-pc grub-efi" \
    --uefi-secure-boot enable \
    --bootappend-live "boot=live quiet" \
    --chroot-squashfs-compression-type zstd \
    --debian-installer none \
    --memtest none \
    --cache true \
    --iso-application tuxsculpt \
    --iso-publisher tuxsculpt \
    --iso-volume TUXSCULPT \
    --image-name tuxsculpt

# Newer drivers, and the "arch-chroot" and btrfs tools that go with newer systems.
mkdir -p config/apt config/package-lists config/includes.chroot_after_packages \
    config/hooks/normal config/bootloaders/grub-pc
cat > config/apt/preferences <<-END
	Package: linux-image-amd64 linux-base firmware-* arch-install-scripts btrfs-progs
	Pin: release n=$RELEASE-backports
	Pin-Priority: 600
	END
# It adds live-config, which would create a user and change settings at each start.
rm -f config/package-lists/live.list.chroot
grep -v '^#' /recipe/packages > config/package-lists/tuxsculpt.list.chroot
cp -a /recipe/files/. config/includes.chroot_after_packages/
bin=config/includes.chroot_after_packages/usr/local/bin
curl --fail --silent --show-error --location --retry 5 --output "$bin/apk" "$APK_URL"
echo "$APK_SHA256  $bin/apk" | sha256sum --check --quiet
install -m 755 /tuxsculpt "$bin/tuxsculpt"
chmod 755 "$bin"/* config/includes.chroot_after_packages/usr/local/lib/tuxsculpt/prepare
chown -R root:root config/includes.chroot_after_packages
cp /recipe/hook.sh config/hooks/normal/9000-tuxsculpt.hook.chroot
cp /recipe/grub.cfg config/bootloaders/grub-pc/grub.cfg

lb build

# The same system starts from a USB stick, over the network, and in a folder of a running Linux.
rm -f /out/*
cp binary/live/filesystem.squashfs /out/toolbox.squashfs
cp binary/live/vmlinuz-* /out/vmlinuz
cp binary/live/initrd.img-* /out/initrd.img
cp tuxsculpt-amd64.hybrid.iso /out/tuxsculpt.iso
cp chroot.packages.live /out/packages.txt
