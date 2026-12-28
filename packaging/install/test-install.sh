#!/bin/bash
# Offline tests of install.sh: fake curl, brew, hdiutil, apt-get, sudo, open and uname on PATH, a
# temporary folder for every write. Never touches /Applications, ~/.local/bin, Homebrew or apt.
# shellcheck disable=SC2016,SC2034
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
INSTALL="$HERE/install.sh"
T=$(mktemp -d "${TMPDIR:-/tmp}/wrapt-install-test.XXXXXX")
trap 'rm -rf "$T"' EXIT

failures=0
pass() { echo "ok   $1"; }
fail() { echo "FAIL $1: $2"; failures=$((failures + 1)); }

# --- Fakes ------------------------------------------------------------------------------------

BIN="$T/bin"
SYS="$T/sys"
mkdir -p "$BIN" "$SYS"
for tool in awk grep sed mktemp cp rm mkdir chmod cat dirname basename head tail sort tr cut \
  env date wc ls mv touch shasum sha256sum printf sleep tar gzip; do
  real=$(command -v "$tool" 2>/dev/null || true)
  case "$real" in /*) ln -s "$real" "$SYS/$tool" ;; esac
done

fake() {
  # fake <name> <body>
  printf '#!/bin/sh\n%s\n' "$2" > "$BIN/$1"
  chmod +x "$BIN/$1"
}

fake uname 'case "$1" in -s) echo "$FAKE_OS" ;; -m) echo "$FAKE_ARCH" ;; *) echo "$FAKE_OS" ;; esac'
fake id 'echo "${FAKE_UID:-1000}"'
fake curl '
out=
url=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out=$2; shift 2 ;;
    --retry) shift 2 ;;
    -*) shift ;;
    *) url=$1; shift ;;
  esac
done
echo "curl $url" >> "$FAKE_LOG"
src=${url#file://}
[ -f "$src" ] || exit 22
cp "$src" "$out"'
fake brew 'echo "brew $*" >> "$FAKE_LOG"'
fake open 'echo "open $*" >> "$FAKE_LOG"'
fake hdiutil '
echo "hdiutil $*" >> "$FAKE_LOG"
if [ "$1" = attach ]; then
  mnt=
  while [ $# -gt 0 ]; do [ "$1" = -mountpoint ] && mnt=$2; shift; done
  mkdir -p "$mnt/Wrapt.app/Contents"
  echo app > "$mnt/Wrapt.app/Contents/marker"
fi'
fake apt-get 'echo "apt-get $*" >> "$FAKE_LOG"'
fake apt-cache 'echo "apt-cache $*" >> "$FAKE_LOG"; [ "${FAKE_PG17:-1}" = 1 ]'
fake pgdg-setup 'echo "pgdg-setup $*" >> "$FAKE_LOG"'
fake dpkg 'echo "dpkg $*" >> "$FAKE_LOG"'
fake sudo '
echo "sudo $*" >> "$FAKE_LOG"
if command -v "$1" >/dev/null 2>&1; then exec "$@"; fi
exit 0'

# --- Fixtures ---------------------------------------------------------------------------------

SERVE="$T/serve"
mkdir -p "$SERVE"
V=1.2.3
mk() { echo "fixture $1" > "$SERVE/$1"; }
sum() { shasum -a 256 "$1" 2>/dev/null || sha256sum "$1"; }
for f in "wrapt-desktop-$V-aarch64-apple-darwin.dmg" "wrapt-desktop-$V-x86_64-apple-darwin.dmg" \
  "wrapt-desktop-$V-x86_64-unknown-linux-gnu.deb" "wrapt-desktop-$V-x86_64-unknown-linux-gnu.AppImage"; do
  mk "$f"
done
# The command line, as `cargo xtask dist` packs it: one top folder named like the archive.
# mk_cli <folder> <target> <version> <exit code of the program>
mk_cli() {
  top="wrapt-$3-$2"
  mkdir -p "$T/pack/$top"
  printf '#!/bin/sh\n[ "%s" = 0 ] || { echo "GLIBC_9.99 not found" >&2; exit %s; }\necho "wrapt %s"\n' "$4" "$4" "$3" > "$T/pack/$top/wrapt"
  chmod 755 "$T/pack/$top/wrapt"
  echo licence > "$T/pack/$top/LICENSE"
  tar -C "$T/pack" -czf "$1/$top.tar.gz" "$top"
  rm -rf "$T/pack"
}
for t in aarch64-apple-darwin x86_64-apple-darwin x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
  mk_cli "$SERVE" "$t" "$V" 0
  mk "wrapt-server-$V-$t.tar.gz"
done
sums() { (cd "$1" && for f in wrapt-*; do sum "$f" | awk '{print $1 "  " $2}'; done > SHA256SUMS); }
sums "$SERVE"
BASE="file://$SERVE"
# A release as it is until the desktop apps are signed: every archive and no app at all.
NOAPP="$T/serve-noapp"
mkdir -p "$NOAPP"
cp "$SERVE"/wrapt-* "$NOAPP/"
rm "$NOAPP"/wrapt-desktop-*
sums "$NOAPP"

# --- Runner -----------------------------------------------------------------------------------

# run_case <name> <os> <arch>. Knobs (set in the environment of the call; they are reset after):
# WITH_BREW=1, OSREL=<text>, UID_=<number>, PG17=0|1, NO_SUDO=1, BASE_OVERRIDE=<url>, ARG=<argument
# of the installer>, OLD=1 (an older wrapt is installed), ON_PATH=1 (the bin folder is on PATH).
# Sets OUT, RC, LOG, APPS and BINDIR.
WITH_BREW=0 OSREL='' UID_=1000 PG17=1 NO_SUDO=0 BASE_OVERRIDE='' ARG='' OLD=0 ON_PATH=0
run_case() {
  name=$1 os=$2 arch=$3
  case_dir="$T/case-$name"
  rm -rf "$case_dir"
  mkdir -p "$case_dir/apps" "$case_dir/bindir" "$case_dir/tmp" "$case_dir/fakes"
  APPS="$case_dir/apps" BINDIR="$case_dir/bindir" LOG="$case_dir/log"
  : > "$LOG"
  printf '%s\n' "$OSREL" > "$case_dir/os-release"
  if [ "$OLD" = 1 ]; then echo old > "$BINDIR/wrapt"; fi
  path="$case_dir/fakes:$SYS"
  if [ "$ON_PATH" = 1 ]; then path="$BINDIR:$path"; fi
  # The case's PATH holds the fakes and a few real tools; brew and sudo only when the case wants them.
  for f in "$BIN"/*; do
    b=$(basename "$f")
    if [ "$b" = brew ] && [ "$WITH_BREW" != 1 ]; then continue; fi
    if [ "$b" = sudo ] && [ "$NO_SUDO" = 1 ]; then continue; fi
    ln -s "$f" "$case_dir/fakes/$b"
  done
  OUT=$(
    env -i \
      PATH="$path" HOME="$case_dir/home" TMPDIR="$case_dir/tmp" \
      FAKE_OS="$os" FAKE_ARCH="$arch" FAKE_LOG="$LOG" FAKE_UID="$UID_" FAKE_PG17="$PG17" \
      WRAPT_INSTALL_BASE_URL="${BASE_OVERRIDE:-$BASE}" \
      WRAPT_INSTALL_APPLICATIONS="$APPS" WRAPT_INSTALL_BIN_DIR="$BINDIR" \
      WRAPT_INSTALL_OS_RELEASE="$case_dir/os-release" \
      WRAPT_INSTALL_PGDG_SCRIPT="$BIN/pgdg-setup" \
      /bin/sh "$INSTALL" ${ARG:+"$ARG"} 2>&1
  )
  RC=$?
}


expect() {
  # expect <case> <what> <test string evaluated in this shell>
  if eval "$3"; then :; else fail "$1" "$2"; fi
}

log_has() { grep -q -- "$1" "$LOG"; }
log_lacks() { ! grep -q -- "$1" "$LOG"; }

before=$failures
done_case() {
  # done_case <description>: pass when no expectation of the group failed.
  if [ "$failures" = "$before" ]; then pass "$1"; fi
  before=$failures
}

# 1. Mac with Homebrew: the cask path.
WITH_BREW=1 run_case mac-brew Darwin arm64
expect mac-brew "exit 0" '[ "$RC" = 0 ]'
expect mac-brew "brew cask installed" 'log_has "brew install --cask"'
expect mac-brew "app opened" 'log_has "open -a Wrapt"'
expect mac-brew "no hdiutil" 'log_lacks hdiutil'
expect mac-brew "one success line" 'echo "$OUT" | grep -q "Wrapt is installed"'
expect mac-brew "downloaded the arm bundle" 'log_has "aarch64-apple-darwin.dmg"'
done_case "Mac with Homebrew installs the cask"

# 2. Mac without Homebrew: the .dmg is copied and the Postgres.app note is printed.
run_case mac-nobrew Darwin x86_64
expect mac-nobrew "exit 0" '[ "$RC" = 0 ]'
expect mac-nobrew "app copied" '[ -f "$APPS/Wrapt.app/Contents/marker" ]'
expect mac-nobrew "dmg attached and detached" 'log_has "hdiutil attach" && log_has "hdiutil detach"'
expect mac-nobrew "Postgres.app note" 'echo "$OUT" | grep -q "Postgres.app"'
expect mac-nobrew "app opened" 'log_has "^open "'
expect mac-nobrew "intel bundle" 'log_has "x86_64-apple-darwin.dmg"'
done_case "Mac without Homebrew copies the app and prints the Postgres.app note"

# 3. Linux Debian: the .deb and PostgreSQL 17 from apt.
OSREL='ID=ubuntu
ID_LIKE=debian' run_case linux-deb Linux x86_64
expect linux-deb "exit 0" '[ "$RC" = 0 ]'
expect linux-deb "deb installed" 'log_has "apt-get install -y .*wrapt-desktop-.*\.deb"'
expect linux-deb "postgresql-17 git tmux" 'log_has "apt-get install -y postgresql-17 git tmux"'
expect linux-deb "no extra repository" 'log_lacks postgresql-common'
expect linux-deb "sudo used" 'log_has "^sudo apt-get"'
done_case "Linux Debian installs the .deb and PostgreSQL 17"

# 3b. PostgreSQL 17 is not in the distribution: the PostgreSQL project's repository (as root).
OSREL='ID=debian' PG17=0 UID_=0 run_case linux-pgdg Linux x86_64
expect linux-pgdg "exit 0" '[ "$RC" = 0 ]'
expect linux-pgdg "postgresql-common installed" 'log_has "apt-get install -y postgresql-common"'
expect linux-pgdg "repository script ran" 'log_has "pgdg-setup -y"'
expect linux-pgdg "postgresql-17 installed after" 'log_has "apt-get install -y postgresql-17 git tmux"'
expect linux-pgdg "no sudo as root" 'log_lacks "^sudo"'
done_case "Linux Debian falls back to the PostgreSQL project repository"

# 4. Linux other: the AppImage into the bin folder.
OSREL='ID=fedora' run_case linux-other Linux x86_64
expect linux-other "exit 0" '[ "$RC" = 0 ]'
expect linux-other "appimage installed" '[ -x "$BINDIR/wrapt-desktop.AppImage" ]'
expect linux-other "no apt" 'log_lacks apt-get'
done_case "Linux other installs the AppImage"

# 5. Checksum mismatch: refused, nothing installed.
TAMPERED="$T/serve-tampered"
mkdir -p "$TAMPERED"
cp "$SERVE"/* "$TAMPERED/"
echo "tampered" > "$TAMPERED/wrapt-desktop-$V-x86_64-apple-darwin.dmg"
echo "tampered" > "$TAMPERED/wrapt-desktop-$V-aarch64-apple-darwin.dmg"
BASE_OVERRIDE="file://$TAMPERED" run_case mismatch Darwin x86_64
expect mismatch "non-zero exit" '[ "$RC" != 0 ]'
expect mismatch "says checksum mismatch" 'echo "$OUT" | grep -q "checksum mismatch"'
expect mismatch "nothing installed" '[ ! -e "$APPS/Wrapt.app" ] && log_lacks hdiutil && log_lacks "brew install"'
BASE_OVERRIDE="file://$TAMPERED" WITH_BREW=1 run_case mismatch-brew Darwin arm64
expect mismatch-brew "non-zero exit" '[ "$RC" != 0 ]'
expect mismatch-brew "brew not run" 'log_lacks "brew install"'
done_case "A checksum mismatch is refused and installs nothing"

# 6. Unsupported architecture and operating system.
run_case arch Linux armv7l
expect arch "non-zero exit" '[ "$RC" != 0 ]'
expect arch "says not supported" 'echo "$OUT" | grep -q "not supported"'
expect arch "nothing downloaded" '[ ! -s "$LOG" ]'
run_case os FreeBSD amd64
expect os "non-zero exit" '[ "$RC" != 0 ]'
expect os "says not supported" 'echo "$OUT" | grep -q "operating system"'
done_case "An unsupported architecture or system is refused"

# 7. Download failure: no checksum file, then a checksum file without the bundle.
BASE_OVERRIDE="file://$T/nowhere" run_case download Darwin x86_64
expect download "non-zero exit" '[ "$RC" != 0 ]'
expect download "says download failed" 'echo "$OUT" | grep -q "download failed"'
expect download "nothing installed" '[ ! -e "$APPS/Wrapt.app" ]'
MISSING="$T/serve-missing"
mkdir -p "$MISSING"
cp "$SERVE/SHA256SUMS" "$MISSING/"
BASE_OVERRIDE="file://$MISSING" run_case download2 Darwin x86_64
expect download2 "non-zero exit" '[ "$RC" != 0 ]'
expect download2 "says download failed" 'echo "$OUT" | grep -q "download failed"'
done_case "A download failure is refused"

# 8. No admin rights: Debian, not root, no sudo.
OSREL='ID=debian' NO_SUDO=1 run_case noadmin Linux x86_64
expect noadmin "non-zero exit" '[ "$RC" != 0 ]'
expect noadmin "says administrator rights" 'echo "$OUT" | grep -q "administrator rights"'
expect noadmin "nothing installed" 'log_lacks apt-get'
done_case "Missing administrator rights are refused"

# 9. The command line alone (--cli): for a server, where a desktop app has no place.
OSREL='ID=ubuntu
ID_LIKE=debian' NO_SUDO=1 ARG=--cli run_case cli Linux x86_64
expect cli "exit 0" '[ "$RC" = 0 ]'
expect cli "wrapt installed" '[ "$("$BINDIR/wrapt" --version)" = "wrapt $V" ]'
expect cli "the wrapt archive, not another one" 'log_has "/wrapt-$V-x86_64-unknown-linux-gnu.tar.gz"'
expect cli "no desktop app, no apt, no sudo" 'log_lacks wrapt-desktop && log_lacks apt-get && log_lacks sudo'
expect cli "names the next command" 'echo "$OUT" | grep -q "wrapt server up"'
expect cli "says how to reach it" 'echo "$OUT" | grep -q "$BINDIR" && echo "$OUT" | grep -q PATH'
OLD=1 ON_PATH=1 ARG=--cli run_case cli-again Linux aarch64
expect cli-again "exit 0" '[ "$RC" = 0 ]'
expect cli-again "the new one replaced the old one" '[ "$("$BINDIR/wrapt" --version)" = "wrapt $V" ]'
expect cli-again "arm archive" 'log_has "aarch64-unknown-linux-gnu.tar.gz"'
expect cli-again "no word about PATH" '! echo "$OUT" | grep -q PATH'
expect cli-again "nothing else left in the folder" '[ "$(ls -A "$BINDIR")" = wrapt ]'
done_case "--cli installs the command line only, and again over an older one"

# 10. A release without desktop apps: the command line, plain words about it, and no question for
# administrator rights, whatever the computer is.
no_app() {
  # no_app <case> <target>: what every computer gets from such a release.
  expect "$1" "exit 0" '[ "$RC" = 0 ]'
  expect "$1" "wrapt installed" '[ "$("$BINDIR/wrapt" --version)" = "wrapt $V" ]'
  expect "$1" "nothing else installed" '[ "$(ls -A "$BINDIR")" = wrapt ] && [ -z "$(ls -A "$APPS")" ]'
  expect "$1" "the archive of this computer" "log_has '/wrapt-$V-$2.tar.gz'"
  expect "$1" "says there is no desktop app yet" 'echo "$OUT" | grep -q "no desktop app yet"'
  expect "$1" "says what it installs instead" 'echo "$OUT" | grep -q "installs the command line instead"'
  expect "$1" "names the next command and Docker" 'echo "$OUT" | grep -q "wrapt server up" && echo "$OUT" | grep -q Docker'
  expect "$1" "does not say that Wrapt can be opened" '! echo "$OUT" | grep -q "Open it from your applications"'
  expect "$1" "nothing of the app" 'log_lacks wrapt-desktop && log_lacks brew && log_lacks hdiutil && log_lacks "^open" && log_lacks apt-get && log_lacks sudo'
}
BASE_OVERRIDE="file://$NOAPP" WITH_BREW=1 run_case mac-noapp Darwin arm64
no_app mac-noapp aarch64-apple-darwin
BASE_OVERRIDE="file://$NOAPP" run_case mac-noapp-intel Darwin x86_64
no_app mac-noapp-intel x86_64-apple-darwin
OSREL='ID=ubuntu
ID_LIKE=debian' BASE_OVERRIDE="file://$NOAPP" run_case linux-noapp Linux x86_64
no_app linux-noapp x86_64-unknown-linux-gnu
OSREL='ID=debian' NO_SUDO=1 BASE_OVERRIDE="file://$NOAPP" run_case linux-noapp-nosudo Linux x86_64
no_app linux-noapp-nosudo x86_64-unknown-linux-gnu
OSREL='ID=fedora' BASE_OVERRIDE="file://$NOAPP" run_case linux-noapp-other Linux x86_64
no_app linux-noapp-other x86_64-unknown-linux-gnu
BASE_OVERRIDE="file://$NOAPP" run_case linux-noapp-arm Linux aarch64
no_app linux-noapp-arm aarch64-unknown-linux-gnu
done_case "A release without desktop apps gives the command line, and it says so"

# 10b. A release with desktop apps, but none for this computer.
run_case linux-arm Linux aarch64
expect linux-arm "exit 0" '[ "$RC" = 0 ]'
expect linux-arm "wrapt installed" '[ -x "$BINDIR/wrapt" ]'
expect linux-arm "says there is no desktop app for it" 'echo "$OUT" | grep -q "no desktop app for this computer"'
done_case "Without a desktop app for the computer the command line is installed, and it says so"

# 11. The command line is refused when it is not the released one or does not start here.
BADCLI="$T/serve-badcli"
mkdir -p "$BADCLI"
cp "$NOAPP"/* "$BADCLI/"
echo tampered > "$BADCLI/wrapt-$V-aarch64-apple-darwin.tar.gz"
BASE_OVERRIDE="file://$BADCLI" OLD=1 run_case cli-mismatch Darwin arm64
expect cli-mismatch "non-zero exit" '[ "$RC" != 0 ]'
expect cli-mismatch "says checksum mismatch" 'echo "$OUT" | grep -q "checksum mismatch"'
expect cli-mismatch "the old one stays" '[ "$(cat "$BINDIR/wrapt")" = old ]'
OLDOS="$T/serve-oldos"
mkdir -p "$OLDOS"
mk_cli "$OLDOS" x86_64-unknown-linux-gnu "$V" 1
sums "$OLDOS"
BASE_OVERRIDE="file://$OLDOS" OLD=1 ARG=--cli run_case cli-oldos Linux x86_64
expect cli-oldos "non-zero exit" '[ "$RC" != 0 ]'
expect cli-oldos "says it does not run here, and where it does" 'echo "$OUT" | grep -q "does not run on this computer" && echo "$OUT" | grep -q "GLIBC_9.99" && echo "$OUT" | grep -q "Ubuntu"'
expect cli-oldos "the old one stays" '[ "$(cat "$BINDIR/wrapt")" = old ]'
ARG=--clu run_case badarg Linux x86_64
expect badarg "non-zero exit" '[ "$RC" != 0 ]'
expect badarg "names the argument" 'echo "$OUT" | grep -q -- "--clu"'
expect badarg "nothing downloaded" '[ ! -s "$LOG" ]'
done_case "A command line that is not the released one, or does not start, is refused"

# 12. User-visible text names no internal packages.
if grep -nE 'OV[0-9]|ADR-[0-9]' "$INSTALL" >/dev/null; then
  fail text "install.sh names an internal package or ADR"
fi
done_case "No internal names in the installer text"

if [ "$failures" -ne 0 ]; then
  echo "$failures failure(s)" >&2
  exit 1
fi
echo "all installer tests passed"
