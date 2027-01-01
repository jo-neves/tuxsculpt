#!/bin/bash
# Installs 1 programming tool in the home folder of the user who runs it, the way its own community
# does. The first argument is one of the recipes at the end. A version can be left out for the
# newest one. Running a recipe again is safe.
set -euo pipefail
. /etc/profile.d/tuxsculpt-tools.sh

programs=$HOME/.local/bin
apps=$HOME/.local/opt
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$programs" "$apps"
# The folder may be new, and opam on Alpine runs "apk", which only root's PATH has.
PATH=$programs:$PATH:/usr/sbin:/sbin
# Some install scripts leave files in the folder they start in.
cd "$work"

fail() {
    echo "$1" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null
}

# Prints what's at an address, or saves it as the 2nd argument.
fetch() {
    curl --fail --silent --show-error --location --proto '=https' --output "${2:--}" -- "$1"
}

# Prints the processor's name: $1 on x86-64, $2 on ARM.
processor() {
    case $(uname -m) in
    x86_64) echo "$1" ;;
    aarch64) echo "$2" ;;
    *) fail "There's no version for this processor." ;;
    esac
}

# Prints a version as a regular expression that also matches its patch releases.
releases_of() {
    local version=$1
    case $version in '' | latest | lts) version='[0-9]+' ;; *) version=${version//./\\.} ;; esac
    echo "$version(\\.[0-9]+)*"
}

# Prints the newest version in a list, 1 on each line, that belongs to the version $1.
newest_of() {
    grep -xE "$(releases_of "$1")" | sort -V | tail -n 1 || true
}

# Downloads an archive ($1), checks its SHA-256 checksum ($2), and unpacks it as the app $3.
unpack() {
    fetch "$1" "$work/archive"
    echo "$2  $work/archive" | sha256sum -c - >/dev/null ||
        fail "The file at $1 doesn't match its checksum, so it wasn't used."
    mkdir "$work/app"
    # Bash ignores "set -e" when the caller checks the result, so these check it themselves.
    tar -xf "$work/archive" -C "$work/app" "${@:4}" || fail "The file at $1 couldn't be unpacked."
    rm -rf -- "${apps:?}/$3"
    mv -- "$work/app" "$apps/$3" || fail "$3 couldn't be moved to $apps."
}

# Runs the install script of a project.
vendor() {
    fetch "$1" "$work/install"
    bash "$work/install" "${@:2}"
}

rust() {
    local toolchain=${1:-stable}
    # rustup has no toolchain with that name.
    [ "$toolchain" != latest ] || toolchain=stable
    if has rustup; then
        rustup default "$toolchain"
        return
    fi
    local options=(-y --no-modify-path --default-toolchain "$toolchain")
    if has rustup-init; then
        rustup-init "${options[@]}"
    else
        vendor https://sh.rustup.rs "${options[@]}"
    fi
}

go_language() {
    local index version file sum
    index=$(fetch 'https://go.dev/dl/?mode=json&include=all')
    version=$(grep -oE "\"version\": \"go$(releases_of "${1:-}")\"" <<<"$index" | cut -d '"' -f 4 | head -n 1 || true)
    [ -n "$version" ] || fail "Couldn't find Go${1:+ $1}."
    file=$version.linux-$(processor amd64 arm64).tar.gz
    sum=$(fetch "https://dl.google.com/go/$file.sha256")
    unpack "https://dl.google.com/go/$file" "$sum" go --strip-components=1
    ln -sf -- "$apps/go/bin/go" "$apps/go/bin/gofmt" "$programs"
}

# Unpacks the first archive in a JSON index ($1) whose address matches $2, as the app $3.
from_index() {
    local found
    found=$(fetch "$1" | tr -d ' \n' | grep -oE "\"tarball\":\"[^\"]*$2[^\"]*\",\"shasum\":\"[0-9a-f]+\"" | head -n 1 || true)
    [ -n "$found" ] || return 1
    unpack "$(cut -d '"' -f 4 <<<"$found")" "$(cut -d '"' -f 8 <<<"$found")" "${@:3}"
}

zig_language() {
    local processor
    processor=$(processor x86_64 aarch64)
    from_index https://ziglang.org/download/index.json \
        "(linux-$processor|$processor-linux)-$(releases_of "${1:-}")\.tar" zig --strip-components=1 ||
        fail "Couldn't find Zig${1:+ $1}."
    ln -sf -- "$apps/zig/zig" "$programs"
}

