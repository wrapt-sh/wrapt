#!/usr/bin/env bash
# Contract-test runner for the wrapt-thread image (ADR-0051, plan section 6).
#
#   tests/run.sh [--image TAG] [--only a,b] [--keep] [--update-golden] [--results FILE]
#
# Cases live in tests/cases/{u,p}-*.sh. u- cases run in default-isolation containers anywhere;
# p- cases need --privileged and run only when the isolation check (plan D14) passes: the daemon
# is not Docker Desktop and a privileged probe sees no host file share. Otherwise they are
# SKIPPED. Test resources are named wrapt-thread-test-<runid>-* and removed on exit.
# shellcheck disable=SC2317,SC2329  # cleanup is called by the EXIT trap
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IMAGE="wrapt-thread:canary"
ONLY=""
KEEP=0
UPDATE_GOLDEN=0
RESULTS=""

while [ $# -gt 0 ]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --only) ONLY="$2"; shift 2 ;;
    --keep) KEEP=1; shift ;;
    --update-golden) UPDATE_GOLDEN=1; shift ;; # cases rewrite tests/golden/*.json instead of comparing
    --results) RESULTS="$2"; shift 2 ;;
    -h | --help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

RUNID="$(date +%H%M%S)$(printf '%04x' $((RANDOM % 65536)))"
PREFIX="wrapt-thread-test-$RUNID"
NET="$PREFIX-net"

cleanup() {
  local rc=$?
  if [ "$KEEP" = 1 ]; then
    echo "--keep: leaving resources labelled wrapt-thread-test=$RUNID (prefix $PREFIX)" >&2
    return $rc
  fi
  local ids
  ids="$(docker ps -aq --filter "label=wrapt-thread-test=$RUNID" 2>/dev/null || true)"
  # shellcheck disable=SC2086
  [ -z "$ids" ] || docker rm -fv $ids >/dev/null 2>&1 || true
  ids="$(docker volume ls -q --filter "label=wrapt-thread-test=$RUNID" 2>/dev/null || true)"
  # shellcheck disable=SC2086
  [ -z "$ids" ] || docker volume rm -f $ids >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  return $rc
}
trap cleanup EXIT
trap 'exit 130' INT TERM

docker image inspect "$IMAGE" >/dev/null 2>&1 || {
  echo "image $IMAGE not found; build it with images/thread/build.sh" >&2
  exit 2
}
docker network create --label "wrapt-thread-test=$RUNID" "$NET" >/dev/null

# --- isolation check for privileged cases (plan D14) --------------------------------------------
PRIV_OK=0
PRIV_REASON=""
os="$(docker info --format '{{.OperatingSystem}}' 2>/dev/null || true)"
if [[ "$os" == *"Docker Desktop"* ]]; then
  PRIV_REASON="the Docker daemon is Docker Desktop ($os); privileged containers there can reach the Mac's shared folders (ADR-0092)"
else
  probe="$(docker run --rm --privileged --entrypoint bash --label "wrapt-thread-test=$RUNID" "$IMAGE" -c '
    grep -E " (virtiofs|9p|fakeowner) " /proc/mounts || true
    grep -E "\<(virtiofs|9p|fakeowner)\>" /proc/self/mountinfo || true
    for d in /sys/bus/virtio/drivers/virtio_fs /sys/bus/virtio/drivers/9pnet_virtio; do [ -e "$d" ] && echo "device driver $d"; done
    true' 2>&1 || echo "probe failed")"
  if [ -n "$probe" ]; then
    PRIV_REASON="the privileged probe found a host file share or failed: $(printf '%s' "$probe" | head -3 | tr '\n' ';')"
  else
    PRIV_OK=1
  fi
fi
[ "$PRIV_OK" = 1 ] && echo "isolation check: passed, privileged (p-) cases will run" ||
  echo "isolation check: NOT passed, p- cases will be skipped: $PRIV_REASON"

export IMAGE RUNID NET PRIV_OK PRIV_REASON UPDATE_GOLDEN
export TESTS_DIR="$HERE"

# --- run the cases ------------------------------------------------------------------------------
[ -z "$RESULTS" ] || : >"$RESULTS"
pass=0 fail=0 skip=0
summary=()
for f in "$HERE"/cases/*.sh; do
  name="$(basename "$f" .sh)"
  if [ -n "$ONLY" ]; then
    hit=0
    IFS=, read -r -a pats <<<"$ONLY"
    for p in "${pats[@]}"; do [[ "$name" == *"$p"* ]] && hit=1; done
    [ "$hit" = 1 ] || continue
  fi
  echo "== $name"
  start=$SECONDS
  if bash "$f"; then rc=0; else rc=$?; fi
  secs=$((SECONDS - start))
  case $rc in
    0) status=PASS; pass=$((pass + 1)) ;;
    77) status=SKIP; skip=$((skip + 1)) ;;
    *) status=FAIL; fail=$((fail + 1)); printf '  FAIL - %s (exit status: %s)\n' "$name" "$rc" ;;
  esac
  summary+=("$(printf '%-5s %-28s %4ss' "$status" "$name" "$secs")")
  [ -z "$RESULTS" ] || printf '%s\t%s\t%s\n' "$name" "$status" "$secs" >>"$RESULTS"
done

echo
echo "== summary (image $IMAGE)"
printf '%s\n' "${summary[@]}"
echo "passed $pass, failed $fail, skipped $skip"
[ "$fail" -eq 0 ]
