#!/usr/bin/env bash
# Upgrades a server from a release to this build: the program of the release starts a server and
# people use it, then the program of this build upgrades it, and everything is still there.
# Usage: dev/upgrade-check.sh <wrapt of the release> <its version> <wrapt of this build> <its version>
#   WRAPT_SERVER_HOME  the folder of the server; it must not exist yet
#   WRAPT_IMAGE, WRAPT_WEB_IMAGE  images in a registry that has both versions as tags: an upgrade
#                      downloads them
#   BOOT_CHECK         the boot check of the release (default: the one next to this script)
# It leaves the server running. Fictional data only.
set -euo pipefail

usage="usage: $0 <wrapt of the release> <its version> <wrapt of this build> <its version>"
old_wrapt="${1:?$usage}" old="${2:?$usage}" new_wrapt="${3:?$usage}" new="${4:?$usage}"
: "${WRAPT_SERVER_HOME:?the folder of the server}"
: "${WRAPT_IMAGE:?the server image}" "${WRAPT_WEB_IMAGE:?the image of the web app}"
export WRAPT_SERVER_HOME WRAPT_IMAGE WRAPT_WEB_IMAGE
here="$(cd "$(dirname "$0")" && pwd)"
fail() { echo "FAIL: $*" >&2; exit 1; }
[ ! -e "$WRAPT_SERVER_HOME" ] || fail "$WRAPT_SERVER_HOME exists"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
# What the server says it is.
version() { curl -fsS -H "Cookie: wrapt_session=$(cat "$work/session")" http://localhost:8080/api/v1/version | jq -r .server_version; }

echo "== $old is installed and used"
"$old_wrapt" server up --version "$old" > "$work/up.out" || { cat "$work/up.out"; fail "$old does not start"; }
STACK_HOME="$WRAPT_SERVER_HOME" SESSION_FILE="$work/session" KEPT_FILE="$work/kept" \
  bash "${BOOT_CHECK:-$here/selfhost-boot-check.sh}" "$work/up.out" local
"$here/selfhost-kept-check.sh" "$work/session" "$work/kept"
before="$(version)"

echo "== The upgrade to $new"
"$new_wrapt" server upgrade --version "$new"
after="$(version)"
[ "$after" != "$before" ] || fail "the server still says it is $before"
"$here/selfhost-kept-check.sh" "$work/session" "$work/kept"
# An installation from before the terminal has it after the upgrade, with nothing set up by hand.
"$here/selfhost-terminal-check.sh" "$work/session"
echo "ok: upgraded from $before to $after"
