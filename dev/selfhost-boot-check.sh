#!/usr/bin/env bash
# Boot check of a self-hosted stack (OS3d-2, plan D7): first-admin setup through the link that
# `wrapt server up` printed, a task, a file upload and download through the files origin, and the
# origin, CSP and CORS facts that make browser uploads work. With the analytics parts also a site,
# one visit to it the way the site's host forwards it, and that visit in the reports.
# Usage: dev/selfhost-boot-check.sh <up-output-file> <local|garage> [app-url]
#   app-url defaults to http://localhost:8080. Fictional data only; the password is generated per run.
#   FILES_ORIGIN: where the stack serves files, when not at http://localhost:8090 (local) or :3900.
#   CURL_CA_BUNDLE: read by curl; the authority of a stack with a certificate of its own.
#   SESSION_FILE: where to leave the session of the administrator it makes, for a check that follows.
#   EXPECT_ANALYTICS=1: the stack was started with --with-analytics, so its parts must be ready;
#   without it the server must take no visits.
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

# The server parts of the analytics plugins (ADR-0133): the store and the revenue service answer
# the server, with its own keys, and the server itself takes visits. The collector may need a
# moment after the start.
want=missing
collector=off
[ "${EXPECT_ANALYTICS:-}" = 1 ] && want=ready && collector=ready
for _ in $(seq 1 30); do
  req parts 200 "${api[@]}" "$base/api/v1/analytics/parts"
  jq -e --arg w "$want" --arg c "$collector" \
    '.store == $w and .revenue == $w and .collector == $c' "$tmp/parts.body" >/dev/null && break
  sleep 2
done
jq -e --arg w "$want" '.store == $w and .revenue == $w' "$tmp/parts.body" >/dev/null \
  || fail "the analytics parts are not $want: $(trim "$tmp/parts.body")"
jq -e --arg c "$collector" '.collector == $c' "$tmp/parts.body" >/dev/null \
  || fail "the collector is not $collector: $(trim "$tmp/parts.body")"
echo "ok: GET /api/v1/analytics/parts 200 (store and revenue $want, collector $collector)"

if [ "$collector" = off ]; then
  req visit_off 404 -X POST -H 'Content-Type: text/plain' --data '{}' "$base/_hx/e"
  req script_off 404 -H 'X-Wrapt-Site-Host: www.shop.example' "$base/_hx/s.js"
  echo "ok: without the analytics parts the server takes no visits (404)"
else
  # A site, and a visit that its host forwards: the rule there names the site and the visitor.
  # The address belongs to a public DNS service in the United States, not to a person.
  namespace="shop-$run"
  site="www.shop-$run.example"
  visitor=(-H "X-Wrapt-Site-Host: $site" -H 'X-Wrapt-Visitor-Address: 8.8.8.8' -H "Origin: https://$site"
    -A 'Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0')
  req property 201 "${api[@]}" -X POST --data "$(jq -n --arg n "$namespace" --arg h "$site" \
    '{slug:$n, name:"Example shop", kind:"web", hosts:[{host:$h}]}')" "$base/api/v1/analytics/properties"
  site_key="$(jq -r '.property.browser_keys[0].key // empty' "$tmp/property.body")"
  [ -n "$site_key" ] || fail "the new site has no browser key"
  echo "ok: POST /api/v1/analytics/properties 201 ($site)"

  # The collector hears of a new site after a few seconds; a host that is no site's gets nothing.
  for _ in $(seq 1 45); do
    code="$(curl -sS -o "$tmp/script.body" -w '%{http_code}' "${visitor[@]}" "$base/_hx/s.js" || true)"
    [ "$code" = 200 ] && break
    sleep 2
  done
  [ "$code" = 200 ] || fail "GET /_hx/s.js returned ${code:-none} for the new site: $(trim "$tmp/script.body")"
  [ -s "$tmp/script.body" ] || fail "GET /_hx/s.js is empty"
  req no_site 404 -H 'X-Wrapt-Site-Host: www.unknown.example' "$base/_hx/s.js"
  echo "ok: GET /_hx/s.js 200 for the site, 404 for a host that is none"

  # The visitor agreed to be counted, so the visit counts in every country, and without a table.
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  jq -cn --arg k "$site_key" --arg now "$now" --arg id "visit-$run" --arg who "visitor-$run" --arg site "$site" \
    '{writeKey:$k, sentAt:$now, batch:[{type:"page", messageId:$id, timestamp:$now, anonymousId:$who,
      context:{library:{name:"boot-check", version:"1"}, consent:{analytics:"granted"},
        page:{path:"/pricing", url:("https://" + $site + "/pricing"), title:"Pricing"}}}]}' > "$tmp/visit.json"
  req visit 202 "${visitor[@]}" -X POST -H 'Content-Type: text/plain' --data-binary "@$tmp/visit.json" "$base/_hx/e"
  echo "ok: POST /_hx/e 202 the way the site's host forwards it"

  for _ in $(seq 1 45); do
    req live 200 "${api[@]}" -X POST --data "$(jq -n --arg n "$namespace" '{kind:"live", namespace:$n}')" \
      "$base/api/v1/analytics:query"
    [ "$(jq '.events | length' "$tmp/live.body")" != 0 ] && break
    sleep 2
  done
  jq -e '[.events[] | select(.path == "/pricing")] | length == 1' "$tmp/live.body" >/dev/null \
    || fail "the visit is not among the latest events: $(trim "$tmp/live.body")"
  # The answer of this report is kept for a while, so it is asked for once the visit is stored.
  # The range is explicit: `last` ends at the last full five minutes, before this visit.
  req report 200 "${api[@]}" -X POST --data "$(jq -n --arg n "$namespace" \
    '{kind:"web_stats", namespace:$n, range:{from:(now - 86400 | floor | todate), to:(now + 86400 | floor | todate)}}')" \
    "$base/api/v1/analytics:query"
  jq -e '([.series[].pageviews] | add) == 1 and ([.series[].visitors] | add) == 1' "$tmp/report.body" >/dev/null \
    || fail "the report does not count one visitor and one page view: $(trim "$tmp/report.body")"
  echo "ok: the visit is in the latest events and in the report of the site"

  # The country comes from the table in the image. Only a release has to have one.
  case "$(jq -r '.country // empty' "$tmp/parts.body")" in
    table)
      jq -e '.events[0].country == "US"' "$tmp/live.body" >/dev/null \
        || fail "the visit is not from US: $(jq -c '.events[0].country' "$tmp/live.body")"
      echo "ok: the country of the visitor is known (US)" ;;
    none) echo "NOTE: this image has no country table; the visit's country was not checked" ;;
    *) fail "the parts do not say whether there is a country table: $(trim "$tmp/parts.body")" ;;
  esac
fi

req task 201 "${api[@]}" -X POST --data '{"title":"Boot check task","type":"dev"}' "$base/api/v1/tasks"
key="$(jq -r '.key // empty' "$tmp/task.body")"
[ -n "$key" ] || fail "task response has no key: $(trim "$tmp/task.body")"
echo "ok: POST /api/v1/tasks 201 ($key)"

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

echo "ok: selfhost boot check ($storage) passed"
