# Sourced by the dev scripts (POSIX sh and bash). Compatibility for the renames of the product
# (ADR-0113, ADR-0124, removed in RN2). A variable X has three spellings, WRAPT_X, WORKPLACE_X and
# HARNESS_X (and the same with a double underscore, WRAPT__X). For each variable the newest
# spelling that is set wins (an empty value counts as set); its value is exported under all three
# spellings, so a script that still reads WORKPLACE_X sees a newer WRAPT_X. One deprecation line per
# old name that won goes to stderr, except WORKPLACE names, which stay silent until WR2 flips the
# default of LEGACY_ENV_WARN_WORKPLACE below to 1 (a sweep rule; keep the line as it is). The exported names reach child scripts, which find the newest
# spelling set and warn nothing more.
legacy_env_apply() {
    legacy_env_warn_second=${LEGACY_ENV_WARN_WORKPLACE:-1}
    # Without env and sed (a restricted PATH in a test) there is nothing to do.
    command -v env >/dev/null 2>&1 && command -v sed >/dev/null 2>&1 || return 0
    # The part of every set name after the first underscore of its prefix, for any generation
    # (the prefix literals below are the generations; a rename sweep must keep them).
    legacy_env_rests=$(env | sed -n \
        -e 's/^WRAPT_\([A-Za-z0-9_][A-Za-z0-9_]*\)=.*/\1/p' \
        -e 's/^WORKPLACE_\([A-Za-z0-9_][A-Za-z0-9_]*\)=.*/\1/p' \
        -e 's/^HARNESS_\([A-Za-z0-9_][A-Za-z0-9_]*\)=.*/\1/p')
    legacy_env_seen=
    for legacy_env_rest in $legacy_env_rests; do
        case "
$legacy_env_seen
" in
        *"
$legacy_env_rest
"*) continue ;;
        esac
        legacy_env_seen="$legacy_env_seen
$legacy_env_rest"
        legacy_env_winner=
        for legacy_env_prefix in WRAPT WORKPLACE HARNESS; do
            eval "legacy_env_set=\${${legacy_env_prefix}_$legacy_env_rest+x}"
            if [ -n "$legacy_env_set" ]; then
                legacy_env_winner=$legacy_env_prefix
                break
            fi
        done
        [ -n "$legacy_env_winner" ] || continue
        eval "legacy_env_value=\${${legacy_env_winner}_$legacy_env_rest}"
        if [ "$legacy_env_winner" = HARNESS ]; then
            if [ "$legacy_env_warn_second" = 1 ]; then
                legacy_env_target=WRAPT
            else
                legacy_env_target=WORKPLACE
            fi
            echo "warning: the variable ${legacy_env_winner}_$legacy_env_rest is deprecated, use ${legacy_env_target}_$legacy_env_rest; the old name is removed in WR3" >&2
        elif [ "$legacy_env_winner" = WORKPLACE ] && [ "$legacy_env_warn_second" = 1 ]; then
            echo "warning: the variable ${legacy_env_winner}_$legacy_env_rest is deprecated, use WRAPT_$legacy_env_rest; the old name is removed in WR3" >&2
        fi
        for legacy_env_prefix in WRAPT WORKPLACE HARNESS; do
            eval "${legacy_env_prefix}_$legacy_env_rest=\$legacy_env_value"
            export "${legacy_env_prefix}_$legacy_env_rest"
        done
    done
    unset legacy_env_warn_second legacy_env_target legacy_env_rests legacy_env_seen legacy_env_rest legacy_env_winner legacy_env_prefix legacy_env_set legacy_env_value
}
legacy_env_apply