zls() {
    local version
    version=$(zig version)
    from_index "https://releases.zigtools.org/v1/zls/select-version?zig_version=$version&compatibility=only-runtime" \
        "$(processor x86_64 aarch64)-linux" zls || fail "There's no zls for Zig $version."
    ln -sf -- "$apps/zls/zls" "$programs"
}

coursier() {
    if ! has cs; then
        fetch "https://github.com/coursier/coursier/releases/latest/download/cs-$(processor x86_64 aarch64)-pc-linux-static.gz" |
            gzip -d >"$work/cs"
        install -m 0755 -- "$work/cs" "$programs/cs"
    fi
    cs install --quiet --dir "$programs" "$@"
}

scala() {
    local version=${1:-}
    [ "$version" != latest ] || version=
    coursier "scala${version:+:$version}" "scalac${version:+:$version}"
}

sdkman() {
    local tool=$1 version=${2:-}
    # The folder alone can be left from a download that failed.
    [ -f "$HOME/.sdkman/bin/sdkman-init.sh" ] || vendor 'https://get.sdkman.io?rcupdate=false'
    # Its functions use variables that aren't set.
    set +eu
    . "$HOME/.sdkman/bin/sdkman-init.sh"
    # Kotlin and others need any Java, so a chosen version stays.
    if [ -z "$version" ] && [ -d "$HOME/.sdkman/candidates/$tool/current" ]; then
        return
    fi
    if [[ $version =~ ^[0-9.+]+$ ]]; then
        local platform vendor=
        [ "$tool" != java ] || vendor=-tem
        platform=$(cat "$HOME/.sdkman/var/platform")
        version=$(fetch "https://api.sdkman.io/2/candidates/$tool/$platform/versions/all" |
            tr , '\n' | grep -E "^$(sed 's/[.+]/\\&/g' <<<"$version")([.+][0-9.+]+)?$vendor$" | sort -V | tail -n 1)
        [ -n "$version" ] || fail "SDKMAN! has no $tool $2."
    fi
    [ "$version" != latest ] || version=
    sdkman_auto_answer=true sdk install "$tool" $version
    [ -e "$HOME/.sdkman/candidates/$tool/current/bin" ] || fail "SDKMAN! couldn't install $tool $version."
}

clojure() {
    local release=latest/download version=${1:-}
    if [ -n "$version" ] && [ "$version" != latest ]; then
        # Its releases have a 4th number, such as 1.12.3.1577.
        version=$(git ls-remote --tags https://github.com/clojure/brew-install |
            sed 's|.*refs/tags/||' | newest_of "$version")
        [ -n "$version" ] || fail "There's no Clojure $1."
        release=download/$version
    fi
    vendor "https://github.com/clojure/brew-install/releases/$release/linux-install.sh" --prefix "$HOME/.local"
}

leiningen() {
    fetch https://codeberg.org/leiningen/leiningen/raw/branch/stable/bin/lein "$work/lein"
    install -m 0755 -- "$work/lein" "$programs/lein"
    # The first run downloads the rest.
    lein version
}

clojure_lsp() {
    fetch "https://github.com/clojure-lsp/clojure-lsp/releases/latest/download/clojure-lsp-native-linux-$(processor amd64 aarch64).zip" "$work/lsp.zip"
    unzip -q -o "$work/lsp.zip" -d "$programs"
}

# Prints the newest stable version of .NET. The install script only knows the newest of each kind of
# support, and either kind can be the older one.
newest_dotnet() {
    fetch https://builds.dotnet.microsoft.com/dotnet/release-metadata/releases-index.json | tr -d ' \r\n' |
        grep -oE '"channel-version":"[0-9.]+"[^{}]*"support-phase":"(active|maintenance)"' |
        cut -d '"' -f 4 | sort -V | tail -n 1 || true
}

dotnet_sdk() {
    local version=${1:-lts}
    case $version in
    lts) set -- --channel LTS ;;
    latest)
        version=$(newest_dotnet)
        [ -n "$version" ] || fail "Couldn't find the newest version of .NET."
        set -- --channel "$version"
        ;;
    *.*.*) set -- --version "$version" ;;
    *.*) set -- --channel "$version" ;;
    *) set -- --channel "$version.0" ;;
    esac
    vendor https://dot.net/v1/dotnet-install.sh --install-dir "$HOME/.dotnet" --no-path "$@"
}

