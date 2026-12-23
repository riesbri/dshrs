#!/bin/sh
# Install dshrs from its GitHub Releases:
#
#   curl -fsSL https://raw.githubusercontent.com/riesbri/dshrs/main/scripts/install.sh | sh
#
# Needs only curl, tar and a SHA-256 utility. Everything runs from main, on the
# last line, so a truncated download runs nothing.
set -eu
umask 077

fail() { echo "$*" >&2; exit 2; }

# Prints one string field of the flat compatibility manifest.
field() { sed -n 's/^ *"'"$2"'": *"\([^"]*\)".*/\1/p' "$1" | head -n 1; }

fetch() { curl -fsSL --proto '=https' --tlsv1.2 --retry 2 --connect-timeout 15 "$@"; }

# Reads GitHub's release list and prints the newest eligible tag. Text inside
# release notes cannot match: its quotes are escaped.
newest() {
    tr ',{}' '\n\n\n' | awk -v channel="$1" '
        /^[ \t]*"tag_name": *"/ { split($0, part, "\""); tag = part[4]; draft = "" }
        /^[ \t]*"draft": *(true|false)/ { draft = ($0 ~ /true/) ? "yes" : "no" }
        /^[ \t]*"prerelease": *(true|false)/ {
            if (tag != "" && draft == "no" && (channel == "preview" || $0 ~ /false/)) print tag
            tag = ""
        }' |
        grep -E '^v(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$' |
        sed 's/^v//' | sort -t . -k 1,1n -k 2,2n -k 3,3n | tail -n 1
}

tmp=
stage=
lock=
cleanup() {
    if [ -n "$stage" ]; then rm -rf "$stage"; fi
    if [ -n "$tmp" ]; then rm -rf "$tmp"; fi
    if [ -n "$lock" ]; then rmdir "$lock" 2>/dev/null || :; fi
}

run_setup() {
    # Piped installs have the script itself on stdin: ask on the terminal if there is one.
    input=/dev/null
    if (: </dev/tty) 2>/dev/null; then input=/dev/tty; fi
    if ! "$entry" setup <"$input"; then
        echo 'dshrs is installed, but setup failed; fix the problem above, then run `dshrs setup` or this installer again. No existing data was removed.' >&2
        [ "$os" != Darwin ] || echo 'The simplest fix on a Mac is the DeepSeek Harness desktop app: https://www.deepseek.com/en/download/' >&2
        exit 1
    fi
}

finish() {
    echo "$1"
    case ":$PATH:" in
        *":$HOME/.local/bin:"*) echo 'Run `dshrs` in a project to start.' ;;
        *) printf 'Add it to your PATH, then run `dshrs` in a project:\n  export PATH="$HOME/.local/bin:$PATH"\n' ;;
    esac
}

