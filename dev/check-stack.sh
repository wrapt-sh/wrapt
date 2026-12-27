#!/bin/sh
# Smoke-checks the local stack: Postgres, Mailpit, Garage (S3 put/get).
# Project from COMPOSE_PROJECT_NAME (default: wrapt). Ports and credentials
# come from the environment, falling back to an env file: --env-file <path>,
# else WRAPT_STACK_ENV_FILE, else .env in the repo root.
# Usage: dev/check-stack.sh [--env-file <path>]
set -eu

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=lib/legacy-env.sh
. "${0%/*}/lib/legacy-env.sh"

ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
PROJECT=${COMPOSE_PROJECT_NAME:-harness}
ENV_FILE=${WRAPT_STACK_ENV_FILE:-$ROOT/.env}
while [ $# -gt 0 ]; do
    case $1 in
        --env-file)
            [ $# -ge 2 ] || { echo "FAIL config: --env-file needs a path"; exit 1; }
            ENV_FILE=$2
            shift 2 ;;
        --env-file=*) ENV_FILE=${1#--env-file=}; shift ;;
        *) echo "FAIL config: unknown argument $1 (usage: check-stack.sh [--env-file <path>])"; exit 1 ;;
    esac
done
# Make the path absolute so it survives the cd below.
case $ENV_FILE in /*) ;; *) ENV_FILE=$PWD/$ENV_FILE ;; esac
cd "$ROOT"

# Read one variable from the env file (plain KEY=value lines only; nothing is executed).
env_file_value() {
    [ -f "$ENV_FILE" ] || return 0
    sed -n "s/^$1=//p" "$ENV_FILE" | tail -n 1 | sed -e 's/^"\(.*\)"$/\1/' -e "s/^'\(.*\)'\$/\1/"
}

# need NAME [DEFAULT]: set NAME from env, then the env file, then DEFAULT.
need() {
    eval "cur=\${$1:-}"
    if [ -z "$cur" ]; then cur=$(env_file_value "$1"); fi
    # The pre-rename HARNESS_ spelling in the env file (ADR-0113, removed in RN2).
    if [ -z "$cur" ]; then cur=$(env_file_value "HARNESS_${1#WRAPT_}"); fi
    if [ -z "$cur" ] && [ $# -gt 1 ]; then cur=$2; fi
    if [ -z "$cur" ]; then
        echo "FAIL config: $1 is not set (environment or $ENV_FILE)"
        exit 1
    fi
    eval "$1=\$cur"
    export "${1?}"
}

need WRAPT_PG_USER
need WRAPT_PG_DB
need WRAPT_PG_PASSWORD
need WRAPT_S3_PORT 3900
need WRAPT_S3_ACCESS_KEY
need WRAPT_S3_SECRET_KEY
need WRAPT_S3_BUCKET
# Not used by the checks, but compose's ${VAR:?} guards need them when no env file exists.
need WRAPT_S3_RPC_SECRET
need WRAPT_S3_ADMIN_TOKEN
need WRAPT_MAILPIT_UI_PORT 8025

HINT="hint: the credentials differ from the ones the volume was initialised with; run 'docker compose down -v' to reset the stack, or use the original values"
FAILED=0
fail() { echo "FAIL $1"; FAILED=1; }
# Pass the env file so compose's ${VAR:?} interpolation works without exported variables.
dc() {
    if [ -f "$ENV_FILE" ]; then
        docker compose -p "$PROJECT" --env-file "$ENV_FILE" "$@"
    else
        docker compose -p "$PROJECT" "$@"
    fi
}

# Postgres
if dc exec -T postgres pg_isready -U "$WRAPT_PG_USER" -d "$WRAPT_PG_DB" >/dev/null 2>&1; then
    echo "ok   postgres pg_isready"
else
    fail "postgres pg_isready"
fi
# PID 1 must be the init process (compose `init: true`), never the postmaster: see compose.yaml.
pid1=$(dc exec -T postgres cat /proc/1/comm 2>/dev/null || true)
if [ -n "$pid1" ] && [ "$pid1" != "postgres" ]; then
    echo "ok   postgres runs under an init process ($pid1)"
else
    envarg=""
    [ -f "$ENV_FILE" ] && envarg=" --env-file $(printf '%q' "$ENV_FILE")"
    fail "postgres is PID 1 (got: ${pid1:-nothing}); recreate it: docker compose -p $(printf '%q' "$PROJECT")$envarg --profile core up -d --force-recreate postgres"
fi
# Connect by service name (not localhost, which is trusted) so the password is checked.
# The password travels on stdin, never on a command line; user and db are not secret.
# shellcheck disable=SC2016 # $(cat), $1 and $2 must expand inside the container
if out=$(printf '%s' "$WRAPT_PG_PASSWORD" | dc exec -T postgres sh -c \
        'PGPASSWORD=$(cat) exec psql -h postgres -U "$1" -d "$2" -tA -c "select 1"' \
        sh "$WRAPT_PG_USER" "$WRAPT_PG_DB" 2>&1); then
    if [ "$out" = "1" ]; then echo "ok   postgres select 1"; else fail "postgres select 1 (got: $out)"; fi
else
    fail "postgres select 1: $out"
    case $out in *"authentication failed"*) echo "     $HINT" ;; esac
fi

# Mailpit
code=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$WRAPT_MAILPIT_UI_PORT/readyz" || true)
if [ "$code" = "200" ]; then echo "ok   mailpit readyz"; else fail "mailpit readyz (HTTP $code)"; fi

# Garage: signed PUT then GET (path-style)
key="smoke/$(date +%s).txt"
body="wrapt smoke $key"
url="http://127.0.0.1:$WRAPT_S3_PORT/$WRAPT_S3_BUCKET/$key"
tmp=$(mktemp)
curlcfg=$(mktemp)
trap 'rm -f "$tmp" "$curlcfg"' EXIT
chmod 600 "$curlcfg"
# The key pair goes through a private curl config file, not the command line.
printf 'user = "%s:%s"\n' "$WRAPT_S3_ACCESS_KEY" "$WRAPT_S3_SECRET_KEY" >"$curlcfg"
s3() { curl -s --config "$curlcfg" --aws-sigv4 "aws:amz:garage:s3" "$@"; }
code=$(printf '%s' "$body" | s3 -o /dev/null -w '%{http_code}' -X PUT --data-binary @- "$url" || true)
if [ "$code" = "200" ]; then
    echo "ok   garage put $key"
    code=$(s3 -o "$tmp" -w '%{http_code}' "$url" || true)
    if [ "$code" = "200" ] && [ "$(cat "$tmp")" = "$body" ]; then
        echo "ok   garage get $key"
    else
        fail "garage get $key (HTTP $code)"
        [ "$code" = "403" ] && echo "     $HINT"
    fi
else
    fail "garage put $key (HTTP $code)"
    [ "$code" = "403" ] && echo "     $HINT"
fi

exit "$FAILED"
