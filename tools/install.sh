#!/bin/sh
# turnout installer for macOS and Linux:
#   curl -fsSL https://raw.githubusercontent.com/lacodda/turnout/main/tools/install.sh | sh
set -eu

REPO="lacodda/turnout"

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) TARGET="x86_64-unknown-linux-musl" ;;
    # A Raspberry Pi, an ARM laptop or server: the kernel says aarch64, some
    # userlands say arm64.
    Linux-aarch64|Linux-arm64) TARGET="aarch64-unknown-linux-musl" ;;
    Darwin-arm64) TARGET="aarch64-apple-darwin" ;;
    # Git Bash, MSYS2 and Cygwin run this script happily on Windows, where it
    # has no business being: the Windows build is installed by install.ps1.
    # Saying so beats the generic "no prebuilt binary" dead end, since a
    # Windows release does exist - just not for this installer.
    MINGW*|MSYS*|CYGWIN*)
        echo "This is the macOS/Linux installer, but you are on Windows ($(uname -s))." >&2
        echo "Install with PowerShell instead:" >&2
        echo "  irm https://raw.githubusercontent.com/$REPO/main/tools/install.ps1 | iex" >&2
        exit 1
        ;;
    *)
        echo "No prebuilt binary for $(uname -s)/$(uname -m); install with: cargo install turnout" >&2
        exit 1
        ;;
esac

# Where the releases are: GitHub's page of them, unless TURNOUT_RELEASES_URL
# names another - a mirror, or the test that serves a release from the machine
# it runs on.
RELEASES="${TURNOUT_RELEASES_URL:-https://github.com/$REPO/releases}"

# The tag comes from the /releases/latest redirect rather than the REST API:
# unauthenticated API calls are capped at 60 per hour per IP, and an installer
# that fails because someone else on the same address ran it is no installer.
# TURNOUT_VERSION pins a specific release.
TAG="${TURNOUT_VERSION:-}"
if [ -z "$TAG" ]; then
    LOCATION=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$RELEASES/latest" || true)
    TAG="${LOCATION##*/}"
fi
case "$TAG" in
    v[0-9]*) ;;
    *)
        echo "Cannot resolve the latest release of $REPO - set TURNOUT_VERSION to a release tag (vX.Y.Z)" >&2
        exit 1
        ;;
esac

NAME="turnout-$TAG-$TARGET"
URL="$RELEASES/download/$TAG/$NAME.tar.gz"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

echo "Downloading $URL"
# To a file and not into tar: a transfer that broke is asked for again whole.
curl -fsSL --retry 3 -o "$TMP/release.tar.gz" "$URL"
tar xzf "$TMP/release.tar.gz" -C "$TMP"

BIN_DIR="${TURNOUT_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$BIN_DIR"
# Written beside the old binary and renamed over it: a turnout that is running
# - a gateway, a dev server - keeps the file it started from, and the next
# start gets the new one. Writing into the running file would fail instead.
NEW="$BIN_DIR/.turnout.new.$$"
install -m 755 "$TMP/$NAME/turnout" "$NEW"
# Started once before it takes the place of the one that is there: a program
# that does not run on this machine changes nothing on it, and nobody is told
# "Installed" about it. Started where it will live, because some machines run
# nothing from a temporary directory.
if ! "$NEW" --version >/dev/null; then
    rm -f "$NEW"
    echo "turnout $TAG does not start on this system, so nothing was changed; build it here instead: cargo install turnout" >&2
    exit 1
fi
mv -f "$NEW" "$BIN_DIR/turnout"
echo "Installed turnout $TAG to $BIN_DIR/turnout"

# Short alias `tn` as a symlink, never a copy: a copy doubles the install for
# no new code and goes stale the moment self-update replaces the binary.
# Skipped when something else in PATH already answers to that name (ours from a
# previous run does not count) - unless the PATH is left alone, when this
# directory is not on it and competes with nothing. TURNOUT_NO_ALIAS=1 skips it.
if [ -z "${TURNOUT_NO_ALIAS:-}" ]; then
    EXISTING=$(command -v tn 2>/dev/null || true)
    if [ -n "${TURNOUT_NO_PATH:-}" ] || [ -z "$EXISTING" ] || [ "$EXISTING" = "$BIN_DIR/tn" ]; then
        ln -sf turnout "$BIN_DIR/tn"
        echo "Alias tn -> turnout"
    else
        echo "Note: 'tn' already resolves to $EXISTING - alias skipped."
    fi
fi

# Binaries left behind by updates that ran before the alias became a link.
rm -f "$BIN_DIR/turnout.old" "$BIN_DIR/tn.old"

# TURNOUT_NO_PATH: an install into a scratch directory - the release check
# that proves the installer works - has no PATH to talk about.
if [ -z "${TURNOUT_NO_PATH:-}" ]; then
    case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) echo "Note: add $BIN_DIR to your PATH." ;;
    esac
fi