main() {
    repo=riesbri/dshrs
    channel=preview
    # A checkout or a downloaded release carries a manifest beside the script. Piped
    # into sh, $0 is not this file, so nothing in the current directory is read.
    manifest=${1:-}
    if [ -z "$manifest" ] && [ "${0##*/}" = install.sh ] && [ -f "$0" ]; then
        dir=$(CDPATH= cd "$(dirname "$0")" && pwd)
        for candidate in "$dir/compatibility.json" "$dir/../distribution/compatibility.json"; do
            if [ -r "$candidate" ]; then manifest=$candidate; break; fi
        done
    fi
    if [ -n "$manifest" ]; then
        [ -r "$manifest" ] || fail "Compatibility manifest is not readable: $manifest"
        repo=$(field "$manifest" github_repository)
        channel=$(field "$manifest" release_channel)
    fi
    repo=${DSHRS_GITHUB_REPO:-$repo}
    case "$repo" in */*/*|/*|*/|*[!A-Za-z0-9._/-]*|'') fail "Invalid GitHub repository: $repo" ;; */*) ;; *) fail "Invalid GitHub repository: $repo" ;; esac
    case "$channel" in preview|stable) ;; *) fail "Unsupported release channel: $channel." ;; esac

    os=$(uname -s)
    arch=$(uname -m)
    case "$os:$arch" in
        Darwin:arm64|Darwin:aarch64) target=aarch64-apple-darwin ;;
        Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-gnu ;;
        Linux:x86_64|Linux:amd64) target=x86_64-unknown-linux-gnu ;;
        *) fail "Unsupported platform: $os/$arch" ;;
    esac
    case "$os" in
        Darwin) root=${XDG_DATA_HOME:-"$HOME/Library/Application Support"}/dshrs ;;
        *) root=${XDG_DATA_HOME:-"$HOME/.local/share"}/dshrs ;;
    esac
    entry="$HOME/.local/bin/dshrs"
    if [ -e "$entry" ] || [ -L "$entry" ]; then
        if [ ! -L "$entry" ] || [ "$(readlink "$entry")" != "$root/current/dshrs" ]; then
            fail "Refusing to replace an existing unrelated PATH entry: $entry"
        fi
    fi
    if [ -e "$root/current" ] || [ -L "$root/current" ]; then
        # Retry setup only for the exact layout created by this installer.
        [ -L "$root/current" ] || fail 'Existing current is not a managed symlink.'
        current=$(readlink "$root/current")
        case "$current" in "$root"/versions/*) version=${current#"$root"/versions/} ;; *) fail 'Existing current does not point to a managed version.' ;; esac
        case "$version" in ''|.|..|*/*) fail 'Invalid managed version path.' ;; esac
        [ -d "$current" ] && [ ! -L "$current" ] && [ -x "$current/dshrs" ] || fail 'Managed version is missing or invalid; no files were changed.'
        mkdir -p "$HOME/.local/bin"
        [ -L "$entry" ] || ln -s "$root/current/dshrs" "$entry"
        run_setup
        finish "dshrs $version is already installed; use \`dshrs update\` for a newer version."
        return
    fi

    command -v curl >/dev/null 2>&1 || fail 'curl is required.'
    command -v tar >/dev/null 2>&1 || fail 'tar is required.'
    if command -v shasum >/dev/null 2>&1; then sha='shasum -a 256'
    elif command -v sha256sum >/dev/null 2>&1; then sha=sha256sum
    else fail 'shasum or sha256sum is required.'; fi

    trap cleanup EXIT
    trap 'exit 130' HUP INT TERM
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/dshrs-install.XXXXXX")
    fetch -H 'Accept: application/vnd.github+json' "https://api.github.com/repos/$repo/releases?per_page=100" >"$tmp/releases" ||
        fail "Could not read the releases of $repo. Check your connection and retry."
    version=$(newest "$channel" <"$tmp/releases")
    [ -n "$version" ] || fail "No valid published $channel release found."

    asset="dshrs-$version-$target.tar.gz"
    echo "Downloading dshrs $version for $target…"
    for file in "$asset" "$asset.sha256"; do
        fetch -o "$tmp/$file" "https://github.com/$repo/releases/download/v$version/$file" || fail "Could not download $file."
    done
    (cd "$tmp" && $sha -c "$asset.sha256" >/dev/null) || fail 'Release archive SHA-256 verification failed.'
    # Only regular files at the top level: nothing can be extracted elsewhere.
    names=$(tar -tzf "$tmp/$asset" | sort)
    if printf '%s\n' "$names" | grep -q '[^A-Za-z0-9._-]\|^[.-]' ||
        [ "$names" != "$(printf '%s\n' "$names" | sort -u)" ] ||
        tar -tvzf "$tmp/$asset" | grep -qv '^-'; then
        fail 'Unexpected contents in the release archive.'
    fi
    mkdir "$tmp/unpacked"
    tar -xzf "$tmp/$asset" -C "$tmp/unpacked"
    [ -x "$tmp/unpacked/dshrs" ] || fail 'Release archive has no executable dshrs.'
    [ "$(field "$tmp/unpacked/compatibility.json" frontend_version)" = "$version" ] || fail 'Release archive and compatibility manifest versions disagree.'
    if ! built=$("$tmp/unpacked/dshrs" --version 2>"$tmp/error"); then
        reason=$(tail -n 5 "$tmp/error")
        echo "$reason" >&2
        case "$reason" in
            *libasound*) fail 'dshrs needs the ALSA library. Install it (Debian/Ubuntu: `sudo apt install libasound2` or `libasound2t64`; Fedora: `sudo dnf install alsa-lib`) and run this installer again.' ;;
            *GLIBC*) fail 'This Linux distribution is older than dshrs supports (glibc 2.35, for example Ubuntu 22.04 or Debian 12).' ;;
            *) fail 'The release binary does not run here.' ;;
        esac
    fi
    [ "$built" = "dshrs $version" ] || fail 'Release binary does not match its manifest.'

    mkdir -p "$root/versions" "$HOME/.local/bin"
    chmod 700 "$root" "$root/versions"
    # mkdir is the exclusive step: two installers cannot publish at once.
    mkdir "$root/.install-lock" 2>/dev/null || fail "Another installation is running. If not, remove $root/.install-lock and retry."
    lock="$root/.install-lock"
    [ ! -e "$root/current" ] && [ ! -L "$root/current" ] || fail 'A managed installation already exists; use `dshrs update` instead.'
    [ ! -e "$root/versions/$version" ] || fail "Version already exists: $root/versions/$version"
    # Stage on the destination filesystem, then publish with renames.
    stage=$(mktemp -d "$root/versions/.install-XXXXXXXX")
    cp -p "$tmp/unpacked/"* "$stage/"
    mv "$stage" "$root/versions/$version"
    stage=
    ln -s "$root/versions/$version" "$root/current"
    [ -L "$entry" ] || ln -s "$root/current/dshrs" "$entry"
    rmdir "$lock"
    lock=
    run_setup
    finish "Installed dshrs $version."
}

main "$@"
