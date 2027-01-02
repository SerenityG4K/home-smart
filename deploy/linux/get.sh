#!/bin/sh
# HomeSmart server, in one command: downloads the release for this machine (x86_64 or ARM 64-bit),
# checks it against the release's SHA256SUMS, then runs its installer (deploy/linux/install.sh),
# which asks its questions in the terminal.
#
#   sudo sh -c "$(curl -fsSL https://github.com/SerenityG4K/home-smart/releases/latest/download/install-server.sh)"
#
# Without questions (the options are those of install.sh; the word before them is only a name):
#   sudo sh -c "$(curl -fsSL …/install-server.sh)" install --yes --access nginx --domain maison.example.com --agree-tos
# `curl … | sudo sh` (options: `| sudo sh -s -- --yes`) works too: see take_terminal below.
# A given release instead of the latest: HOMESMART_VERSION=v0.2.0 (sudo env HOMESMART_VERSION=… sh).
# A mirror (or a local copy of a release, for tests): HOMESMART_RELEASE_BASE=https://… (same files).
#
# Published with each release as install-server.sh. Later updates come from the web page (signed
# releases, checked by the installed program); running this again also updates.
set -eu
REPO="SerenityG4K/home-smart"

die() { printf 'install-server: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run it as root: sudo sh -c \"\$(curl -fsSL https://github.com/$REPO/releases/latest/download/install-server.sh)\""
[ "$(uname -s)" = Linux ] || die "Linux only (Windows: homesmart-windows-x86_64.zip on https://github.com/$REPO/releases)"
case "$(uname -m)" in
    x86_64 | amd64) ARCH=x86_64 ;;
    aarch64 | arm64) ARCH=aarch64 ;;
    *) die "no ready-made server for $(uname -m): build it from the sources (docs/SERVER.md)" ;;
esac
for tool in curl tar sha256sum bash; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is missing (install it, then run this again)"
done

# Release: the one asked for, else the latest (resolved once, so that every file comes from it).
TAG="${HOMESMART_VERSION:-}"
BASE="${HOMESMART_RELEASE_BASE:-}"
if [ -n "$BASE" ]; then
    TAG="${TAG:-v-mirror}"
elif [ -z "$TAG" ]; then
    LATEST="$(curl -fsSLI --proto '=https' -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest")" || die "GitHub unreachable"
    TAG="${LATEST##*/}"
fi
case "$TAG" in
    v[0-9]* | v-mirror) ;;
    *) die "no published release found (got \"$TAG\")" ;;
esac
BASE="${BASE:-https://github.com/$REPO/releases/download/$TAG}"
NAME="homesmart-server-linux-$ARCH"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM
echo "==> HomeSmart $TAG ($ARCH)"
# HTTPS only, except a mirror on this machine (tests).
PROTO='=https'
case "$BASE" in http://127.0.0.1:* | http://localhost:*) PROTO='=http' ;; esac
curl -fSL --proto "$PROTO" --progress-bar -o "$TMP/$NAME.tar.gz" "$BASE/$NAME.tar.gz" || die "download failed: $BASE/$NAME.tar.gz"
curl -fsSL --proto "$PROTO" -o "$TMP/SHA256SUMS" "$BASE/SHA256SUMS" || die "download failed: $BASE/SHA256SUMS"
(cd "$TMP" && grep " $NAME.tar.gz\$" SHA256SUMS | sha256sum -c --status -) || die "$NAME.tar.gz does not match SHA256SUMS: nothing installed"
tar -xzf "$TMP/$NAME.tar.gz" -C "$TMP" --no-same-owner
DIR="$TMP/$NAME"
# install.sh tries the program on this machine before its first question.
[ -f "$DIR/homesmart-server" ] && [ -f "$DIR/install.sh" ] || die "unexpected archive"

# After a pipe (`curl … | sudo sh`), sudo starts this script in the background of the terminal, and brings
# it to the front the first time it is stopped for using it. The sudo of Ubuntu 26.04 (sudo-rs 0.2.13) then
# wakes up this shell only, not its children: a question asked by install.sh would stay stopped for ever.
# So the stop is taken here, while this shell is alone.
take_terminal() {
    read -r stat 2>/dev/null <"/proc/$$/stat" || return 0
    # After "pid (name)": state, parent, group, session, terminal, group at the front of the terminal.
    # shellcheck disable=SC2086 # split on purpose: numbers only
    set -- ${stat##*) }
    if [ "${5:-0}" -ne 0 ] && [ "${6:-0}" -gt 0 ] && [ "$3" -ne "$6" ]; then kill -TTIN 0; fi
}
take_terminal

# The questions go to the terminal even though this script came through a pipe.
if [ -t 0 ]; then
    bash "$DIR/install.sh" "$DIR/homesmart-server" "$DIR/homesmart-cli" "$@"
elif (: </dev/tty) 2>/dev/null; then
    bash "$DIR/install.sh" "$DIR/homesmart-server" "$DIR/homesmart-cli" "$@" </dev/tty
else
    bash "$DIR/install.sh" "$DIR/homesmart-server" "$DIR/homesmart-cli" "$@"
fi
