#!/usr/bin/env bash
# What the installed Caddy tells the server about a request (ADR-0133): starts the Caddy image of
# compose.selfhost.yaml with the Caddyfile as Compose renders it, in front of a server that answers
# with the headers it got. On `/_hx/*`, where sites forward their visits, the headers that name the
# site and the visitor come through and Caddy's own view of the address is the last entry; on every
# other path a sender cannot name a host or an address.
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
    site={http.request.header.X-Wrapt-Site-Host}
    visitor={http.request.header.X-Wrapt-Visitor-Address}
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

# start_caddy [NAME=value...]: Caddy with the Caddyfile of an `.env` that holds these settings, at
# $scheme (http, or https with a certificate of its own).
scheme=http
start_caddy() {
  printf '%s\n' "$@" > "$tmp/.env"
  # `config` writes a dollar sign as `$$`, as in the Compose file; the container gets `$`.
  docker compose -f "$root/compose.selfhost.yaml" --env-file "$tmp/.env" --profile caddy \
    config --format json | jq -r '.configs.caddyfile.content' | sed 's/\$\$/$/g' > "$tmp/Caddyfile"
  docker rm -f "$name-caddy" >/dev/null 2>&1 || true
  local port=80
  [ "$scheme" = https ] && port=443
  docker run -d --name "$name-caddy" --network "$name" -p "127.0.0.1::$port" \
    -e "WRAPT_APP_DOMAIN=$scheme://wrapt.example.test" -e "WRAPT_FILES_DOMAIN=$scheme://files.wrapt.example.test" \
    -e WRAPT_FILES_UPSTREAM=server:8090 \
    -v "$tmp/Caddyfile:/etc/caddy/Caddyfile:ro" "$image" >/dev/null
  address="$(docker port "$name-caddy" "$port/tcp" | head -n 1)"
  for _ in $(seq 1 30); do
    curl -sk -o /dev/null --connect-to "::$address" "$scheme://wrapt.example.test/" && return 0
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

# Without any of the headers the server gets Caddy's own view, on both kinds of path.
ask /
sender="$(got for)"
[[ "$sender" =~ ^[0-9a-f.:]+$ ]] || fail "Caddy names no single sender on /: '$sender'"
echo "Caddy sees the sender as $sender"
for path in / /_hx/e; do
  ask "$path"
  want "$path without headers" host wrapt.example.test
  want "$path without headers" for "$sender"
  want "$path without headers" real ''
  want "$path without headers" proto http
done
echo "ok: without the headers the server gets Caddy's view"

# What a host such as Vercel sends: the site and the visitor come through, Caddy's entry is last.
vercel=(-H 'X-Forwarded-Host: www.shop.example' -H 'X-Forwarded-For: 203.0.113.7' -H 'X-Real-IP: 203.0.113.7')
for path in /_hx/e /_hx/s.js '/_hx/policy?v=1'; do
  ask "$path" -X POST --data '{}' "${vercel[@]}"
  want "$path" port 8080
  want "$path" uri "$path"
  want "$path" host www.shop.example
  want "$path" for "203.0.113.7, $sender"
  want "$path" real 203.0.113.7
done
# What the rules for nginx, Caddy and Cloudflare send.
ask /_hx/e -H 'X-Wrapt-Site-Host: www.shop.example' -H 'X-Wrapt-Visitor-Address: 203.0.113.7'
want "/_hx/e with our headers" site www.shop.example
want "/_hx/e with our headers" visitor 203.0.113.7
want "/_hx/e with our headers" host wrapt.example.test
want "/_hx/e with our headers" for "$sender"
echo "ok: /_hx/* names the site and the visitor"

# A sender's own list stays, in one line and in several, but the last entry is always Caddy's.
ask /_hx/e -H 'X-Forwarded-For: 198.51.100.1, 203.0.113.9' -H 'X-Real-IP: 198.51.100.1'
want "a forged list" for "198.51.100.1, 203.0.113.9, $sender"
ask /_hx/e -H 'X-Forwarded-For: 198.51.100.1' -H 'X-Forwarded-For: 203.0.113.9'
want "a forged list in two lines" for "198.51.100.1, 203.0.113.9, $sender"
ask /_hx/e -H 'X-Forwarded-For: 198.51.100.1' -H 'Connection: X-Forwarded-For'
want "a list named in Connection" for "$sender"
# Nobody asked for the scheme: Caddy says what it saw.
ask /_hx/e -H 'X-Forwarded-Proto: https'
want "a forged scheme" proto http
echo "ok: the last entry of X-Forwarded-For is the sender Caddy sees"

# Everywhere else the first two headers are Caddy's own.
for path in / /api/v1/bootstrap /auth/login /_hx /_hxx/e /api/v1/_hx/e /_hx/../auth/login /_hx/%2e%2e/auth/login; do
  ask "$path" "${vercel[@]}" -H 'X-Forwarded-Proto: https'
  want "$path" port 8080
  want "$path" host wrapt.example.test
  want "$path" for "$sender"
  want "$path" proto http
done
echo "ok: on other paths a forged host, address or scheme does not come through"

# With runner links the three paths of the runners go to their own port, as before.
key="$(printf '0123456789abcdef%.0s' 1 2 3 4)"
start_caddy WRAPT_VERSION=ci WRAPT_RUNNER_LINK_UPSTREAM=server:8081 "WRAPT_RUNNER_PROXY_KEY=$key"
ask /
sender="$(got for)"
for path in /api/internal/runner-link/v1 /api/internal/runner-pairing/v1/claim /api/internal/runner-pairing/v1/status; do
  ask "$path" "${vercel[@]}" -H 'Connection: X-Wrapt-Proxy-Key' -H 'X-Wrapt-Proxy-Key: forged'
  want "$path" port 8081
  want "$path" key "$key"
  want "$path" host wrapt.example.test
  want "$path" for "$sender"
done
ask /_hx/e "${vercel[@]}"
want "/_hx/e next to runner links" port 8080
want "/_hx/e next to runner links" key ''
want "/_hx/e next to runner links" host www.shop.example
want "/_hx/e next to runner links" for "203.0.113.7, $sender"
ask /api/internal/runner-link/v1/extra "${vercel[@]}"
want "another internal path" port 8080
want "another internal path" key ''
echo "ok: the runner paths are as before"

# Over HTTPS Caddy announces HTTP/3 for its own address. A site passes the answers of `/_hx/*` on
# to its visitors as its own, and would announce what it may not have.
scheme=https
start_caddy WRAPT_VERSION=ci WRAPT_CADDY_TLS=internal
alt_svc() {
  curl -sSk --path-as-is --max-time 10 -D - -o /dev/null --connect-to "::$address" "https://wrapt.example.test$1" \
    | tr -d '\r' | sed -n 's/^[Aa]lt-[Ss]vc: *//p'
}
[ -n "$(alt_svc /)" ] || fail "Caddy no longer announces HTTP/3 on /: this check proves nothing"
for path in /_hx/s.js /_hx/policy; do
  [ -z "$(alt_svc "$path")" ] || fail "$path announces HTTP/3 in the name of the site: $(alt_svc "$path")"
done
echo "ok: /_hx/* does not announce HTTP/3 in the name of the site"
