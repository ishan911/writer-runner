#!/usr/bin/env bash
# Installs a writer-runner release on this server and restarts every site's runner.
#
#   install.sh v0.1.1         that release
#   install.sh latest         the newest release
#   install.sh --rollback     back to the version that ran before the last install
#   install.sh --status       what is installed and running
#   add --no-restart to install or roll back without restarting
#
# Releases come from GitHub (.github/workflows/release.yml). The repo is
# private, so downloads need a read-only token: a fine-grained token limited to
# ishan911/writer-runner with Contents: read, in ~/writer-runner/.token (chmod
# 600) or $GITHUB_TOKEN.
#
# Layout: ~/writer-runner/<version>/writer-runner, `current` and `previous`
# symlinks to version folders. The systemd unit runs current/writer-runner, so
# a release is never written over the running binary: it goes in its own folder
# and the symlink flips. Order with Laravel: when a release writes a new column,
# run the site's deploy (migrations) first (bsfg spec/writer-runner.md).
set -euo pipefail

REPO=${WRITER_RUNNER_REPO:-ishan911/writer-runner}
ROOT=${WRITER_RUNNER_ROOT:-$HOME/writer-runner}
UNIT_DIR=$HOME/.config/systemd/user
ASSET=writer-runner-x86_64-unknown-linux-musl
KEEP=3 # version folders kept, besides current and previous

die() { echo "install.sh: $*" >&2; exit 1; }
say() { echo "==> $*"; }

