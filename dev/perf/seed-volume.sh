#!/usr/bin/env bash
# Volume seeder for performance research: fills a migrated, seeded Harbor database with realistic volume
# (fictional data only). Everything lives in seed-volume.sql (set-based SQL, one transaction).
#
# Usage:
#   dev/perf/seed-volume.sh [container] [scale] [blobs]
#
#   container  Postgres container name           (default: wrapt-perf-research-pg)
#   scale      volume multiplier                 (default: 1; 0.05 = quick smoke run)
#   blobs      1 = also write ~1k opaque 100-500 KB notes.doc_snapshot blobs, NOT valid Yjs (default: 0)
#
# Environment: PGUSER (default wrapt), PGDATABASE (default wrapt), DRY=1 to roll back at the end.
#
# Needs: the schemas migrated and `wrapt-server seed` run (dev users Maya Lind / Tom Becker, notes
# spaces, CRM pipeline). Prefer running it with the server stopped, or right after a first start: the
# seeded outbox events are already published and the known consumers get cursors at the head, so the
# running worker does not replay them (a small pending batch of 2k task events is left on purpose).
#
# Re-running: the script refuses to run twice on the same database (marker user `@perf-ada`); start from
# a fresh migrated database to seed again. It prints the per-table row counts when it finishes.
#
# At scale 1 it creates about 50k tasks, 150k comments, 94k graph links, 5k notes, 200 boards (160k item
# rows), 10k companies, 30k people, 8k deals, 3k meetings (155k transcript segments), 2k threads
# (72k events), 500 loop runs, 48k inbox items for Maya Lind, 102k outbox events with 98k activity and
# audit rows, 122k search documents. Runtime is about 1-2 minutes.
set -euo pipefail

container="${1:-wrapt-perf-research-pg}"
scale="${2:-1}"
blobs="${3:-0}"
dry="${DRY:-0}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

start=$(date +%s)
docker exec -i "$container" psql -U "${PGUSER:-harness}" -d "${PGDATABASE:-harness}" -X -v ON_ERROR_STOP=1 \
  -v scale="$scale" -v dry="$dry" -v blobs="$blobs" < "$here/seed-volume.sql"
echo "seed-volume: finished in $(( $(date +%s) - start )) s"

docker exec -i "$container" psql -U "${PGUSER:-harness}" -d "${PGDATABASE:-harness}" -X -At -F ' ' <<'SQL'
select 'rows', relid::regclass::text, n_live_tup from pg_stat_user_tables
where schemaname in ('tasks','notes','boards','crm','meetings','threads','loops','graph','search','events','audit','shell')
  and n_live_tup > 1000 and relname not like '%default' order by schemaname, relname;
SQL
