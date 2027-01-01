#!/usr/bin/env bash
# Offline checks of dev/threads-rehearsal.sh: what it may delete, and what it tells the server. limactl
# and docker are fakes that keep their machines and containers as folders and files, so nothing real is
# touched. The run ends where the first machine would start.
# shellcheck disable=SC2016 # the single quotes keep $ for the fakes
set -euo pipefail
script="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/threads-rehearsal.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
passed=0
fail() { echo "FAIL $*" >&2; [ ! -s "$tmp/out" ] || sed 's/^/  | /' "$tmp/out" >&2; exit 1; }
ok() { echo "ok   $*"; passed=$((passed + 1)); }

mkdir -p "$tmp/fakes" "$tmp/releases/v1.2.3"
echo sum > "$tmp/releases/v1.2.3/SHA256SUMS"
fake() { printf '#!/usr/bin/env bash\nset -eu\nlast="${@: -1}"\n%s\n' "$2" > "$tmp/fakes/$1"; chmod +x "$tmp/fakes/$1"; }
fake limactl 'echo "$*" >> "$STATE/limactl.log"
case "$1" in
  list) if [ "${2:-}" = -q ]; then ls "$STATE/machines"; else echo "$STATE/machines/$last"; fi ;;
  create) while [ "$1" != --name ]; do shift; done; mkdir "$STATE/machines/$2" ;;
  delete) rm -rf "$STATE/machines/$last" ;;
  *) echo "no machines here" >&2; exit 1 ;;
esac'
fake docker 'echo "$*" >> "$STATE/docker.log"
case "$1" in
  inspect) cat "$STATE/containers/$last" 2>/dev/null ;;
  run) name=; label=
    while [ $# -gt 0 ]; do case "$1" in --name) name=$2 ;; --label) label=${2#*=} ;; esac; shift; done
    [ ! -e "$STATE/containers/$name" ] || exit 1
    echo "$label" > "$STATE/containers/$name" ;;
  rm) rm -f "$STATE/containers/$last" ;;
  build) cat >> "$STATE/dockerfiles" ;;
  buildx) echo sha256:0123 ;;
  create) echo made ;;
esac'

new() { rm -rf "$tmp/state"; mkdir -p "$tmp/state/machines" "$tmp/state/containers"; }
machine() { mkdir "$tmp/state/machines/$1"; echo precious > "$tmp/state/machines/$1/disk"; }
container() { echo "${2:-}" > "$tmp/state/containers/$1"; }
run() { # run [VARIABLE=value...]; the exit code is in $code
  code=0
  env PATH="$tmp/fakes:$PATH" STATE="$tmp/state" NAME=reh SERVER=server:1 WEB=web:1 THREAD=thread:1 "$@" \
    bash "$script" "$tmp/releases" 1.2.3 > "$tmp/out" 2>&1 < /dev/null || code=$?
  [ "$code" -ne 0 ] || fail "the run cannot succeed with these fakes"
}
kept() { [ "$(cat "$tmp/state/machines/$1/disk" 2>/dev/null)" = precious ] || fail "$2: the machine $1 is gone"; }
says() { grep -qF -- "$1" "$tmp/out" || fail "does not say: $1"; }
left() { (shopt -s nullglob; cd "$tmp/state"; echo machines/* containers/*); }

new; machine reh; run
kept reh 'a machine of somebody else'; says 'reh'; says 'NAME'
[ ! -e "$tmp/state/dockerfiles" ] || fail 'it began although the name is taken'
ok 'refuses a name that a machine of somebody else has'

new; machine reh-runner; run MACHINES=2
kept reh-runner 'a second machine of somebody else'
! grep -q '^create' "$tmp/state/limactl.log" || fail 'it made a machine before it refused'
ok 'refuses when the second machine belongs to somebody else'

new; container reh-registry; run
[ -e "$tmp/state/containers/reh-registry" ] || fail 'the container of somebody else is gone'
ok 'refuses a name that a container of somebody else has'

new; machine reh-runner; run MACHINES=1
kept reh-runner 'a run with one machine'
! grep -q 'delete.*reh-runner' "$tmp/state/limactl.log" || fail 'it tried to delete the second machine'
says 'no machines here'
ok 'a run with one machine leaves the name of the second one alone'

[ "$(left)" = machines/reh-runner ] || fail "left behind: $(left)"
ok 'a run that fails takes away what it made'

new; run KEEP=1
[ "$(left)" = machines/reh ] || fail "KEEP=1 left: $(left)"
first="$(find "$tmp/state/machines/reh" -type f -exec cat {} +)"
[ -n "$first" ] || fail 'the machine carries no mark'
ok 'KEEP=1 leaves the machine, with the mark of its run'

echo old > "$tmp/state/machines/reh/disk"; container reh-registry "$first"; run KEEP=1
says 'no machines here'
[ ! -e "$tmp/state/machines/reh/disk" ] || fail 'the machine of the earlier run is still there'
[ "$(find "$tmp/state/machines/reh" -type f -exec cat {} +)" != "$first" ] || fail 'the mark is not of this run'
ok 'the next run replaces what an earlier one left'

mark="$(cd "$tmp/state/machines/reh" && echo *)"
echo precious > "$tmp/state/machines/reh/disk"; echo "20270101000000-$$" > "$tmp/state/machines/reh/$mark"
cp "$tmp/state/dockerfiles" "$tmp/dockerfiles"; run
kept reh 'a run that is still going'; says 'still going'
ok 'refuses while another run with this name is still going'

grep -q '^ENV WRAPT__THREADS__PAIRING__THREAD_IMAGE=.*@sha256:0123' "$tmp/dockerfiles" || fail 'the server is not told the thread image'
! grep -q 'default.toml' "$tmp/dockerfiles" || fail 'it writes into the configuration of the release'
ok 'the server gets the thread image in a variable, whatever its configuration says'

echo "all $passed checks passed"
