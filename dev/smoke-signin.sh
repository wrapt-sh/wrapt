#!/usr/bin/env bash
# Sign-in smoke check against a running stack: password sign-in with the fixture person Maya
# (fixtures/people.json, loaded by `wrapt-server fixtures load`).
# Usage: dev/smoke-signin.sh [base-url]   (default http://127.0.0.1:8080)
set -euo pipefail

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

base="${1:-http://127.0.0.1:8080}"
base="${base%/}"
origin="${WRAPT_APP_ORIGIN:-http://localhost:5173}"
fixtures="${BASH_SOURCE[0]%/*}/../fixtures/people.json"

fail() { echo "FAIL: $*" >&2; exit 1; }
command -v curl >/dev/null || fail "curl is required"
command -v jq >/dev/null || fail "jq is required"
[ -f "$fixtures" ] || fail "fixture file not found: $fixtures"
# The fixture person with the admin role; the file is plain JSON, so jq reads it.
maya_email="$(jq -r '[.[] | select(.role == "admin")][0].email' "$fixtures")"
maya_password="$(jq -r '[.[] | select(.role == "admin")][0].password' "$fixtures")"
[ -n "$maya_email" ] && [ "$maya_email" != "null" ] || fail "no admin in $fixtures"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
jar="$tmp/cookies"

for _ in $(seq 1 60); do
  code="$(curl -s -o /dev/null -w '%{http_code}' "$base/api/health/ready" || true)"
  [ "$code" = "200" ] && break
  sleep 1
done
[ "${code:-}" = "200" ] || fail "GET $base/api/health/ready did not return 200 within 60 s (last: ${code:-none})"
echo "ok: GET /api/health/ready 200"

code="$(curl -s -o "$tmp/signin.out" -w '%{http_code}' -c "$jar" \
  -H "Origin: $origin" \
  --data-urlencode "email=$maya_email" --data-urlencode "password=$maya_password" \
  --data-urlencode "return=/" \
  "$base/auth/password/sign-in" || true)"
[ "$code" = "303" ] || fail "POST /auth/password/sign-in returned $code, expected 303: $(head -c 300 "$tmp/signin.out")"
grep -q 'wrapt_session' "$jar" || fail "POST /auth/password/sign-in set no wrapt_session cookie"
echo "ok: POST /auth/password/sign-in 303 with wrapt_session cookie"

code="$(curl -s -o "$tmp/bootstrap.json" -w '%{http_code}' -b "$jar" "$base/api/v1/bootstrap" || true)"
[ "$code" = "200" ] || fail "GET /api/v1/bootstrap returned $code, expected 200: $(head -c 300 "$tmp/bootstrap.json")"
jq -e --arg email "$maya_email" '.user.email == $email and .role == "admin" and ((.csrf_token // "") | length > 0)' \
  "$tmp/bootstrap.json" >/dev/null \
  || fail "bootstrap body is not Maya as admin with a csrf_token"
echo "ok: GET /api/v1/bootstrap 200 ($maya_email, admin, csrf_token present)"
