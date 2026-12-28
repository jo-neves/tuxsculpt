#!/bin/bash
# Collects the source code of everything in the toolbox. Whoever publishes the toolbox has to publish
# it too, because most of it is under the GPL. "cargo xtask toolbox sources" runs it in a Debian
# container after build.sh, with this folder at /recipe, build.sh's /work, and an empty folder for the
# results at /out. With LIST_ONLY=yes, it only checks that all of it can still be downloaded.
set -euo pipefail
# Otherwise a package that can't be read would only be missing from the result.
shopt -s inherit_errexit

. /recipe/versions

export DEBIAN_FRONTEND=noninteractive
apt-get update --quiet=2
apt-get install --quiet=2 --yes --no-install-recommends curl ca-certificates xz-utils > /dev/null

# The same releases that live-build uses. The image only has the first 3, without their sources.
sed -i -e 's/^Types: .*/Types: deb-src/' -e 's/^Components: .*/Components: main non-free-firmware/' \
    -e "s/^Suites: $RELEASE $RELEASE-updates$/& $RELEASE-backports/" /etc/apt/sources.list.d/debian.sources
apt-get update --quiet=2

# Other files, one "<name> <URL>" on each line.
others=("apk-tools-$APK_VERSION.tar.gz https://gitlab.alpinelinux.org/alpine/apk-tools/-/archive/v$APK_VERSION/apk-tools-v$APK_VERSION.tar.gz")
packages=()
# shellcheck disable=SC2016 # dpkg fills these in.
format='${source:Package} ${source:Version}\n${Built-Using}, ${Static-Built-Using}\n'
# What a package was built with, such as GRUB in its signed version, is a source of its own.
sources=$(
    {
        dpkg-query --admindir=/work/chroot/var/lib/dpkg --show --showformat="$format"
        # The bootloaders are only on the ISO.
        for package in /work/cache/packages.binary/*.deb; do
            dpkg-deb --show --showformat="$format" "$package"
        done
    } |
        sed -E 's/, */\n/g' | sed -E 's/ \(= ([^)]*)\)/ \1/' | grep -E '^[a-z0-9]' | sort -u
)
while read -r name version; do
    case "$name" in
    linux-upstream)
        # The kernel for Macs with a T2 chip, like 7.4.0-1. Its patches are in a repo with tags like
        # v7.4-1.
        kernel=${version%-*}
        kernel=${kernel%.0}
        others+=(
            "linux-$kernel.tar.xz https://cdn.kernel.org/pub/linux/kernel/v${kernel%%.*}.x/linux-$kernel.tar.xz"
            "t2linux-$kernel-${version##*-}.tar.gz https://github.com/t2linux/T2-Debian-and-Ubuntu-Kernel/archive/refs/tags/v$kernel-${version##*-}.tar.gz"
        )
        ;;
    # A script and a package without files. They're their own source.
    apple-firmware-script | linux-t2) ;;
    *) packages+=("$name=$version") ;;
    esac
done <<< "$sources"

mkdir /tmp/sources
cd /tmp/sources
if [ "${LIST_ONLY:-}" = yes ]; then
    apt-get source --print-uris --only-source "${packages[@]}" > /out/sources.txt
    for other in "${others[@]}"; do
        curl --fail --silent --show-error --location --head --output /dev/null "${other#* }"
        echo "$other" >> /out/sources.txt
    done
    exit
fi
apt-get source --quiet=2 --option APT::Sandbox::User=root --download-only --only-source "${packages[@]}"
for other in "${others[@]}"; do
    curl --fail --silent --show-error --location --retry 5 --output "${other%% *}" "${other#* }"
done
# A part that's left from a longer archive would end up in this one.
rm -f /out/toolbox-source.tar.*
# GitHub takes files of up to 2 GiB.
tar --create . | split --bytes=1900M --numeric-suffixes=1 --suffix-length=1 - "/out/toolbox-source.tar."
