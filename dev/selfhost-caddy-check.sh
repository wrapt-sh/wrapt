#!/usr/bin/env bash
# What the installed Caddy tells the server about a request: starts the Caddy image of
# compose.selfhost.yaml with the Caddyfile as Compose renders it, in front of a server that answers
# with the headers it got. A sender cannot name a host, an address or a scheme on any path.
# Usage: dev/selfhost-caddy-check.sh
#   CADDY_CHECK_NAME names its containers and network (default: one of its own per run).
# Needs Docker with Compose, curl and jq. Fictional data only; nothing of an installation is touched.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
name="${CADDY_CHECK_NAME:-wrapt-caddy-check-$$}"
fail() { echo "FAIL: $*" >&2; exit 1; }
for tool in docker curl jq; do command -v "$tool" >/dev/null || fail "$tool is required"; done

tmp="$(mktemp -d)"
cleanup() {
  docker rm -f "$name-caddy" "$name-server" >/dev/null 2>&1 || true
  docker network rm "$name" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

image="$(sed -n 's/^    image: \(caddy:.*\)$/\1/p' "$root/compose.selfhost.yaml")"
[ -n "$image" ] || fail "compose.selfhost.yaml names no Caddy image"

# The stand-in for the server: the public port and the port for runners, each answers with what
# Caddy sent. Without a header the value is empty.
cat > "$tmp/server.Caddyfile" <<'CADDY'
(echo) {
  respond <<TEXT
    port={http.request.local.port}
    uri={http.request.orig_uri}
    host={http.request.header.X-Forwarded-Host}
    for={http.request.header.X-Forwarded-For}
    real={http.request.header.X-Real-Ip}
    proto={http.request.header.X-Forwarded-Proto}
    key={http.request.header.X-Wrapt-Proxy-Key}
    upgrade={http.request.header.Upgrade}
    origin={http.request.header.Origin}
    TEXT 200
}
:8080 {
  import echo
}
:8081 {
  import echo
}
CADDY

docker network create "$name" >/dev/null
docker run -d --name "$name-server" --network "$name" --network-alias server \
  -v "$tmp/server.Caddyfile:/etc/caddy/Caddyfile:ro" "$image" >/dev/null

# start_caddy [NAME=value...]: Caddy with the Caddyfile of an `.env` that holds these settings.
start_caddy() {
  printf '%s\n' "$@" > "$tmp/.env"
  # `config` writes a dollar sign as `$$`, as in the Compose file; the container gets `$`.
  docker compose -f "$root/compose.selfhost.yaml" --env-file "$tmp/.env" --profile caddy \
    config --format json | jq -r '.configs.caddyfile.content' | sed 's/\$\$/$/g' > "$tmp/Caddyfile"
  docker rm -f "$name-caddy" >/dev/null 2>&1 || true
  docker run -d --name "$name-caddy" --network "$name" -p 127.0.0.1::80 \
    -e WRAPT_APP_DOMAIN=http://wrapt.example.test -e WRAPT_FILES_DOMAIN=http://files.wrapt.example.test \
    -e WRAPT_FILES_UPSTREAM=server:8090 \
    -v "$tmp/Caddyfile:/etc/caddy/Caddyfile:ro" "$image" >/dev/null
  address="$(docker port "$name-caddy" 80/tcp | head -n 1)"
  for _ in $(seq 1 30); do
    curl -s -o /dev/null -H 'Host: wrapt.example.test' "http://$address/" && return 0
    sleep 1
  done
  docker logs "$name-caddy" >&2 || true
  fail "Caddy does not answer"
}

# ask <path> [curl args...]: what the server got, in $answer; got <field> prints one line of it.
ask() {
  local path="$1"
  shift
  answer="$(curl -sS --http1.1 --path-as-is --max-time 10 -H 'Host: wrapt.example.test' "$@" "http://$address$path")"
}
got() { printf '%s\n' "$answer" | sed -n "s/^$1=//p"; }
want() {
  local value
  value="$(got "$2")"
  [ "$value" = "$3" ] || fail "$1: $2 is '$value', expected '$3'"
}

start_caddy WRAPT_VERSION=ci

# Without any of the headers the server gets Caddy's own view.
ask /
sender="$(got for)"
[[ "$sender" =~ ^[0-9a-f.:]+$ ]] || fail "Caddy names no single sender on /: '$sender'"
want "/ without headers" host wrapt.example.test
want "/ without headers" proto http
echo "ok: Caddy sees the sender as $sender"

forged=(-H 'X-Forwarded-Host: www.shop.example' -H 'X-Forwarded-For: 203.0.113.7' -H 'X-Forwarded-Proto: https')
for path in / /api/v1/bootstrap /auth/login /_hx/e /_hx/../auth/login; do
  ask "$path" "${forged[@]}"
  want "$path" port 8080
  want "$path" host wrapt.example.test
  want "$path" for "$sender"
  want "$path" proto http
done
echo "ok: a forged host, address or scheme does not come through"

# The two WebSockets of the web app, the live updates and the terminal, come through as they are.
for path in /api/v1/ws '/api/v1/terminal/console?ticket=a.b.c'; do
  ask "$path" -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Origin: http://wrapt.example.test'
  want "$path" port 8080
  want "$path" uri "$path"
  want "$path" upgrade websocket
  want "$path" origin http://wrapt.example.test
done
echo "ok: the WebSockets of the web app come through"

# With runner links the three paths of the runners go to their own port, as before.
key="$(printf '0123456789abcdef%.0s' 1 2 3 4)"
start_caddy WRAPT_VERSION=ci WRAPT_RUNNER_LINK_UPSTREAM=server:8081 "WRAPT_RUNNER_PROXY_KEY=$key"
ask /
sender="$(got for)"
for path in /api/internal/runner-link/v1 /api/internal/runner-pairing/v1/claim /api/internal/runner-pairing/v1/status; do
  ask "$path" "${forged[@]}" -H 'Connection: X-Wrapt-Proxy-Key' -H 'X-Wrapt-Proxy-Key: forged'
  want "$path" port 8081
  want "$path" key "$key"
  want "$path" host wrapt.example.test
  want "$path" for "$sender"
done
ask /api/internal/runner-link/v1/extra "${forged[@]}"
want "another internal path" port 8080
want "another internal path" key ''
echo "ok: the runner paths go to their own port, with the key of Caddy"
