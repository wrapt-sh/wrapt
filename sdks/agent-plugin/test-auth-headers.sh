#!/bin/sh
# Tests auth-headers. Run: sh sdks/agent-plugin/bin/test-auth-headers.sh
here=$(cd "$(dirname "$0")" && pwd)
failed=0
check() { if [ "$2" = "$3" ]; then echo "ok $1"; else echo "FAIL $1: got $3"; failed=1; fi; }

out=$(env -i PATH="$PATH" WRAPT_TOKEN=abc123 sh "$here/bin/auth-headers")
check 'the new variable gives the bearer header' '{"Authorization":"Bearer abc123"}' "$out"

out=$(env -i PATH="$PATH" HARNESS_TOKEN=oldtoken sh "$here/bin/auth-headers" 2>/dev/null)
check 'the legacy HARNESS_TOKEN still works (ADR-0113, removed in RN2)' '{"Authorization":"Bearer oldtoken"}' "$out"

out=$(env -i PATH="$PATH" HARNESS_TOKEN=oldtoken WRAPT_TOKEN=newtoken sh "$here/bin/auth-headers" 2>/dev/null)
check 'the new variable wins' '{"Authorization":"Bearer newtoken"}' "$out"

out=$(env -i PATH="$PATH" sh "$here/bin/auth-headers")
check 'no token gives no header' '{}' "$out"
exit $failed
