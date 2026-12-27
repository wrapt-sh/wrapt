#!/usr/bin/env bash
# Start the sccache server before the first compile.
#
# sccache starts its server on the first compile, and the server fails to start when the GitHub
# Actions cache service answers 503 or rate-limits (2026-12-02). That must not fail the
# build: retry briefly, and when it still cannot start, warn and blank RUSTC_WRAPPER for the later
# steps so cargo compiles directly. An empty RUSTC_WRAPPER in $GITHUB_ENV replaces the job-level
# `RUSTC_WRAPPER: sccache`, and cargo treats an empty value as no wrapper.
#
# Writes `enabled=true|false` to $GITHUB_OUTPUT for the statistics step. Always exits 0.
set -u

attempts=3
pause="${SCCACHE_START_PAUSE:-10}"
stop_limit="${SCCACHE_STOP_TIMEOUT:-20}"

for i in $(seq 1 "$attempts"); do
  if timeout 90 sccache --start-server; then
    echo "sccache server started (attempt $i)"
    echo "enabled=true" >> "$GITHUB_OUTPUT"
    exit 0
  fi
  echo "sccache server did not start (attempt $i of $attempts)"
  if [ "$i" -lt "$attempts" ]; then
    # Bounded too: the client waits for the server's answer with no deadline of its own.
    timeout "$stop_limit" sccache --stop-server >/dev/null 2>&1 || true
    sleep "$pause"
  fi
done

echo "::warning::sccache could not start after $attempts attempts; this job compiles without it"
echo "RUSTC_WRAPPER=" >> "$GITHUB_ENV"
echo "enabled=false" >> "$GITHUB_OUTPUT"
exit 0
