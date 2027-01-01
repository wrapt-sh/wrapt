#!/usr/bin/env bash
# Boot check of a self-hosted stack (OS3d-2, plan D7): first-admin setup through the link that
# `wrapt server up` printed, a loop, a thread, a file upload and download through the files origin, the
# origin, CSP and CORS facts that make browser uploads work, and that no plugin is there (ADR-0135).
# Usage: dev/selfhost-boot-check.sh <up-output-file> <local|garage> [app-url]
#   app-url defaults to http://localhost:8080. Fictional data only; the password is generated per run.
#   FILES_ORIGIN: where the stack serves files, when not at http://localhost:8090 (local) or :3900.
#   CURL_CA_BUNDLE: read by curl; the authority of a stack with a certificate of its own.
#   SESSION_FILE: where to leave the session of the administrator it makes, for a check that follows.
#   KEPT_FILE: where to write down the loop, the thread and the file it makes, for
#   dev/selfhost-kept-check.sh.
#   STACK_HOME: the folder of the installation (WRAPT_SERVER_HOME). A thread needs a computer that
#   runs it, and a fresh installation has none: the check writes one into the database of the stack,
#   which no real computer is behind. Without STACK_HOME it makes no thread and uploads no file.
set -euo pipefail

up_output="${1:-}"
storage="${2:-}"
base="${3:-http://localhost:8080}"
base="${base%/}"
[ -n "$up_output" ] && [ -f "$up_output" ] || { echo "usage: $0 <up-output-file> <local|garage> [app-url]" >&2; exit 2; }
case "$storage" in
  local) files_origin="http://localhost:8090" ;;
  garage) files_origin="http://localhost:3900" ;;
  *) echo "usage: $0 <up-output-file> <local|garage> [app-url]" >&2; exit 2 ;;
esac
files_origin="${FILES_ORIGIN:-$files_origin}"
app_origin="$base"

fail() { echo "FAIL: $*" >&2; exit 1; }
command -v curl >/dev/null || fail "curl is required"
command -v jq >/dev/null || fail "jq is required"
command -v openssl >/dev/null || fail "openssl is required"
command -v cmp >/dev/null || fail "cmp is required"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
jar="$tmp/cookies"

trim() { head -c 300 "$1" | tr '\n' ' '; }

# req <name> <expected-status> <curl args...>: runs curl, stores $tmp/<name>.body and
# $tmp/<name>.head, fails with the trimmed body unless the status is the expected one.
req() {
  local name="$1" want="$2" code
  shift 2
  code="$(curl -sS -o "$tmp/$name.body" -D "$tmp/$name.head" -w '%{http_code}' "$@" || true)"
  [ "$code" = "$want" ] || fail "$name returned ${code:-none}, expected $want: $(trim "$tmp/$name.body")"
}

# header <name> <header-name>: the value of a response header, trimmed (case-insensitive).
header() {
  grep -i "^$2:" "$tmp/$1.head" | tail -n 1 | cut -d: -f2- | tr -d '\r' | sed 's/^ *//; s/ *$//' || true
}

origin_of() { printf '%s' "$1" | sed -E 's#^(https?://[^/]+).*#\1#'; }

# The app answers before the check starts (wrapt server up waited for it); allow a short grace.
for _ in $(seq 1 30); do
  code="$(curl -s -o /dev/null -w '%{http_code}' "$base/api/health/ready" || true)"
  [ "$code" = "200" ] && break
  sleep 2
done
[ "${code:-}" = "200" ] || fail "GET $base/api/health/ready did not return 200 (last: ${code:-none})"
echo "ok: GET /api/health/ready 200"

# The instance is configured for this computer only (loopback public URL and published port), so
# the server proves a browser on this computer local, through the published loopback port too.
case "$(origin_of "$base")" in
  http://localhost*|http://127.0.0.1*)
    req options 200 "$base/auth/options"
    jq -e '.local == true' "$tmp/options.body" >/dev/null \
      || fail "GET /auth/options did not report local=true through the published port: $(trim "$tmp/options.body")"
    echo "ok: GET /auth/options reports local=true on this computer"
    ;;
esac

# The setup link and its token (the token is a secret: never printed).
link="$(grep -o 'http[^ ]*/setup#token=[A-Za-z0-9_-]*' "$up_output" | head -n 1 || true)"
[ -n "$link" ] || fail "no setup link in $up_output"
token="${link#*#token=}"
[ -n "$token" ] || fail "the setup link has no token"
echo "ok: setup link found in the up output"

