#!/bin/sh
# Install Owl from this repository's GitHub releases.
#
#   curl -fsSL https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh | sh
#
# It installs the newest release, a beta included.
#
# Environment:
#   OWL_VERSION       release to install, e.g. 0.6.2-beta.1 (default: the newest)
#   OWL_INSTALL_DIR   where to put `owl` (default: ~/.local/bin)
#   OWL_DOWNLOAD_URL  folder holding the release files, instead of GitHub (for testing)
#
# Everything is inside main, so a download cut short cannot run half a script.

set -eu

REPO="NemesisHubris/owl"

say() { printf '%s\n' "$*" >&2; }
fail() { say "error: $*"; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

main() {
    has curl || fail "curl is needed"
    has tar || fail "tar is needed"

    os=$(uname -s)
    arch=$(uname -m)
    case "$os/$arch" in
        Linux/x86_64) target="x86_64-unknown-linux-gnu" ;;
        Linux/aarch64 | Linux/arm64) target="aarch64-unknown-linux-gnu" ;;
        Darwin/arm64) target="aarch64-apple-darwin" ;;
        Darwin/x86_64) target="x86_64-apple-darwin" ;;
        *) fail "no build of Owl for $os $arch yet; build it from source (see the README)" ;;
    esac

    if [ -n "${OWL_DOWNLOAD_URL:-}" ]; then
        base="${OWL_DOWNLOAD_URL%/}"
    elif [ -n "${OWL_VERSION:-}" ]; then
        base="https://github.com/$REPO/releases/download/v${OWL_VERSION#v}"
    else
        # The newest release, a pre-release too (GitHub's "latest" skips them).
        tag=$(curl -fsSL "https://api.github.com/repos/$REPO/releases?per_page=1" 2>/dev/null \
            | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
        case "$tag" in
            v[0-9]*) base="https://github.com/$REPO/releases/download/$tag" ;;
            *) base="https://github.com/$REPO/releases/latest/download" ;;
        esac
    fi

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT INT TERM
    file="owl-$target.tar.gz"

    if ! curl -fsSL "$base/$file" -o "$tmp/$file" 2>/dev/null; then
        say "Couldn't download Owl for $os $arch from $base."
        say "Check https://github.com/$REPO/releases, or build it from source (see the README)."
        exit 1
    fi
    curl -fsSL "$base/$file.sha256" -o "$tmp/$file.sha256" || fail "the checksum file is missing, so nothing was installed"

    want=$(cut -d ' ' -f 1 "$tmp/$file.sha256")
    if has sha256sum; then
        got=$(sha256sum "$tmp/$file" | cut -d ' ' -f 1)
    elif has shasum; then
        got=$(shasum -a 256 "$tmp/$file" | cut -d ' ' -f 1)
    else
        fail "sha256sum or shasum is needed to check the download"
    fi
    [ "$want" = "$got" ] || fail "checksum does not match, so nothing was installed"

    tar -xzf "$tmp/$file" -C "$tmp"
    [ -f "$tmp/owl" ] || fail "the download has no owl program in it"

    dir="${OWL_INSTALL_DIR:-$HOME/.local/bin}"
    mkdir -p "$dir"
    install -m 755 "$tmp/owl" "$dir/owl.new"
    mv -f "$dir/owl.new" "$dir/owl"
    say "Installed owl to $dir/owl"
    case ":$PATH:" in
        *":$dir:"*) ;;
        *) say "Add $dir to your PATH to run it." ;;
    esac
    # Another owl earlier in the PATH would be run instead of this one.
    other=$(command -v owl 2>/dev/null || true)
    if [ -n "$other" ] && [ "$other" != "$dir/owl" ]; then
        say "Note: typing owl runs $other, not the one just installed."
    fi
}

main "$@"
