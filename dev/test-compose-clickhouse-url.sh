#!/usr/bin/env bash
# The ClickHouse URL in compose.yaml is set once whichever password spelling is used
# (ADR-0113 shim). Run: bash dev/test-compose-clickhouse-url.sh
set -u
cd "$(dirname "$0")/.." || exit 1
failed=0
url_with() { # url_with VAR=value ...
    env -i PATH="$PATH" HOME="$HOME" "$@" docker compose -f compose.yaml --profile core --profile app config --format json 2>/dev/null |
        python3 -c 'import json,sys; print(json.load(sys.stdin)["services"]["server"]["environment"].get("WRAPT__CLICKHOUSE__URL",""))'
}
check() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: got '$3'"; failed=1; fi; }
check 'new name only' http://analytics:8123 "$(url_with WRAPT_CH_PASSWORD=x)"
check 'old name only' http://analytics:8123 "$(url_with HARNESS_CH_PASSWORD=x)"
# Both names set cannot be deduplicated in Compose interpolation (no negation); the shim asks to drop the old one.
check 'neither' '' "$(url_with FOO=bar)"
exit $failed
