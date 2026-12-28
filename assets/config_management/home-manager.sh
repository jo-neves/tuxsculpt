# Applies the starter home.nix of each user. Gets the release of Home Manager and the users' names.
set -eu
release=$1
shift

# While installing, systemctl does nothing and reports success.
is_running() {
    ! systemd-detect-virt --quiet --chroot && systemctl --quiet is-active nix-daemon.socket nix-daemon.service
}

if ! is_running; then
    # Nothing starts it while installing. Nix can't isolate its builds inside another system either.
    nix-daemon --option sandbox false </dev/null &
    daemon=$!
    trap 'kill "$daemon"; wait "$daemon" || true' EXIT
    for delay in 1 2 4 8; do
        [ -S /nix/var/nix/daemon-socket/socket ] && break
        sleep "$delay"
    done
fi

for user in "$@"; do
    home=/home/$user
    # Without the variables of this session, which lead to folders of another computer. The script
    # itself is the standard input, so nothing else may read it.
    runuser --user "$user" -- env --ignore-environment --chdir="$home" \
        HOME="$home" USER="$user" LOGNAME="$user" PATH=/usr/local/bin:/usr/bin:/bin LANG=C.UTF-8 \
        nix run "github:nix-community/home-manager/release-$release" -- \
        switch --flake "$home/.config/home-manager" -b before-home-manager </dev/null
done
