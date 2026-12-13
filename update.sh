#!/bin/sh
# Update Lumo Code when `lumo update` can't: builds from before the repository moved to
# lumo/lumo-code still look for updates at msa/machine-learning/lumo-code.
#
#   export GITLAB_TOKEN=...   # a personal access token with read_api
#   curl -fsSL -H "PRIVATE-TOKEN: $GITLAB_TOKEN" \
#     "https://gitlab.protontech.ch/api/v4/projects/lumo%2Flumo-code/repository/files/update.sh/raw?ref=main" | sh
#
# or, from a checkout, `sh update.sh`. It runs the current install.sh over the `lumo` on your
# PATH, so it's replaced where it is, and after that `lumo update` works again. The latest build
# on main comes from the public Pages site, with no token. For another ref (LUMO_VERSION or
# LUMO_REF) it needs GITLAB_TOKEN, or the token `glab` is signed in with.
#
# With no token at all, LUMO_CODE_SSH=1 takes install.sh from the repository over SSH and lets it
# build there from source, so an SSH key is enough. install.sh's other settings (LUMO_VERSION,
# LUMO_REF, LUMO_INSTALL_DIR, LUMO_DOWNLOAD_URL) work here too.
#
# Everything is inside main, so a download cut short can't run half a script.

set -eu

GITLAB="https://gitlab.protontech.ch"
PROJECT="lumo%2Flumo-code"
REPO_SSH="git@gitlab.protontech.ch:lumo/lumo-code.git"
# The GitLab Pages site, which publishes install.sh and the latest build on main without a token.
SITE="https://lumo-code-8406bf.gitlab-pages.protontech.ch"

say() { printf '%s\n' "$*" >&2; }
fail() { say "error: $*"; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

# Whether to take the files from REPO_SSH over SSH instead of the API: LUMO_CODE_SSH on, and git
# present to do it with.
use_ssh() {
    case "${LUMO_CODE_SSH:-}" in
        1 | true | TRUE | True | yes | YES | on | ON) has git ;;
        *) return 1 ;;
    esac
}

# ssh_fetch REF NAME DEST: puts NAME from REPO_SSH's root at REF into DEST over SSH, with a
# shallow clone that checks out nothing but that one file, so it needs an SSH key rather than a
# GitLab token. Branches and tags both work.
ssh_fetch() {
    repo="$TMP_REPO/repo"
    [ -d "$repo/.git" ] || {
        GIT_TERMINAL_PROMPT=0 git init --quiet "$repo" >/dev/null 2>&1 || return 1
        git -C "$repo" remote add origin "$REPO_SSH" >/dev/null 2>&1 || return 1
        git -C "$repo" config core.sparseCheckout true || return 1
        mkdir -p "$repo/.git/info" && printf "/$2\n" >"$repo/.git/info/sparse-checkout" || return 1
    }
    GIT_TERMINAL_PROMPT=0 git -C "$repo" fetch --quiet --depth 1 --no-tags origin "refs/heads/$1" \
        >/dev/null 2>&1 ||
        GIT_TERMINAL_PROMPT=0 git -C "$repo" fetch --quiet --depth 1 --no-tags origin "refs/tags/$1" \
            >/dev/null 2>&1 || return 1
    git -C "$repo" checkout --quiet --force --detach FETCH_HEAD >/dev/null 2>&1 || return 1
    [ -f "$repo/$2" ] || return 1
    cp "$repo/$2" "$3"
}

