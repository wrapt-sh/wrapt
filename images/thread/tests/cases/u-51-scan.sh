#!/usr/bin/env bash
# u-51-scan: the Dockerfile's `scan` target (gitleaks over the image's files, plan D17) reports nothing for
# the tested image, and a negative control proves the scanner and its allow-list would catch a leak: tokens
# generated here (never committed) are planted in our own paths of a throwaway copy of the image, and the same
# scan must fail naming each of them.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

root="$(cd "$TESTS_DIR/../../.." && pwd)"
arch="$(docker image inspect -f '{{.Architecture}}' "$IMAGE")"
leak_image="$PREFIX-leak"
trap 'docker rmi -f "$leak_image" >/dev/null 2>&1 || true' EXIT

scan_build() { # <scan base> [extra build args...]; prints the build log, returns the build status
  local base="$1"
  shift
  (cd "$root" && docker build --progress=plain --platform "linux/$arch" --file images/thread/Dockerfile \
    --target scan --build-arg "SCAN_BASE=$base" --no-cache-filter scan "$@" . 2>&1)
}

# --- the image itself -------------------------------------------------------------------------------------
log="$(scan_build "$IMAGE")"
rc=$?
if [ "$rc" = 0 ]; then
  t_ok "the scan target reports no findings for $IMAGE"
else
  t_fail "the scan target reports no findings for $IMAGE (exit $rc)"
  printf '%s\n' "$log" | grep -oE 'FINDING .*' | sort -u | sed 's/^/  | /'
fi
printf '%s\n' "$log" | grep -E 'scan.sh: scanned|no leaks found|leaks found' | sed 's/^/  | /'

# --- the negative control ---------------------------------------------------------------------------------
c="$(u_start leak)" || { t_fail "start container"; t_done; }
tok() { printf 'ghp_%s' "$(head -c 400 /dev/urandom | LC_ALL=C tr -dc 'A-Za-z0-9' | head -c 36)"; }
paths=(/etc/wrapt-leak.env /usr/local/bin/wrapt-leak.sh /usr/local/lib/wrapt/leak.txt /opt/wrapt/plugins/leak.json /opt/wrapt/agent-driver/leak.js /usr/local/sbin/leak.sh)
for p in "${paths[@]}"; do
  docker exec "$c" sh -c "printf 'GITHUB_TOKEN=%s\n' '$(tok)' > '$p'" || t_fail "plant a token in $p"
done
docker commit "$c" "$leak_image" >/dev/null || t_fail "commit the throwaway image"
docker rm -fv "$c" >/dev/null 2>&1

log="$(scan_build "$leak_image" --build-arg "SCAN_ROOTS=/etc /usr/local /opt/wrapt")"
rc=$?
if [ "$rc" != 0 ]; then t_ok "the scan target fails on an image with planted tokens (exit $rc)"; else t_fail "the scan target fails on an image with planted tokens" "$(printf '%s\n' "$log" | tail -20)"; fi
for p in "${paths[@]}"; do
  if printf '%s\n' "$log" | grep -qE "FINDING github-pat $p\$"; then t_ok "the finding names $p"; else t_fail "the finding names $p" "$(printf '%s\n' "$log" | grep -E 'FINDING|scan.sh' | head -20)"; fi
done
t_check "no planted token is printed in the log (findings are redacted)" bash -c '! grep -qE "ghp_[A-Za-z0-9]{36}" <<<"$1"' _ "$log"

t_done
