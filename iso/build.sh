#!/bin/sh
# Builds the toolbox with live-build. "cargo xtask toolbox" runs it in a Debian container, with this
# folder at /recipe, the static tuxsculpt at /tuxsculpt, and an empty folder for the results at /out.
# /work keeps downloads, so the next build is faster. With VARIANT=t2, it has the kernel for Macs with
# a T2 chip, which isn't signed for Secure Boot.
set -eu

. /recipe/versions
APK_SHA256=77d2ce97f739b54eb82162b34c66275df37add1c02c2c6a51c0a130d8f198c41
APK_URL="https://gitlab.alpinelinux.org/api/v4/projects/5/packages/generic/v$APK_VERSION/x86_64/apk.static"
T2_REPO=https://adityagarg8.github.io/t2-ubuntu-repo
T2_KERNELS="https://github.com/AdityaGarg8/t2-ubuntu-repo/releases/download/$RELEASE"
T2_KEY=9F9873A566A73E27CFF0294FE2E496114ACDBFD4

case "$VARIANT" in
standard)
    secure_boot=enable
    kernel=linux-image
    flavour=amd64
    parameters=
    first_packages=
    ;;
t2)
    secure_boot=disable
    # Together, they're the name of the package.
    kernel=linux
    flavour=t2
    parameters=" intel_iommu=on iommu=pt pm_async=off"
    # The first packages from its repo already come over HTTPS.
    first_packages=--include=ca-certificates
    ;;
*)
    echo "There's no variant named \"$VARIANT\"." >&2
    exit 2
    ;;
esac

apt-get update --quiet=2
apt-get install --quiet=2 --yes --no-install-recommends live-build curl ca-certificates gpg gpg-agent > /dev/null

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
    --uefi-secure-boot "$secure_boot" \
    --linux-packages "$kernel" \
    --linux-flavours "$flavour" \
    --bootappend-live "boot=live quiet$parameters" \
    --chroot-squashfs-compression-type zstd \
    --debian-installer none \
    --debootstrap-options "$first_packages" \
    --memtest none \
    --cache true \
    --iso-application tuxsculpt \
    --iso-publisher tuxsculpt \
    --iso-volume TUXSCULPT \
    --image-name tuxsculpt

# Newer drivers, and the "arch-chroot" and btrfs tools that go with newer systems.
mkdir -p config/apt config/package-lists config/includes.chroot_after_packages \
    config/hooks/normal config/bootloaders/grub-pc config/includes.binary/tuxsculpt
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
chmod 755 "$bin"/* config/includes.chroot_after_packages/usr/local/lib/tuxsculpt/*
chown -R root:root config/includes.chroot_after_packages
if [ "$VARIANT" = t2 ]; then
    mkdir -p config/archives
    curl --fail --silent --show-error --location --retry 5 --output t2.asc "$T2_REPO/KEY.gpg"
    # Only this key, whatever else the file has.
    export GNUPGHOME=/tmp/t2-key
    mkdir -m 700 "$GNUPGHOME"
    gpg --quiet --import t2.asc
    gpg --armor --export "$T2_KEY" > config/archives/t2.key.chroot
    test -s config/archives/t2.key.chroot
    printf 'deb %s ./\ndeb %s ./\n' "$T2_REPO" "$T2_KERNELS" > config/archives/t2.list.chroot
    grep -v '^#' /recipe/packages-t2 >> config/package-lists/tuxsculpt.list.chroot
    cp -a /recipe/files-t2/. config/includes.chroot_after_packages/
    chown -R root:root config/includes.chroot_after_packages
    cp /recipe/hook-t2.sh config/hooks/normal/9001-t2.hook.chroot
fi
# "tuxsculpt make-usb" replaces this file while it writes the ISO. It has to be exactly what
# "src/host/handover.rs" expects.
mark=tuxsculpt-handover-1
{
    echo "$mark"
    yes '' | head --bytes $((1048576 - ${#mark} - 1))
} > config/includes.binary/tuxsculpt/handover
cp /recipe/hook.sh config/hooks/normal/9000-tuxsculpt.hook.chroot
cp /recipe/grub.cfg config/bootloaders/grub-pc/grub.cfg
if [ "$VARIANT" = t2 ]; then
    # live-build only knows the names of Debian's own kernels. GRUB finds others with this module.
    sed -i -e '1i insmod regexp' -e 's|@KERNEL_LIVE@|/live/vmlinuz-*|' \
        -e 's|@INITRD_LIVE@|/live/initrd.img-*|' config/bootloaders/grub-pc/grub.cfg
fi

lb build

# The same system starts from a USB stick, over the network, and in a folder of a running Linux.
# "sources.sh" leaves a folder here, which belongs to the last build.
rm -rf /out/*
cp binary/live/filesystem.squashfs /out/toolbox.squashfs
cp binary/live/vmlinuz-* /out/vmlinuz
cp binary/live/initrd.img-* /out/initrd.img
cp tuxsculpt-amd64.hybrid.iso /out/tuxsculpt.iso
cp chroot.packages.live /out/packages.txt
if [ "$VARIANT" = standard ]; then
    # WSL has its own kernel, so everything for real hardware stays out.
    tar --create --gzip --file /out/toolbox-wsl.tar.gz --directory chroot --numeric-owner \
        --exclude './boot/*' --exclude './dev/*' --exclude './proc/*' --exclude './sys/*' \
        --exclude './run/*' --exclude './tmp/*' --exclude './usr/lib/firmware' \
        --exclude './usr/lib/modules' .
fi
