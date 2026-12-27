#!/bin/sh
# Wrapt installer for macOS and Linux.
#
#   curl -fsSL <release base>/install.sh | sh
#
# Downloads the desktop bundle for this computer and the release's SHA256SUMS, verifies the
# checksum (a mismatch installs nothing), installs the app and the tools it needs, and opens it.
#
# Environment (all optional; the tests use them to redirect every write):
#   WRAPT_INSTALL_BASE_URL      where the bundle and SHA256SUMS are downloaded from
#   WRAPT_INSTALL_APPLICATIONS  the Applications folder on a Mac (default /Applications)
#   WRAPT_INSTALL_BIN_DIR       where the AppImage goes on Linux (default ~/.local/bin)
#   WRAPT_INSTALL_OS_RELEASE    the os-release file to read (default /etc/os-release)
#   WRAPT_INSTALL_PGDG_SCRIPT   the PostgreSQL apt repository setup script (default from postgresql-common)
#   WRAPT_INSTALL_CASK          the Homebrew cask to install (default wrapt-sh/wrapt/wrapt)
set -eu

BASE_URL=${WRAPT_INSTALL_BASE_URL:-https://github.com/wrapt-sh/wrapt/releases/latest/download}
APPLICATIONS=${WRAPT_INSTALL_APPLICATIONS:-/Applications}
BIN_DIR=${WRAPT_INSTALL_BIN_DIR:-${HOME:-.}/.local/bin}
OS_RELEASE=${WRAPT_INSTALL_OS_RELEASE:-/etc/os-release}
CASK=${WRAPT_INSTALL_CASK:-wrapt-sh/wrapt/wrapt}
PGDG_SCRIPT=${WRAPT_INSTALL_PGDG_SCRIPT:-/usr/share/postgresql-common/pgdg/apt.postgresql.org.sh}

WORK=
cleanup() {
  if [ -n "$WORK" ] && [ -d "$WORK" ]; then
    rm -rf "$WORK"
  fi
}
trap cleanup EXIT INT TERM

die() {
  echo "wrapt install: $*" >&2
  exit 1
}

have() {
  command -v "$1" >/dev/null 2>&1
}

# --- Platform ---------------------------------------------------------------------------------

os=$(uname -s)
arch=$(uname -m)
case "$os" in
  Darwin)
    case "$arch" in
      arm64 | aarch64) target=aarch64-apple-darwin ;;
      x86_64) target=x86_64-apple-darwin ;;
      *) die "this computer's architecture ($arch) is not supported" ;;
    esac
    ;;
  Linux)
    case "$arch" in
      x86_64 | amd64) target=x86_64-unknown-linux-gnu ;;
      *) die "this computer's architecture ($arch) is not supported" ;;
    esac
    ;;
  *) die "this operating system ($os) is not supported" ;;
esac

debian=no
if [ "$os" = Linux ] && [ -r "$OS_RELEASE" ]; then
  if grep -Eqi '^(ID|ID_LIKE)=.*(debian|ubuntu)' "$OS_RELEASE"; then
    debian=yes
  fi
fi

if [ "$os" = Darwin ]; then
  if have brew; then
    ext=dmg
    mode=cask
  else
    ext=dmg
    mode=dmg
  fi
elif [ "$debian" = yes ]; then
  ext=deb
  mode=deb
else
  ext=AppImage
  mode=appimage
fi

# Root rights are needed only for the .deb path.
sudo_cmd=
if [ "$mode" = deb ]; then
  if [ "$(id -u)" != 0 ]; then
    if have sudo; then
      sudo_cmd=sudo
    else
      die "installing needs administrator rights; run this as root or install sudo"
    fi
  fi
fi

# --- Download and verify ----------------------------------------------------------------------

have curl || die "download failed: curl is not installed"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/wrapt-install.XXXXXX") || die "cannot create a temporary folder"

fetch() {
  # fetch <file name>
  curl -fsSL --retry 2 -o "$WORK/$1" "$BASE_URL/$1" || die "download failed: $BASE_URL/$1"
}

