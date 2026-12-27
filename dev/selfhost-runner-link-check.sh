#!/usr/bin/env bash
# Routing check of a self-hosted stack started with `--runner-links` (runners can dial a server
# stack): through the real Caddy on 443, exactly the runner-link path reaches the sandbox listener,
# no other internal path does, and port 8081 is not published on the host.
# Usage: dev/selfhost-runner-link-check.sh <domain> [stack-home]
#   The stack is already up with `--domain <domain> --home-network --runner-links` (Caddy's local
#   authority, so the certificate is not verified). Fictional data only.
set -euo pipefail

domain="${1:-}"
home="${2:-${WRAPT_SERVER_HOME:-}}"
[ -n "$domain" ] || { echo "usage: $0 <domain> [stack-home]" >&2; exit 2; }
fail() { echo "FAIL: $*" >&2; exit 1; }
command -v curl >/dev/null || fail "curl is required"

LINK=/api/internal/runner-link/v1
CLAIM=/api/internal/runner-pairing/v1/claim
STATUS=/api/internal/runner-pairing/v1/status
post=(-X POST -H 'Content-Type: application/json' -d '{}')

# status <https|direct> <path> [curl args...]: the HTTP status, with a bounded time. An upgraded
# connection (101) stays open, so the time limit ends it and the status is still printed.
via_caddy() {
  local path="$1"
  shift
  curl -sS -k --http1.1 --max-time 5 -o /dev/null -w '%{http_code}' \
    --resolve "$domain:443:127.0.0.1" "$@" "https://$domain$path" 2>/dev/null || true
}
direct() {
  local path="$1"
  shift
  curl -sS --http1.1 --max-time 5 -o /dev/null -w '%{http_code}' "$@" "http://127.0.0.1:8080$path" 2>/dev/null || true
}
upgrade=(-H 'Connection: Upgrade' -H 'Upgrade: wrapt-link')

# Caddy needs a moment to get its local certificate.
code=""
for _ in $(seq 1 30); do
  code="$(via_caddy /api/health/ready)"
  [ "$code" = 200 ] && break
  sleep 2
done
[ "$code" = 200 ] || fail "Caddy does not answer /api/health/ready with 200 (got ${code:-none})"

# The runner-link path: the sandbox listener answers (101, or its own `503` problem when the
# server has no link key); the public router answers something else (404).
public="$(direct "$LINK" "${upgrade[@]}")"
routed="$(via_caddy "$LINK" "${upgrade[@]}")"
echo "runner-link through Caddy: $routed (the public listener answers $public)"
case "$routed" in
  101 | 503) ;;
  *) fail "$LINK through Caddy answered ${routed:-none}, expected the sandbox listener's 101 (or its 503)" ;;
esac
[ "$routed" != "$public" ] || fail "$LINK through Caddy gets the public router's answer ($public)"

# The pairing claim and status paths: a JSON POST gets the sandbox listener's pairing answer (`503`
# with the threads module off, or the `422` `validation_failed` problem for the empty body); the
# public listener answers `404`.
for path in "$CLAIM" "$STATUS"; do
  public="$(direct "$path" "${post[@]}")"
  routed="$(via_caddy "$path" "${post[@]}")"
  echo "$path through Caddy: $routed (the public listener answers $public)"
  case "$routed" in
    503 | 422) ;;
    *) fail "$path through Caddy answered ${routed:-none}, expected the sandbox listener's 503 or 422" ;;
  esac
  [ "$routed" != "$public" ] || fail "$path through Caddy gets the public router's answer ($public)"
done

# Any other internal path must get exactly what the public listener gives it.
for path in "${LINK%/v1}/v2" "$LINK/extra" /api/internal/sandbox/v1/poll /api/internal/runner-pairing/v1/other /mcp /api/internal; do
  want="$(direct "$path" "${upgrade[@]}")"
  got="$(via_caddy "$path" "${upgrade[@]}")"
  echo "$path through Caddy: $got (the public listener answers $want)"
  [ "$got" = "$want" ] || fail "$path through Caddy answered $got, the public router answers $want: it must not reach the sandbox listener"
  case "$got" in 101 | 503) fail "$path through Caddy looks like a sandbox listener answer ($got)" ;; esac
done

# The sandbox listener is never published on the host.
if command -v ss >/dev/null && ss -ltnH 'sport = :8081' | grep -q .; then
  fail "port 8081 is listening on the host"
fi
if [ -n "$home" ] && [ -f "$home/compose.selfhost.yaml" ]; then
  published="$(docker compose --project-directory "$home" -f "$home/compose.selfhost.yaml" --env-file "$home/.env" port server 8081 2>/dev/null || true)"
  # `docker compose port` prints nothing or ":0" for a port with no host binding.
  case "$published" in
    "" | ":0") ;;
    *) fail "port 8081 of the server is published as $published" ;;
  esac
fi

