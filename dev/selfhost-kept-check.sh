#!/usr/bin/env bash
# What dev/selfhost-boot-check.sh made is still there: after an upgrade, a restored backup or a restart
# the administrator is signed in as before and finds the loop, the thread and the file.
# Usage: dev/selfhost-kept-check.sh <session-file> <kept-file> [app-url]
#   The two files are the ones the boot check wrote (SESSION_FILE and KEPT_FILE).
set -euo pipefail

usage="usage: $0 <session-file> <kept-file> [app-url]"
session="$(cat "${1:?$usage}")"
{ read -r loop && read -r thread && read -r file && read -r sha; } < "${2:?$usage}"
base="${3:-http://localhost:8080}"

fail() { echo "FAIL: $*" >&2; exit 1; }
get() { curl -fsS -H "Cookie: wrapt_session=$session" "$base$1" "${@:2}"; }

[ "$(get /api/v1/bootstrap | jq -r .role)" = admin ] || fail "the administrator is signed out"
[ "$(get "/api/v1/loops/$loop" | jq -r '.. | .name? // empty' | head -n 1)" = 'Boot check loop' ] || fail "the loop $loop is gone"
get "/api/v1/threads/$thread" | jq -e --arg k "$thread" '[.. | .key? // empty] | index($k)' >/dev/null || fail "the thread $thread is gone"
got="$(get "/api/v1/files/$file/content" -L | openssl dgst -sha256 | sed 's/^.*= *//')"
[ "$got" = "$sha" ] || fail "the file $file has other bytes"
grep -q '<div id=' <<< "$(curl -fsS "$base/")" || fail "the web app is not there"
echo "ok: the administrator, $loop, $thread, the file and the web app are there"