# The sites with an enabled runner (writer-runner@<site>.service).
sites() {
    local f
    for f in "$UNIT_DIR"/default.target.wants/writer-runner@*.service; do
        [ -e "$f" ] || continue
        f=${f##*/writer-runner@}
        echo "${f%.service}"
    done
}

version_of() { [ -L "$ROOT/$1" ] && basename "$(readlink "$ROOT/$1")" || echo "-"; }

# Points $1 (current / previous) at a version folder, atomically: a crash
# halfway leaves the old link, never none.
link() {
    ln -sfn "$ROOT/$2" "$ROOT/.$1.tmp"
    mv -Tf "$ROOT/.$1.tmp" "$ROOT/$1"
}

restart() {
    local site log started
    for site in $(sites); do
        log=$ROOT/$site.log
        started=$(wc -l < "$log" 2>/dev/null || echo 0)
        # Blocks until the old process has finished its stages in flight
        # (SIGTERM drain, TimeoutStopSec 480: a research can take minutes).
        say "restarting writer-runner@$site (waits for the stages in flight)"
        systemctl --user restart "writer-runner@$site"
        # Up when its log says so, with the version we meant to run.
        for _ in $(seq 20); do
            if tail -n +"$((started + 1))" "$log" 2>/dev/null | grep -q "writer-runner started.*version=\"$1\""; then
                say "$site: running $1"
                continue 2
            fi
            sleep 0.5
        done
        systemctl --user status "writer-runner@$site" --no-pager -n 0 || true
        tail -n 5 "$log" 2>/dev/null || true
        die "$site did not report version $1 within 10 s. Roll back with: $0 --rollback"
    done
}

prune() {
    local keep_current keep_previous dir n=0
    keep_current=$(version_of current)
    keep_previous=$(version_of previous)
    for dir in $(ls -1d "$ROOT"/[0-9]*.[0-9]*.[0-9]* 2>/dev/null | sort -rV); do
        case ${dir##*/} in "$keep_current" | "$keep_previous") continue ;; esac
        n=$((n + 1))
        [ "$n" -le "$KEEP" ] || { say "removing old ${dir##*/}"; rm -rf "$dir"; }
    done
}

status() {
    echo "current:  $(version_of current)"
    echo "previous: $(version_of previous)"
    local site
    for site in $(sites); do
        echo "$site: $(systemctl --user is-active "writer-runner@$site" || true)"
    done
}

install() {
    local tag=$1 restart_after=$2 token api release version tmp dir id name
    token=${GITHUB_TOKEN:-$(cat "$ROOT/.token" 2>/dev/null || true)}
    [ -n "$token" ] || die "no GitHub token: put a read-only one in $ROOT/.token (see the top of this file)"
    api=https://api.github.com/repos/$REPO

    if [ "$tag" = latest ]; then
        release=$(curl -fsSL -H "Authorization: Bearer $token" -H "Accept: application/vnd.github+json" "$api/releases/latest") \
            || die "cannot read the latest release of $REPO (token, or no release yet)"
    else
        [[ $tag == v* ]] || tag=v$tag
        release=$(curl -fsSL -H "Authorization: Bearer $token" -H "Accept: application/vnd.github+json" "$api/releases/tags/$tag") \
            || die "no release $tag in $REPO (or the token cannot read it)"
    fi
    tag=$(jq -r .tag_name <<< "$release")
    version=${tag#v}
    say "installing $tag"

    mkdir -p "$ROOT"
    tmp=$(mktemp -d "$ROOT/.download.XXXXXX")
    # Expanded now, not at exit: $tmp is local to this function and gone
    # (unbound, under set -u) by the time the EXIT trap fires.
    trap "rm -rf '$tmp'" EXIT
    for name in "$ASSET" install.sh writer-runner@.service SHA256SUMS; do
        id=$(jq -r --arg n "$name" '.assets[] | select(.name == $n) | .id' <<< "$release")
        [ -n "$id" ] || die "release $tag has no $name"
        # The asset URL redirects to storage; curl does not send the token
        # on to the other host (no --location-trusted), which it must not.
        curl -fsSL -H "Authorization: Bearer $token" -H "Accept: application/octet-stream" \
            -o "$tmp/$name" "$api/releases/assets/$id" || die "download of $name failed"
    done
    (cd "$tmp" && sha256sum --quiet -c SHA256SUMS) || die "checksum mismatch: not installed"
    chmod 700 "$tmp/$ASSET"
    "$tmp/$ASSET" --version | grep -qx "writer-runner $version" || die "the binary does not report $version"

    # Its own folder. A rename over an existing writer-runner (reinstalling
    # the running version) is safe: the old process keeps its inode.
    dir=$ROOT/$version
    mkdir -p "$dir"
    mv -f "$tmp/$ASSET" "$dir/writer-runner"
    cp "$tmp/install.sh" "$tmp/writer-runner@.service" "$tmp/SHA256SUMS" "$dir/"

    mkdir -p "$UNIT_DIR"
    if ! cmp -s "$tmp/writer-runner@.service" "$UNIT_DIR/writer-runner@.service"; then
        say "updating the systemd unit"
        cp "$tmp/writer-runner@.service" "$UNIT_DIR/writer-runner@.service"
        systemctl --user daemon-reload
    fi

    if [ "$(version_of current)" != "$version" ]; then
        [ "$(version_of current)" = - ] || link previous "$(version_of current)"
        link current "$version"
    fi
    say "current -> $version (previous: $(version_of previous))"

    [ "$restart_after" = no ] || restart "$version"
    prune

    # Last, and by rename: bash reads a running script as it goes, so
    # writing over this file in place would corrupt the run.
    cp "$dir/install.sh" "$ROOT/.install.sh.tmp" && chmod 700 "$ROOT/.install.sh.tmp" && mv -f "$ROOT/.install.sh.tmp" "$ROOT/install.sh"
}

rollback() {
    local cur prev
    cur=$(version_of current)
    prev=$(version_of previous)
    [ "$prev" != - ] && [ -x "$ROOT/$prev/writer-runner" ] || die "nothing to roll back to"
    say "rolling back $cur -> $prev"
    link current "$prev"
    link previous "$cur"
    [ "$1" = no ] || restart "$prev"
}

restart_after=yes
args=()
for a in "$@"; do
    case $a in
        --no-restart) restart_after=no ;;
        *) args+=("$a") ;;
    esac
done
case ${args[0]:-} in
    --rollback) rollback "$restart_after" ;;
    --status) status ;;
    "" | -h | --help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' ;;
    *) install "${args[0]}" "$restart_after" ;;
esac
