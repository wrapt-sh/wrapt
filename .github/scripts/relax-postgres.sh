#!/usr/bin/env bash
# Turns crash safety off in a job's Postgres service, as ADR-0010 decided for CI: the databases are
# thrown away with the job. A `services:` container takes no command line, so the settings are
# changed in the running server; all three apply on a reload.
#
# Almost every Rust test copies the template database, and with fsync on each copy flushes its
# thousands of files: 679 ms a copy against 123 to 360 ms without (runner measurement, 2026-12-26).
#
# Usage: relax-postgres.sh <container id>
set -euo pipefail

psql() { docker exec "$container" psql -U harness -d postgres -At -v ON_ERROR_STOP=1 "$@"; }

container="${1:?the id of the Postgres container}"
settings=(fsync synchronous_commit full_page_writes)
for name in "${settings[@]}"; do
  psql -q -c "ALTER SYSTEM SET $name = off"
done
psql -q -c "SELECT pg_reload_conf()" > /dev/null
for _ in $(seq 1 20); do
  on="$(psql -c "SELECT count(*) FROM pg_settings WHERE setting <> 'off' AND name IN ('fsync', 'synchronous_commit', 'full_page_writes')")"
  if [ "$on" = 0 ]; then
    echo "Postgres runs without crash safety: ${settings[*]} are off"
    exit 0
  fi
  sleep 0.5
done
echo "::error::Postgres did not take the settings"
exit 1