sha256_of() {
  if have sha256sum; then
    sha256sum "$1" | awk '{print $1}'
  elif have shasum; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    die "cannot check the download: no sha256sum or shasum on this computer"
  fi
}

fetch SHA256SUMS

# The bundle's file name carries the version: wrapt-desktop-<version>-<target>.<ext>.
bundle=$(awk -v t="$target" -v e="$ext" '
  { name = $2; sub(/^\*/, "", name) }
  name ~ ("^wrapt-desktop-.*-" t "\\." e "$") { found = name }
  END { if (found != "") print found }
' "$WORK/SHA256SUMS")
[ -n "$bundle" ] || die "download failed: this release has no desktop bundle for $target"

expected=$(awk -v n="$bundle" '{ name = $2; sub(/^\*/, "", name); if (name == n) { print $1; exit } }' "$WORK/SHA256SUMS")
fetch "$bundle"
actual=$(sha256_of "$WORK/$bundle")
if [ "$actual" != "$expected" ]; then
  rm -f "$WORK/$bundle"
  die "checksum mismatch for $bundle; nothing was installed"
fi

# --- Install ----------------------------------------------------------------------------------

postgres_note=
case "$mode" in
  cask)
    # The cask pulls in postgresql@17, git, tmux and lima.
    brew install --cask "$CASK"
    ;;
  dmg)
    mnt="$WORK/mnt"
    mkdir -p "$mnt"
    hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$WORK/$bundle" >/dev/null ||
      die "cannot open $bundle"
    mkdir -p "$APPLICATIONS"
    rm -rf "$APPLICATIONS/Wrapt.app"
    if ! cp -R "$mnt/Wrapt.app" "$APPLICATIONS/Wrapt.app"; then
      hdiutil detach "$mnt" >/dev/null 2>&1 || true
      die "cannot copy Wrapt.app to $APPLICATIONS (do you need administrator rights?)"
    fi
    hdiutil detach "$mnt" >/dev/null 2>&1 || true
    postgres_note="Wrapt needs PostgreSQL 17, git and tmux. Install Homebrew (https://brew.sh) and run: brew install postgresql@17 git tmux lima. Or install Postgres.app (https://postgresapp.com) for PostgreSQL."
    ;;
  deb)
    # shellcheck disable=SC2086
    $sudo_cmd apt-get install -y "$WORK/$bundle" || die "installing the package failed"
    if apt-cache show postgresql-17 >/dev/null 2>&1; then
      # shellcheck disable=SC2086
      $sudo_cmd apt-get install -y postgresql-17 git tmux || die "installing PostgreSQL 17 failed"
    else
      # Not in this distribution: use the PostgreSQL project's apt repository.
      # shellcheck disable=SC2086
      $sudo_cmd apt-get install -y postgresql-common || die "installing PostgreSQL 17 failed"
      # shellcheck disable=SC2086
      $sudo_cmd "$PGDG_SCRIPT" -y || die "adding the PostgreSQL apt repository failed"
      # shellcheck disable=SC2086
      $sudo_cmd apt-get install -y postgresql-17 git tmux || die "installing PostgreSQL 17 failed"
    fi
    ;;
  appimage)
    mkdir -p "$BIN_DIR"
    cp "$WORK/$bundle" "$BIN_DIR/wrapt-desktop.AppImage"
    chmod 755 "$BIN_DIR/wrapt-desktop.AppImage"
    postgres_note="Install PostgreSQL 17, git and tmux with your package manager before you start a local Wrapt server."
    ;;
esac

# --- Open and report --------------------------------------------------------------------------

case "$mode" in
  cask) open -a Wrapt >/dev/null 2>&1 || true ;;
  dmg) open "$APPLICATIONS/Wrapt.app" >/dev/null 2>&1 || true ;;
  deb)
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && have wrapt-desktop; then
      (nohup wrapt-desktop >/dev/null 2>&1 &) || true
    fi
    ;;
  appimage)
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
      (nohup "$BIN_DIR/wrapt-desktop.AppImage" >/dev/null 2>&1 &) || true
    fi
    ;;
esac

[ -z "$postgres_note" ] || echo "Note: $postgres_note"
echo "Wrapt is installed. Open it from your applications to get started."
