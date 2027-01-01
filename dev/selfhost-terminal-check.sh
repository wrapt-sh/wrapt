#!/usr/bin/env bash
# The terminal of threads on an installation: the server runs its console gateway and passes a
# signed-in person's WebSocket on to it. A made-up ticket of this person gets as far as the gateway,
# which refuses it (401). Without a gateway the server answers 503, and a server that has none at all
# answers 404. A terminal itself needs a machine with a thread: dev/threads-rehearsal.sh.
# Usage: dev/selfhost-terminal-check.sh <session-file> [app-url]
#   The session file is the one dev/selfhost-boot-check.sh writes (SESSION_FILE).
set -euo pipefail

session="$(cat "${1:?usage: $0 <session-file> [app-url]}")"
base="${2:-http://localhost:8080}"
base="${base%/}"

fail() { echo "FAIL: $*" >&2; exit 1; }
encoded() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }

person="$(curl -fsS -H "Cookie: wrapt_session=$session" "$base/api/v1/bootstrap" | jq -r '.user.id // empty')"
[ -n "$person" ] || fail "nobody is signed in"
ticket="$(printf '{"alg":"EdDSA"}' | encoded).$(jq -nc --arg p "$person" '{sub:$p}' | encoded).$(printf 'made up' | encoded)"

# handshake [curl args...]: the status of a WebSocket handshake with the made-up ticket.
handshake() {
  curl -sS --http1.1 --max-time 15 -o /dev/null -w '%{http_code}' \
    -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' \
    -H "Sec-WebSocket-Key: $(openssl rand -base64 16)" -H 'Sec-WebSocket-Protocol: harness.console.v1' \
    "$@" "$base/api/v1/terminal/console?ticket=$ticket" || true
}

# The gateway starts after the server and is there a few seconds later.
for _ in $(seq 1 30); do
  code="$(handshake -H "Cookie: wrapt_session=$session" -H "Origin: $base")"
  [ "$code" = 503 ] || break
  sleep 2
done
[ "$code" = 401 ] || fail "a made-up ticket got ${code:-nothing} instead of the gateway's 401"
code="$(handshake -H "Cookie: wrapt_session=$session" -H 'Origin: https://elsewhere.example')"
[ "$code" = 403 ] || fail "another page's WebSocket got ${code:-nothing} instead of 403"
code="$(handshake -H "Origin: $base")"
[ "$code" = 401 ] || fail "a WebSocket without a session got ${code:-nothing} instead of 401"
echo "ok: the terminal's gateway runs, and only Wrapt's own page of a signed-in person reaches it"