ocaml() {
    local version=${1:-}
    [ "$version" != latest ] || version=
    if [ -d "$HOME/.opam" ]; then
        opam update --yes
    else
        # The new system may not allow the sandbox yet.
        opam init --yes --bare --no-setup --disable-sandboxing
    fi
    if [ -n "$version" ]; then
        # opam only knows whole versions, such as 5.3.0.
        version=$(opam switch list-available ocaml-base-compiler |
            awk '$1 == "ocaml-base-compiler" { print $2 }' | newest_of "$version")
        [ -n "$version" ] || fail "There's no OCaml $1."
    fi
    if ! opam switch list --short | grep -qx default; then
        opam switch create --yes default "ocaml-base-compiler${version:+.$version}"
    elif [ -n "$version" ]; then
        opam install --yes --switch default --update-invariant "ocaml-base-compiler.$version"
    fi
}

# Its version 1.26.1 says that it builds with every newer stdune, but it doesn't:
# https://github.com/ocaml/ocaml-lsp/issues/2236
ocaml_lsp() {
    opam install --yes ocaml-lsp-server || opam install --yes ocaml-lsp-server 'stdune<3.25'
}

ghcup_tool() {
    local tool=$1 version=${2:-recommended}
    if ! has ghcup; then
        BOOTSTRAP_HASKELL_NONINTERACTIVE=1 BOOTSTRAP_HASKELL_MINIMAL=1 \
            vendor https://get-ghcup.haskell.org
        PATH=$HOME/.ghcup/bin:$PATH
    fi
    ghcup install "$tool" --set "$version"
}

jdtls() {
    local folder=https://download.eclipse.org/jdtls/snapshots file sum
    file=$(fetch "$folder/latest.txt")
    sum=$(fetch "$folder/$file.sha256" | cut -d ' ' -f 1)
    unpack "$folder/$file" "$sum" jdtls
    ln -sf -- "$apps/jdtls/bin/jdtls" "$programs"
}

python() {
    local version=${1:-}
    [ "$version" != latest ] || version=
    uv python install --default ${version:+"$version"}
}

# Its installer would ask first, and use a folder that only root can write to.
starship() {
    vendor https://starship.rs/install.sh --yes --bin-dir "$programs"
}

# Its installer would use the folder it starts in, which is removed at the end.
chezmoi() {
    vendor https://get.chezmoi.io -b "$programs"
}

phoenix() {
    mix local.hex --force
    mix local.rebar --force
    mix archive.install --force hex phx_new
}

main() {
    local recipe=$1
    shift
    case $recipe in
    vendor) vendor "$@" ;;
    npm) npm install --global --no-fund --no-audit --prefix "$HOME/.local" "$@" ;;
    uv-python) python "$@" ;;
    uv-tool) uv tool install "$@" ;;
    rust) rust "$@" ;;
    rust-component) rustup component add "$@" ;;
    go) go_language "$@" ;;
    go-tool) GOBIN=$programs go install "$@" ;;
    zig) zig_language "$@" ;;
    zls) zls ;;
    coursier) coursier "$@" ;;
    scala) scala "$@" ;;
    sdkman) sdkman "$@" ;;
    clojure) clojure "$@" ;;
    leiningen) leiningen ;;
    clojure-lsp) clojure_lsp ;;
    dotnet) dotnet_sdk "$@" ;;
    # Tools are made for 1 version of .NET, and there may only be a newer one.
    dotnet-tool) dotnet tool install --global --allow-roll-forward "$@" ;;
    ocaml) ocaml "$@" ;;
    opam) opam install --yes "$@" ;;
    ocaml-lsp) ocaml_lsp ;;
    ghcup) ghcup_tool "$@" ;;
    jdtls) jdtls ;;
    gem) gem install --user-install --no-document --bindir "$programs" "$@" ;;
    composer) composer global require --no-interaction "$@" ;;
    phoenix) phoenix ;;
    starship) starship ;;
    chezmoi) chezmoi ;;
    *) fail "There's no recipe named $recipe." ;;
    esac
}

# This script is itself read from the standard input, so no program may read from there.
main "$@" </dev/null
