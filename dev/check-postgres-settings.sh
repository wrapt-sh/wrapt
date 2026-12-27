#!/usr/bin/env bash
# Checks that a Postgres started from compose.yaml's `postgres` service has the tuned settings.
#   dev/check-postgres-settings.sh                 # the running compose postgres (read-only SHOW)
#   dev/check-postgres-settings.sh --throwaway     # starts its own container, checks, removes it
# Throwaway mode reads image and command from compose.yaml, uses a random free port, and never
# touches existing containers or volumes.
set -euo pipefail
cd "$(dirname "$0")/.."

expected=(
  "max_connections=300" "shared_buffers=1GB" "effective_cache_size=3GB" "work_mem=16MB"
  "maintenance_work_mem=256MB" "random_page_cost=1.1" "effective_io_concurrency=200"
  "autovacuum_vacuum_scale_factor=0.05" "max_wal_size=4GB" "track_io_timing=on" "jit=off"
)

check() { # $1 = psql runner command words
  local fail=0 name want got
  for kv in "${expected[@]}"; do
    name=${kv%%=*}; want=${kv#*=}
    got=$("$@" -Atc "show $name" | tr -d '[:space:]')
    if [ "$got" = "$want" ]; then echo "ok   $name = $got"; else echo "FAIL $name = $got (want $want)"; fail=1; fi
  done
  return $fail
}

if [ "${1:-}" = "--throwaway" ]; then
  name="wrapt-pgtune-check-$$"
  trap 'docker rm -f -v "$name" >/dev/null 2>&1 || true' EXIT
  # Image, command and shm_size contain no variables, so render without interpolation.
  cfg=$(docker compose -f compose.yaml --profile core config --no-interpolate --format json)
  image=$(echo "$cfg" | python3 -c 'import json,sys;print(json.load(sys.stdin)["services"]["postgres"]["image"])')
  cmd=()
  while IFS= read -r line; do cmd+=("$line"); done < <(echo "$cfg" | python3 -c 'import json,sys;print("\n".join(json.load(sys.stdin)["services"]["postgres"]["command"]))')
  shm=$(echo "$cfg" | python3 -c 'import json,sys;print(json.load(sys.stdin)["services"]["postgres"].get("shm_size",0))')
  docker run -d --name "$name" --init --shm-size "$shm" -e POSTGRES_PASSWORD=check -e POSTGRES_USER=check -e POSTGRES_DB=check "$image" "${cmd[@]}" >/dev/null
  for _ in $(seq 1 30); do docker exec "$name" pg_isready -h 127.0.0.1 -U check -d check >/dev/null 2>&1 && break; sleep 1; done
  check docker exec "$name" psql -U check -d check
else
  # Credentials come from the container's own environment, so no exports are needed.
  check docker compose --profile core exec -T postgres sh -c 'exec psql -U "$POSTGRES_USER" -d "$POSTGRES_DB" "$@"' sh
fi