compose=()
if [ -n "$home" ] && [ -f "$home/compose.selfhost.yaml" ]; then
  compose=(docker compose --project-directory "$home" -f "$home/compose.selfhost.yaml" --env-file "$home/.env")
fi

# The key wiring (needs the stack's home). Nothing here prints the key or the rendered config.
if [ "${#compose[@]}" -gt 0 ]; then
  # The value as Compose decodes it: surrounding single or double quotes and a trailing ` # comment`
  # are not part of it.
  key="$(sed -n 's/^WRAPT_RUNNER_PROXY_KEY=//p' "$home/.env" | tail -n 1 \
    | sed -E -e "s/^'([^']*)'.*/\1/" -e 's/^"([^"]*)".*/\1/' -e 's/[[:space:]]+#.*$//' -e 's/[[:space:]]+$//')"
  printf '%s' "$key" | grep -Eq '^[0-9a-f]{64}$' || fail "WRAPT_RUNNER_PROXY_KEY in .env is not 64 hex digits"
  if command -v sha256sum >/dev/null; then
    hash="$(printf '%s' "$key" | sha256sum | cut -d' ' -f1)"
  else
    hash="$(printf '%s' "$key" | shasum -a 256 | cut -d' ' -f1)"
  fi
  wrote="$(sed -n 's/^WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256=//p' "$home/pairing.env" | head -n 1)"
  [ "$hash" = "$wrote" ] || fail "the SHA-256 of the key in .env is not the hash in pairing.env"
  # Captured first: with `pipefail`, `grep -q` closing the pipe early could fail the writer.
  rendered="$("${compose[@]}" config 2>/dev/null || true)"
  grep -qF "request_header @wrapt_runner X-Wrapt-Proxy-Key $key" <<<"$rendered" \
    || fail "the rendered Compose config does not send the key on the runner paths"
  unset rendered
  echo "proxy key wiring ok"

  # Per-client keying through Caddy, and a direct caller's forged header (T9).
  # 1. Requests through Caddy from this host, without `Upgrade`, are each answered at once by the
  #    link limit, which runs first. They all share one client (the host, as Caddy reports it), so
  #    the host's own bucket empties and one answers `429`. Without the proxy key every client of
  #    Caddy would share Caddy's address instead.
  limited=""
  for _ in $(seq 1 40); do
    [ "$(via_caddy "$LINK")" = 429 ] && { limited=yes; break; }
  done
  [ -n "$limited" ] || fail "40 link requests through Caddy never got 429: the link limit is not applied to the client"
  # 1b. A client that names the key header in `Connection` must not make Caddy drop it
  #     (`reverse_proxy` strips every header the client lists there). The host's bucket is empty now
  #     and refills one token every 2 s, so at most one of these 3 can pass on a refilled token.
  #     Without the fix the key would be stripped, the request keyed on Caddy's own fresh bucket,
  #     and all 3 would pass.
  limited=""
  for _ in 1 2 3; do
    [ "$(via_caddy "$LINK" -H 'Connection: X-Wrapt-Proxy-Key')" = 429 ] && { limited=yes; break; }
  done
  [ -n "$limited" ] || fail "3 link requests with 'Connection: X-Wrapt-Proxy-Key' never got 429: the client can make Caddy strip the proxy key"
  # 2. A request from inside the `caddy` container straight to the sandbox listener comes from
  #    Caddy's own address (the address Caddy's forwarded requests also come from) with a forged
  #    `X-Forwarded-For` naming the host's address, the client of the emptied bucket. It carries no
  #    key, so the forged header must be ignored and the request keyed on Caddy's address, whose
  #    bucket is not the host's: the listener answers for itself (`503` or `426`), not `429`.
  #    Together: the limit is per client through Caddy, and a direct caller cannot borrow a client.
  caddy_id="$("${compose[@]}" ps -q caddy 2>/dev/null | head -n 1)"
  gateway=""
  [ -n "$caddy_id" ] && gateway="$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.Gateway}} {{end}}' "$caddy_id" 2>/dev/null | awk '{print $1}')"
  [ -n "$gateway" ] || gateway=127.0.0.1
  direct_out="$("${compose[@]}" exec -T caddy timeout 10 wget -S -O /dev/null \
    --header "X-Forwarded-For: $gateway" "http://server:8081$LINK" 2>&1 || true)"
  direct_code="$(printf '%s\n' "$direct_out" | grep -m1 -Eo 'HTTP/[0-9.]+ [0-9]+' | awk '{print $2}')"
  echo "runner-link straight to the sandbox listener with a forged client: ${direct_code:-none}"
  [ -n "$direct_code" ] || fail "no status line from the direct request to the sandbox listener"
  [ "$direct_code" != 429 ] || fail "a direct caller's forged X-Forwarded-For hit the host's bucket (429): the header is not ignored"
  case "$direct_code" in 503 | 426) ;; *) fail "the sandbox listener answered $direct_code to the direct request, expected 503 or 426" ;; esac
fi
echo "runner-link routing ok"
