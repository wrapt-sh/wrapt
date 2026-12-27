#!/usr/bin/env bash
# The respawned pane runs this wrapper for its whole lifetime. The native launcher may exec;
# this parent waits and records its actual exit code in dev's writable runtime directory.
set -euo pipefail
status_file="$1"
shift
if "$@"; then status=0; else status=$?; fi
printf '%s\n' "$status" >"$status_file.tmp"
mv -f "$status_file.tmp" "$status_file"
exit "$status"
