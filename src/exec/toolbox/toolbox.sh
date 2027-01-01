# Runs a program inside the toolbox. The first arguments are the toolbox's file, an empty folder to
# mount it below, the folder to start the program in, and how many paths of this computer to share.
# Those paths follow, and then the program with its arguments.
#
# It's the first process of its own mount and process namespaces. So nothing else sees these mounts,
# and all of them are gone when it ends, whatever the reason.
set -eu
# tuxsculpt itself never ends with 1, so this tells that it didn't start.
trap 'exit 1' EXIT
toolbox=$1 work=$2 folder=$3 count=$4
shift 4

root=$work/root
mount -t tmpfs -o mode=0755 tuxsculpt "$work"
mkdir "$work/lower" "$work/upper" "$work/work" "$root"
mount -t squashfs -o loop,ro -- "$toolbox" "$work/lower"
# The toolbox itself stays as it is. What's written to it goes to memory.
mount -t overlay -o "lowerdir=$work/lower,upperdir=$work/upper,workdir=$work/work" tuxsculpt "$root"

mount -t proc proc "$root/proc"
for name in dev sys; do
    mount --rbind "/$name" "$root/$name"
done
mount -t tmpfs -o mode=0755 tuxsculpt "$root/run"
# udev says when the names of new partitions are there.
if [ -d /run/udev ]; then
    mkdir "$root/run/udev"
    mount --bind /run/udev "$root/run/udev"
fi
rm -f "$root/etc/resolv.conf"
cp -L /etc/resolv.conf "$root/etc/resolv.conf"

mkdir -p "$root$folder"
while [ "$count" -gt 0 ]; do
    if [ -d "$1" ]; then
        mkdir -p "$root$1"
    else
        mkdir -p "$root$(dirname "$1")"
        [ -e "$root$1" ] || : > "$root$1"
    fi
    mount --rbind "$1" "$root$1"
    shift
    count=$((count - 1))
done

cd /
# Only a failure says anything that people need. The input is for the program.
if ! chroot "$root" /usr/local/lib/tuxsculpt/prepare < /dev/null > "$work/prepare.log" 2>&1; then
    cat "$work/prepare.log" >&2
    exit 1
fi
exec chroot "$root" env --chdir="$folder" "$@"
