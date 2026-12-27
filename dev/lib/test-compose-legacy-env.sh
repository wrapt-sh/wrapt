#!/usr/bin/env bash
# The Compose files read three generations of variable names (ADR-0124): WRAPT_*, then WORKPLACE_*,
# then HARNESS_*. Needs the docker CLI (no daemon); `docker compose config` interpolates only.
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
command -v docker >/dev/null 2>&1 || { echo "skip: no docker CLI"; exit 0; }
FAIL=0
cfg() { # cfg FILE VAR=value... -> config output
  local f=$1; shift
  env -i PATH="$PATH" HOME="${HOME:-/tmp}" "$@" docker compose --profile '*' -f "$f" config 2>&1
}
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; FAIL=1; }
base=(WORKPLACE_VERSION=1.2.3)
out=$(cfg compose.selfhost.yaml WRAPT_VERSION=1.2.3 WORKPLACE_PG_PASSWORD=oldpw WORKPLACE__PRIVACY__PEPPER=p WORKPLACE__IDENTITY__PROVIDER_SECRET_KEY=k WORKPLACE__REVENUE__ARCHIVE_KEY=a 2>&1)
grep -q 'POSTGRES_PASSWORD: oldpw' <<<"$out" && ok "selfhost: a Workplace-only .env still sets the database password" || { bad "selfhost: a Workplace-only .env still sets the database password"; echo "$out" | head -5; }
out=$(cfg compose.selfhost.yaml WRAPT_VERSION=1.2.3 WRAPT_PG_PASSWORD=newpw WORKPLACE_PG_PASSWORD=oldpw HARNESS_PG_PASSWORD=oldest WORKPLACE__PRIVACY__PEPPER=p WORKPLACE__IDENTITY__PROVIDER_SECRET_KEY=k WORKPLACE__REVENUE__ARCHIVE_KEY=a 2>&1)
grep -q 'POSTGRES_PASSWORD: newpw' <<<"$out" && ok "selfhost: the Wrapt name wins over Workplace and Harness" || bad "selfhost: the Wrapt name wins over Workplace and Harness"
out=$(cfg compose.yaml WORKPLACE_PG_PASSWORD=oldpw 2>&1)
grep -q 'POSTGRES_PASSWORD: oldpw' <<<"$out" && ok "dev stack: a Workplace-only .env still sets the database password" || { bad "dev stack: a Workplace-only .env still sets the database password"; echo "$out" | head -5; }
out=$(cfg compose.yaml HARNESS_PG_PASSWORD=oldest 2>&1)
grep -q 'POSTGRES_PASSWORD: oldest' <<<"$out" && ok "dev stack: a Harness-only .env still works" || bad "dev stack: a Harness-only .env still works"
out=$(cfg compose.selfhost.yaml WRAPT_VERSION=1.2.3 WRAPT_PG_PASSWORD=pw WRAPT__PRIVACY__PEPPER=p WRAPT__IDENTITY__PROVIDER_SECRET_KEY=k 2>&1)
# The unchanged image sets WORKPLACE_PLUGINS_STORE_DIR=/var/lib/workplace/plugins; the Wrapt name wins and must name the mounted volume.
grep -q 'WRAPT_PLUGINS_STORE_DIR: /var/lib/wrapt/plugins' <<<"$out" && ok "selfhost: the plugin store is the mounted volume" || bad "selfhost: the plugin store is the mounted volume"
out=$(cfg compose.selfhost.yaml WRAPT_VERSION=1.2.3 WRAPT_PG_PASSWORD=newpw WRAPT__PRIVACY__PEPPER=p WRAPT__IDENTITY__PROVIDER_SECRET_KEY=k 2>&1)
# Only the WRAPT_ names set: older Compose versions evaluate a nested default eagerly, so no nested `:?` may exist.
grep -q 'POSTGRES_PASSWORD: newpw' <<<"$out" && ok "selfhost: only the WRAPT_ names set resolves (no nested required value)" || { bad "selfhost: only the WRAPT_ names set resolves (no nested required value)"; echo "$out" | head -3; }
exit $FAIL