json=(-H 'Content-Type: application/json')
origin=(-H "Origin: $app_origin")

req exchange 204 -c "$jar" -b "$jar" "${origin[@]}" "${json[@]}" \
  -X POST --data "$(jq -n --arg t "$token" '{token:$t}')" "$base/auth/setup/exchange"
grep -q 'wrapt_setup' "$jar" || fail "setup exchange set no wrapt_setup cookie"
echo "ok: POST /auth/setup/exchange 204 with the setup cookie"

run="$(openssl rand -hex 4)"
email="ada-$run@wrapt.example"
password="ci-$(openssl rand -hex 16)"
req admin 200 -c "$jar" -b "$jar" "${origin[@]}" "${json[@]}" -X POST \
  --data "$(jq -n --arg e "$email" --arg p "$password" \
    '{email:$e, display_name:"Ada Quill", password:$p, preset:"personal"}')" \
  "$base/auth/setup/admin"
jq -e '.redirect == "/"' "$tmp/admin.body" >/dev/null || fail "setup admin body is not a redirect to /: $(trim "$tmp/admin.body")"
grep -q 'wrapt_session' "$jar" || fail "setup admin set no wrapt_session cookie"
echo "ok: POST /auth/setup/admin 200 with wrapt_session cookie"
if [ -n "${SESSION_FILE:-}" ]; then
  (umask 077 && awk '$6 ~ /^(__Host-)?wrapt_session$/ { print $7 }' "$jar" > "$SESSION_FILE")
  [ -s "$SESSION_FILE" ] || fail "no session for $SESSION_FILE"
fi

req bootstrap 200 -b "$jar" "$base/api/v1/bootstrap"
csrf="$(jq -r '.csrf_token // empty' "$tmp/bootstrap.body")"
[ -n "$csrf" ] || fail "bootstrap carries no csrf_token: $(trim "$tmp/bootstrap.body")"
jq -e --arg e "$email" '.role == "admin" and .user.email == $e' "$tmp/bootstrap.body" >/dev/null \
  || fail "bootstrap is not the new admin: $(trim "$tmp/bootstrap.body")"
echo "ok: GET /api/v1/bootstrap 200 (the new admin, csrf_token present)"

api=(-b "$jar" "${origin[@]}" -H "X-CSRF-Token: $csrf" "${json[@]}")

# Finish the instance setup (the admin's session is fresh): required steps first, then complete.
req steps 200 "${api[@]}" "$base/api/v1/admin/instance/steps"
for step in $(jq -r '.items[] | select(.required == true and .state != "done") | .id' "$tmp/steps.body"); do
  curl -sS -o /dev/null "${api[@]}" -X POST --data '{}' "$base/api/v1/admin/instance/steps/$step:complete" || true
done
code="$(curl -sS -o "$tmp/complete.body" -w '%{http_code}' "${api[@]}" -X POST --data '{}' \
  "$base/api/v1/admin/instance/setup:complete" || true)"
case "$code" in 200|204) ;; *) fail "setup:complete returned ${code:-none}: $(trim "$tmp/complete.body")" ;; esac
echo "ok: POST /api/v1/admin/instance/setup:complete $code"

# Setup is complete: the link and the exchange answer nothing (404), so the link works once.
req exchange_done 404 "${origin[@]}" "${json[@]}" \
  -X POST --data "$(jq -n --arg t "$token" '{token:$t}')" "$base/auth/setup/exchange"
echo "ok: the setup link is dead once setup is complete (404)"

# An installation is Wrapt itself: it has no plugin, and says so for what one would do.
req plugins 200 "${api[@]}" "$base/api/v1/plugins"
jq -e '[.items[] | select(.core == false)] | length == 0' "$tmp/plugins.body" >/dev/null \
  || fail "the installation has a plugin: $(jq -c '[.items[] | select(.core == false) | .id]' "$tmp/plugins.body")"
req no_tasks 404 "${api[@]}" "$base/api/v1/tasks"
jq -e '.module_code == "plugin_unavailable"' "$tmp/no_tasks.body" >/dev/null \
  || fail "GET /api/v1/tasks does not say that the plugin is missing: $(trim "$tmp/no_tasks.body")"
