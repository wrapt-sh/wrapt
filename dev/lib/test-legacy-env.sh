#!/usr/bin/env bash
# Tests dev/lib/legacy-env.sh. Run: bash dev/lib/test-legacy-env.sh
set -u
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
LIB=$HERE/legacy-env.sh
failed=0
check() { # check NAME CONDITION-RESULT
    if [ "$2" = 0 ]; then echo "ok $1"; else echo "FAIL $1"; failed=1; fi
}
run() { env -i PATH="$PATH" LEGACY_ENV_WARN_WORKPLACE=0 "$@" bash -c ". '$LIB'"'; printf "A=%s;B=%s;C=%s" "${WORKPLACE_A-unset}" "${WORKPLACE__B-unset}" "${WORKPLACE_C-unset}"' 2>"$ERR"; }
# Prints the value of every spelling of A: wrapt, wrapt, harness.
run3() { env -i PATH="$PATH" LEGACY_ENV_WARN_WORKPLACE=0 "$@" bash -c ". '$LIB'"'; printf "%s|%s|%s" "${WRAPT_A-unset}" "${WORKPLACE_A-unset}" "${HARNESS_A-unset}"' 2>"$ERR"; }
ERR=$(mktemp)
trap 'rm -f "$ERR"' EXIT

out=$(run HARNESS_A=old HARNESS__B=oldb)
[ "$out" = "A=old;B=oldb;C=unset" ]; check 'old names are exported under the new names' $?

out=$(run HARNESS_A=old WORKPLACE_A=new)
[ "$out" = "A=new;B=unset;C=unset" ]; check 'the new name wins' $?

out=$(run WORKPLACE_A=)
[ "$out" = "A=;B=unset;C=unset" ]; check 'an empty new name is kept' $?

run HARNESS_A=old HARNESS__B=oldb >/dev/null
[ "$(grep -c deprecated "$ERR")" = 2 ] && grep -q 'HARNESS_A is deprecated, use ' "$ERR" && grep -q 'removed in WR3' "$ERR"
check 'one warning per name' $?

run HARNESS_A=old WRAPT_A=new >/dev/null
[ ! -s "$ERR" ]; check 'no warning when the new name is set' $?

out=$(run HARNESS_C='a b$c "q"')
[ "$out" = 'A=unset;B=unset;C=a b$c "q"' ]; check 'values with spaces and quotes survive' $?

# Child scripts see the new names and warn nothing more.
env -i PATH="$PATH" HARNESS_A=old bash -c ". '$LIB'; bash -c \". '$LIB'\"" 2>"$ERR" >/dev/null
[ "$(grep -c deprecated "$ERR")" = 1 ]; check 'a child script does not warn again' $?

# POSIX sh works too.
out=$(env -i PATH="$PATH" HARNESS_A=old /bin/sh -c ". '$LIB'; printf %s \"\$WORKPLACE_A\"" 2>/dev/null)
[ "$out" = old ]; check 'works in /bin/sh' $?

# Three generations: Wrapt over Wrapt over Harness, exported under all three spellings.
out=$(run3 HARNESS_A=h WORKPLACE_A=k WRAPT_A=w)
[ "$out" = "w|w|w" ]; check 'Wrapt wins over Wrapt and Harness' $?

out=$(run3 HARNESS_A=h WORKPLACE_A=k)
[ "$out" = "k|k|k" ]; check 'Wrapt wins over Harness' $?

out=$(run3 HARNESS_A=h)
[ "$out" = "h|h|h" ]; check 'Harness alone is exported under all three names' $?

out=$(run3 WRAPT_A=w)
[ "$out" = "w|w|w" ]; check 'Wrapt alone is exported under all three names' $?

out=$(run3 HARNESS_A=h WRAPT_A=)
[ "$out" = "||" ]; check 'an empty Wrapt value is kept over older ones' $?

out=$(run3 HARNESS_A=h WORKPLACE_A= )
[ "$out" = "||" ]; check 'an empty Wrapt value is kept over Harness' $?

run3 HARNESS_A=h WORKPLACE_A=k >/dev/null
[ ! -s "$ERR" ]
check 'with Wrapt and Harness set, Wrapt wins silently and Harness stays silent' $?

run3 HARNESS_A=h >/dev/null
[ "$(grep -c deprecated "$ERR")" = 1 ] && grep -q 'HARNESS_A is deprecated, use ' "$ERR"
check 'a lone Harness name warns once' $?

run3 WORKPLACE_A=k WORKPLACE__B=kb >/dev/null
[ ! -s "$ERR" ]; check 'Wrapt names alone are read silently' $?

# The switch WR2 flips: with it on, a winning Wrapt name warns and names the Wrapt spelling.
run3 LEGACY_ENV_WARN_WORKPLACE=1 WORKPLACE_A=k >/dev/null
[ "$(grep -c deprecated "$ERR")" = 1 ] && grep -q 'WORKPLACE_A is deprecated, use WRAPT_A' "$ERR"
check 'with the switch on, Wrapt warns and names the Wrapt spelling' $?

run3 HARNESS_A=h WORKPLACE_A=k WRAPT_A=w >/dev/null
[ ! -s "$ERR" ]; check 'no warning when the Wrapt name wins' $?

out=$(run HARNESS__B=h WRAPT__B=w)
[ "$out" = "A=unset;B=w;C=unset" ]; check 'double underscores follow the same priority' $?

# Child scripts see every spelling set to the winner and warn nothing more.
out=$(env -i PATH="$PATH" HARNESS_A=h bash -c ". '$LIB'; bash -c \". '$LIB'; printf %s \\\"\\\$HARNESS_A|\\\$WRAPT_A\\\"\"" 2>"$ERR")
[ "$out" = "h|h" ] && [ "$(grep -c deprecated "$ERR")" = 1 ]; check 'a child script sees the winner and stays silent' $?

# POSIX sh with three generations.
out=$(env -i PATH="$PATH" HARNESS_A=h WORKPLACE_A=k /bin/sh -c ". '$LIB'; printf %s \"\$WRAPT_A|\$HARNESS_A\"" 2>/dev/null)
[ "$out" = "k|k" ]; check 'three generations work in /bin/sh' $?

exit $failed
