#!/usr/bin/env bash
# Smoke test for the wrapt-dbt image (plan DT7b D6, ADR-0073). No ClickHouse is needed.
# Usage: smoke.sh [image-tag]   (default: wrapt-dbt:<12-char sha of HEAD>)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
IMAGE="${1:-wrapt-dbt:$(git -C "$HERE" rev-parse --short=12 HEAD)}"
# The profile file defines harness_revenue; the project is renamed to match in a later commit.
PROFILE="${WRAPT_DBT_SMOKE_PROFILE:-harness_revenue}"
failures=0

pass() { echo "ok $1"; }
fail() { echo "FAIL $1"; failures=$((failures + 1)); }
run() { docker run --rm "$@"; }

check() { # check <case> <command...> : ok when the command succeeds
  local name="$1"; shift
  if "$@" >/dev/null 2>&1; then pass "$name"; else fail "$name"; fi
}

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
  echo "FAIL image-exists ($IMAGE not found)"; exit 1
fi

# Offline: `dbt --version` looks up the latest release over the network, so read the installed versions.
version="$(run --entrypoint python "$IMAGE" -c 'import importlib.metadata as m; print("core", m.version("dbt-core")); print("clickhouse", m.version("dbt-clickhouse"))' 2>&1 || true)"
if printf '%s\n' "$version" | grep -Eq '^core 1\.12\.6$' \
  && printf '%s\n' "$version" | grep -Eq '^clickhouse 1\.10\.3$'; then pass versions
else fail versions; printf '%s\n' "$version" | sed 's/^/  /'; fi

uid="$(run --entrypoint id "$IMAGE" -u 2>&1 || echo 0)"
if [ "$uid" != 0 ]; then pass non-root-user; else fail non-root-user; fi

listing="$(run --entrypoint ls "$IMAGE" -A /opt/wrapt-dbt/project 2>&1 || true)"
ok=1
for want in dbt_project.yml models macros tests; do printf '%s\n' "$listing" | grep -qx "$want" || ok=0; done
for bad in synthetic src Cargo.toml target logs; do printf '%s\n' "$listing" | grep -qx "$bad" && ok=0; done
if [ "$ok" = 1 ]; then pass project-layout; else fail project-layout; printf '%s\n' "$listing" | sed 's/^/  /'; fi

stray="$(run --entrypoint find "$IMAGE" /opt/wrapt-dbt \( -name '.env*' -o -name 'profiles.yml' \) -print 2>&1 || true)"
if [ "$stray" = "/opt/wrapt-dbt/profiles/profiles.yml" ]; then pass no-env-one-profile
else fail no-env-one-profile; printf '%s\n' "$stray" | sed 's/^/  /'; fi

if run -e DBT_BUILD_SCHEMA=revenue_b0 "$IMAGE" parse --profile "$PROFILE" >/dev/null 2>&1; then pass parse-offline
else fail parse-offline; fi

rc=0
out="$(run "$IMAGE" debug --profile "$PROFILE" 2>&1)" || rc=$?
if [ "$rc" != 0 ] && printf '%s\n' "$out" | grep -q 'DBT_BUILD_SCHEMA'; then pass debug-needs-schema
else fail debug-needs-schema; fi

[ "$failures" = 0 ] || { echo "$failures failure(s)"; exit 1; }
echo "all passed"