req no_visits 404 -X POST -H 'Content-Type: text/plain' --data '{}' "$base/_hx/e"
echo "ok: the installation has no plugin"

req loop 201 "${api[@]}" -X POST \
  --data '{"name":"Boot check loop","definition":{"instructions":"Say that the boot check ran."}}' "$base/api/v1/loops"
loop="$(jq -r '.loop.key // empty' "$tmp/loop.body")"
[ -n "$loop" ] || fail "the new loop has no key: $(trim "$tmp/loop.body")"
req loop_again 200 "${api[@]}" "$base/api/v1/loops/$loop"
echo "ok: POST /api/v1/loops 201 ($loop)"

if [ -z "${STACK_HOME:-}" ]; then
  echo "NOTE: STACK_HOME is not set, so no thread was made and no file uploaded"
  echo "ok: selfhost boot check ($storage) passed"
  exit 0
fi

stack=(docker compose --project-directory "$STACK_HOME" -f "$STACK_HOME/compose.selfhost.yaml" --env-file "$STACK_HOME/.env")

# The help of the command line names no command of a plugin that is not here.
"${stack[@]}" exec -T server wrapt --help > "$tmp/help.txt" || fail "wrapt --help does not run in the server's container"
grep -qE '^  threads ' "$tmp/help.txt" || fail "wrapt --help does not list threads: $(trim "$tmp/help.txt")"
listed="$(grep -oE '^  (ab|boards|campaigns|crm|mail|meetings|notes|product|revenue|seed|tasks|web) ' "$tmp/help.txt" | tr -d '\n')" || true
[ -z "$listed" ] || fail "wrapt --help lists commands of plugins:$listed"
echo "ok: the command line lists no command of a plugin"

# The part that connects to runners runs, and nobody outside the container reaches its listener.
"${stack[@]}" logs --no-color server > "$tmp/server.log" 2>&1 || fail "no log of the server"
grep -q 'serving the sandbox listener' "$tmp/server.log" || fail "the server does not connect to runners"
published="$("${stack[@]}" port server 8081 2>/dev/null || true)"
case "$published" in ''|*:0) ;; *) fail "the sandbox listener is published at $published" ;; esac
"${stack[@]}" exec -T server getent hosts host.docker.internal >/dev/null \
  || fail "the server does not know the computer it runs on (host.docker.internal)"
echo "ok: the server can connect to a runner on its own computer"

# What a real computer announces to the server, and an account of a made-up person.
"${stack[@]}" exec -T postgres psql -q -v ON_ERROR_STOP=1 -U workplace -d workplace <<'SQL' || fail "no computer for the thread"
INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING;
INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity)
  VALUES ('default', 'k8s', true, true, 'k8s:boot-check/default') ON CONFLICT DO NOTHING;
INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at)
  VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '1 day', now()) ON CONFLICT DO NOTHING;
SQL
me="$(jq -r '.user.id' "$tmp/bootstrap.body")"
req bucket 201 "${api[@]}" -X POST --data "$(jq -n --arg me "$me" \
  '{label:"boot-check", provider:"anthropic", sharing:"personal", holder_id:$me, plan:"Claude Max", slots:1}')" \
  "$base/api/v1/threads/pool/buckets"
req credential 200 "${api[@]}" -X POST \
  --data "$(jq -n --arg s "sk-ant-oat01-boot-check-$(openssl rand -hex 24)" '{credential_type:"claude_oauth_token", secret:$s}')" \
  "$base/api/v1/threads/pool/buckets/$(jq -r .id "$tmp/bucket.body")/credential"
req thread 201 "${api[@]}" -X POST --data '{"goal":"Say that the boot check ran."}' "$base/api/v1/threads"
key="$(jq -r '.key // empty' "$tmp/thread.body")"
[ -n "$key" ] || fail "the new thread has no key: $(trim "$tmp/thread.body")"
req thread_again 200 "${api[@]}" "$base/api/v1/threads/$key"
echo "ok: POST /api/v1/threads 201 ($key)"

# A 150-byte PNG-looking file: the signature is enough for the content sniffer.
file="$tmp/logo.png"
{ printf '\x89PNG\r\n\x1a\n'; head -c 142 /dev/urandom; } > "$file"
size="$(wc -c < "$file" | tr -d ' ')"
sha="$(openssl dgst -sha256 "$file" | sed 's/^.*= *//')"