main() {
    # SSH needs no token, so settle it before the guards below: asking for SSH means the
    # repository's own build, whoever put the current `lumo` there.
    token=${GITLAB_TOKEN:-}
    if [ -z "$token" ] && has glab; then
        token=$(glab config get token --host "${GITLAB#https://}" 2>/dev/null || true)
    fi
    ssh=false
    [ -z "$token" ] && use_ssh && ssh=true

    old=$(command -v lumo 2>/dev/null || true)
    if [ -z "$old" ]; then
        say "There's no lumo on your PATH, so this installs it fresh."
    else
        # LUMO_INSTALL_DIR means "put a separate copy there", so the lumo on PATH --
        # whoever owns it -- is not the one being replaced. install.sh's existing_dir
        # skips the same classification for the same reason.
        if [ -z "${LUMO_INSTALL_DIR:-}" ]; then
            real=$(readlink -f "$old" 2>/dev/null || printf '%s' "$old")
            case "$real" in
                */Cellar/* | */homebrew/* | *linuxbrew/*)
                    fail "$old came from Homebrew; update it with \`brew upgrade protonlumo/tap/lumo\`, or set LUMO_INSTALL_DIR to install a separate copy" ;;
                */.cargo/bin/*)
                    if $ssh; then
                        say "$old came from cargo. SSH was asked for, so this replaces it with a build"
                        say "from the repository. Run \`cargo uninstall lumo-cli\` afterwards, or a later"
                        say "\`cargo install\` could put its own build back over this one."
                    else
                        fail "$old came from cargo; update it with \`cargo install --locked --force --git $GITLAB/lumo/lumo-code.git lumo-cli\`, or set LUMO_INSTALL_DIR to install a separate copy"
                    fi ;;
                */target/debug/* | */target/release/*)
                    fail "$old is a source build; pull from $GITLAB/lumo/lumo-code and rebuild" ;;
                # The packages' destination, plus usrmerge's /bin. Fail here rather than
                # renaming over a package-owned file as root; `lumo update` refuses the
                # same way (update.rs managed_by).
                /usr/bin/* | /bin/*)
                    fail "$old belongs to the system package manager; upgrade it with \`apt-get install --only-upgrade lumo\` (Debian/Ubuntu) or \`dnf upgrade lumo\` (Fedora/RHEL), or set LUMO_INSTALL_DIR to install a separate copy" ;;
            esac
        fi
        say "Updating $("$old" --version 2>/dev/null || echo lumo) at $old"
        export LUMO_INSTALL_DIR="${LUMO_INSTALL_DIR:-$(dirname "$real")}"
    fi

    if $ssh; then
        export LUMO_CODE_SSH=1
    fi

    case "$0" in
        *update.sh)
            here=$(dirname "$0")
            [ -f "$here/install.sh" ] && exec sh "$here/install.sh"
            ;;
    esac

    tmp=$(mktemp -d 2>/dev/null || mktemp -d -t lumo)
    TMP_REPO=$tmp/ssh
    trap 'rm -rf "$tmp"' EXIT INT TERM

    version=${LUMO_VERSION:-}
    version=${version#v}
    if [ -n "$version" ]; then
        ref=${LUMO_REF:-v$version}
    else
        ref=${LUMO_REF:-main}
    fi

    if [ "$ref" = main ] && ! $ssh; then
        # The latest build on main: install.sh from Pages, which is public, and it takes the
        # build from there too. No token, even when there is one, since a token without access
        # to the repository would fail where Pages works.
        if has curl; then
            curl -fsSL --retry 3 -o "$tmp/install.sh" "$SITE/install.sh"
        elif has wget; then
            wget -q -O "$tmp/install.sh" "$SITE/install.sh"
        else
            fail "need curl or wget"
        fi || fail "couldn't download install.sh from $SITE"
    elif [ -n "$token" ]; then
        url="$GITLAB/api/v4/projects/$PROJECT/repository/files/install.sh/raw?ref=main"
        if has curl; then
            curl -fsSL --retry 3 -H "PRIVATE-TOKEN: $token" -o "$tmp/install.sh" "$url"
        elif has wget; then
            wget -q --header="PRIVATE-TOKEN: $token" -O "$tmp/install.sh" "$url"
        else
            fail "need curl or wget"
        fi || fail "couldn't download install.sh from $GITLAB/lumo/lumo-code (is the token right?)"
    elif $ssh; then
        # No token, SSH asked for: the current install.sh from REPO_SSH, with your key. It builds
        # from source, so it needs a Rust toolchain here.
        has cargo ||
            fail "building from the repository needs a Rust toolchain, 1.88 or newer. Install one with \`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh\`, or set GITLAB_TOKEN (read_api) to take a CI build instead."
        ssh_fetch main install.sh "$tmp/install.sh" ||
            fail "couldn't get install.sh from $REPO_SSH (main) over SSH. Is your key allowed there?
To use a GitLab token instead, unset LUMO_CODE_SSH and set GITLAB_TOKEN to one with the read_api
scope at $GITLAB/-/user_settings/personal_access_tokens?name=lumo-install&scopes=read_api."
    else
        fail "need a GitLab token to download the update. Make one with the read_api scope at \
$GITLAB/-/user_settings/personal_access_tokens?name=lumo-install&scopes=read_api and set \
GITLAB_TOKEN to it (or sign in with \`glab auth login --hostname ${GITLAB#https://}\`). Or, with an \
SSH key for the repository, set LUMO_CODE_SSH=1 to build from $REPO_SSH over SSH."
    fi
    sh "$tmp/install.sh"
}

main "$@"