req register 201 "${api[@]}" -X POST --data "$(jq -n --arg o "$key" --arg s "$sha" --argjson z "$size" \
  '{filename:"logo.png", content_type:"image/png", size:$z, sha256:$s, purpose:"attachment", owner_ref:$o}')" \
  "$base/api/v1/files/uploads"
upload_id="$(jq -r '.upload_id // empty' "$tmp/register.body")"
mode="$(jq -r '.mode // empty' "$tmp/register.body")"
put_url="$(jq -r '.parts[0].url // empty' "$tmp/register.body")"
[ -n "$upload_id" ] && [ -n "$put_url" ] || fail "upload registration has no id or URL: $(trim "$tmp/register.body")"
[ "$mode" = "single" ] || fail "upload mode is '$mode', expected single"
echo "ok: POST /api/v1/files/uploads 201 (single)"

put_origin="$(origin_of "$put_url")"
[ "$put_origin" != "$app_origin" ] || fail "the presigned URL is on the app origin $app_origin"
[ "$put_origin" = "$files_origin" ] || fail "the presigned URL origin is $put_origin, expected $files_origin"
echo "ok: the presigned URL is on $files_origin, not on the app origin"

req root 200 "$base/"
csp="$(header root content-security-policy)"
[ -n "$csp" ] || fail "GET / has no Content-Security-Policy header"
connect="$(printf '%s' "$csp" | tr ';' '\n' | sed 's/^ *//' | grep '^connect-src' || true)"
case " $connect " in
  *" $files_origin "*) ;;
  *) fail "CSP connect-src does not name $files_origin: $connect" ;;
esac
echo "ok: the SPA CSP connect-src names $files_origin"

code="$(curl -sS -o "$tmp/preflight.body" -D "$tmp/preflight.head" -w '%{http_code}' -X OPTIONS \
  -H "Origin: $app_origin" -H 'Access-Control-Request-Method: PUT' \
  -H 'Access-Control-Request-Headers: content-type' "$put_url" || true)"
case "$code" in 2??) ;; *) fail "CORS preflight returned ${code:-none}: $(trim "$tmp/preflight.body")" ;; esac
allow="$(header preflight access-control-allow-origin)"
[ "$allow" = "$app_origin" ] || [ "$allow" = "*" ] \
  || fail "CORS preflight on the presigned URL does not allow $app_origin (allow-origin: '${allow}')"
echo "ok: CORS preflight on the presigned URL allows the app origin"

# The store takes the bytes straight from the browser's PUT; no session, no CSRF.
code="$(curl -sS -o "$tmp/put.body" -w '%{http_code}' -X PUT -H "Origin: $app_origin" \
  -H 'Content-Type: image/png' --data-binary "@$file" "$put_url" || true)"
case "$code" in 2??) ;; *) fail "PUT to the presigned URL returned ${code:-none}: $(trim "$tmp/put.body")" ;; esac
echo "ok: PUT bytes to the presigned URL $code"

req complete 200 "${api[@]}" -X POST --data '{}' "$base/api/v1/files/uploads/$upload_id:complete"
jq -e '.status == "ready"' "$tmp/complete.body" >/dev/null \
  || fail "the upload is not ready after :complete: $(trim "$tmp/complete.body")"
echo "ok: POST :complete 200 (ready)"

# The content endpoint answers 302 to a presigned GET on the files origin; follow it without the session.
req content 302 -b "$jar" "$base/api/v1/files/$upload_id/content"
location="$(header content location)"
[ -n "$location" ] || fail "content redirect has no Location"
[ "$(origin_of "$location")" = "$files_origin" ] \
  || fail "content redirect goes to $(origin_of "$location"), expected $files_origin"
code="$(curl -sS -L -o "$tmp/download.png" -w '%{http_code}' "$location" || true)"
[ "$code" = "200" ] || fail "GET of the content URL returned ${code:-none}"
cmp -s "$file" "$tmp/download.png" || fail "the downloaded bytes differ from the uploaded bytes"
echo "ok: GET /api/v1/files/{id}/content 302 then 200 with identical bytes"
if [ -n "${KEPT_FILE:-}" ]; then printf '%s\n' "$loop" "$key" "$upload_id" "$sha" > "$KEPT_FILE"; fi

echo "ok: selfhost boot check ($storage) passed"
