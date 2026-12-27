#!/usr/bin/env bash
# Offline command contracts. Every Docker/Lima/cargo invocation is a fake.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
PASSED=0
fail() { echo "FAIL $*" >&2; exit 1; }
ok() { echo "ok   $*"; PASSED=$((PASSED + 1)); }
contains() { grep -Fq -- "$2" "$1" || fail "$3"; }
run_ok() {
    local description=$1
    shift
    if OUTPUT=$("$@" 2>&1); then ok "$description"; else fail "$description: $OUTPUT"; fi
}
usage_error() {
    local status=0
    OUTPUT=$(console "$@" 2>&1) || status=$?
    [ "$status" = 2 ] && [[ $OUTPUT == *Usage:* ]] || fail "usage error for $*: $status $OUTPUT"
    ok "usage: $*"
}
mkdir -p "$TMP/bin" "$TMP/lima directory"
export FAKE_LOG="$TMP/docker.log" FAKE_CONFIG="$TMP/haproxy.cfg" FAKE_CARGO="$TMP/cargo.log" FAKE_LIMA="$TMP/lima.log"
export FAKE_LIMA_DIR="$TMP/lima directory"
export PATH="$TMP/bin:$PATH" LIMACTL=limactl
unset WRAPT_THREADS_VM_HOST_PORTS WRAPT_THREADS_VM_DOMAIN WRAPT_THREADS_VM_NAME
cat > "$TMP/bin/limactl" <<'FAKE'
#!/bin/bash
set -eu
for arg do printf '<%s>' "$arg"; done >> "$FAKE_LIMA"
printf '\n' >> "$FAKE_LIMA"
case $1 in
    --version) echo 'limactl version 2.2.1' ;;
    list) printf '%s\n' "$FAKE_LIMA_DIR" ;;
    shell)
        case $* in
            *'getent ahostsv4 host.lima.internal') echo '192.168.5.2 STREAM host.lima.internal' ;;
            *) cat >/dev/null ;;
        esac ;;
    *) exit 1 ;;
esac
FAKE
cat > "$TMP/bin/docker" <<'FAKE'
#!/bin/bash
set -eu
line="HOST=<${DOCKER_HOST:-}> CONTEXT=<${DOCKER_CONTEXT:-}> TLS=<${DOCKER_TLS_VERIFY:-}>"
for arg do line="$line<$arg>"; done
printf '%s\n' "$line" >> "$FAKE_LOG"
case $* in
    'container inspect workplace-tunnel --format '* )
        printf '%s\n' harness-plane-out
        if [ "${FAKE_EXISTS:-1}" = 0 ]; then printf '%s\n' harness-net-first; fi ;;
    'container inspect '* ) exit "${FAKE_EXISTS:-1}" ;;
    'network inspect harness-plane-out --format '* ) echo harness-plane0 ;;
    'network inspect '* ) exit "${FAKE_EXISTS:-1}" ;;
    'network ls '* ) printf '%s\n' harness-net-first harness-net-second ;;
    'run '* )
        if [[ $* == *'--name workplace-tunnel '* ]]; then printf '%s\n' "${!#}" > "$FAKE_CONFIG"; fi ;;
esac
FAKE
cat > "$TMP/bin/cargo" <<'FAKE'
#!/bin/bash
set -eu
# Verify that the token is inherited, without ever logging its value.
[ "${WRAPT__GATEWAY__CORE_TOKEN:-}" = hrn_sat_FICTIONAL-console-test ] || exit 1
printf 'CONFIG=<%s> CA=<%s>\n' "${WRAPT_CONFIG_DIR:-}" "${WRAPT__GATEWAY__TUNNEL_CA_DIR:-}" >> "$FAKE_CARGO"
for arg do printf '<%s>' "$arg"; done >> "$FAKE_CARGO"
printf '\n' >> "$FAKE_CARGO"
if [ "${5:-}" = tunnel-ca ]; then
    mkdir -p "${8}"
    printf 'fictional CA\n' > "${8}/ca.pem"
    printf 'fictional key\n' > "${8}/ca.key"
fi
FAKE
chmod +x "$TMP/bin/"*
: > "$FAKE_LOG"
: > "$FAKE_LIMA"
: > "$FAKE_CARGO"
console() { /bin/bash "$ROOT/dev/console-gateway.sh" "$@"; }
for arg in '' bogus; do
    if [ -z "$arg" ]; then usage_error; else usage_error "$arg"; fi
done
for cmd in run relay-up relay-down standin-build; do usage_error "$cmd" extra; done
usage_error tunnel-ca --dir
usage_error tunnel-ca --dir ''
usage_error tunnel-ca --bogus
run_ok 'help is offline' console --help

run_ok 'relay uses VM socket despite inherited Desktop context and TLS' env DOCKER_CONTEXT=desktop-linux DOCKER_HOST=unix:///wrong.sock DOCKER_TLS_VERIFY=1 /bin/bash "$ROOT/dev/console-gateway.sh" relay-up
IMAGE=haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b
contains "$FAKE_LOG" "HOST=<unix://$FAKE_LIMA_DIR/sock/docker.sock> CONTEXT=<> TLS=<>" 'VM Docker isolation'
contains "$FAKE_LOG" '<run><--detach><--name><workplace-tunnel><--restart><unless-stopped><--label><harness.managed=true><--label><harness.kind=plane><--network><name=harness-plane-out,gw-priority=10><--network-alias><tunnel.sb.wrapt.example><--sysctl><net.ipv4.ip_unprivileged_port_start=443><--add-host><host.lima.internal:192.168.5.2><--entrypoint></bin/sh>' 'exact relay run options'
contains "$FAKE_LOG" "<$IMAGE><-ec>" 'pinned relay image'
# shellcheck disable=SC2016 # Literal container-shell program in argv.
contains "$FAKE_LOG" '<printf "%s\n" "$1" > /tmp/haproxy.cfg; exec haproxy -W -db -f /tmp/haproxy.cfg><sh>' 'inline config uses a positional argument, independent of detached stdin'
cat > "$TMP/expected.cfg" <<'CFG'
global
    log stdout format raw local0
defaults
    mode tcp
    timeout connect 10s
    timeout client 1h
    timeout server 1h
frontend tunnel
    bind :443
    default_backend gateway
backend gateway
    server mac host.lima.internal:8091
CFG
cmp -s "$FAKE_CONFIG" "$TMP/expected.cfg" || fail 'relay configuration must be TCP passthrough to Mac port 8091'
contains "$FAKE_LOG" '<network><ls><--filter><label=harness.managed=true><--filter><label=harness.kind=machine><--format><{{.Name}}>' 'existing AG2 thread networks discovered by labels'
for net in harness-net-first harness-net-second; do
    contains "$FAKE_LOG" "<network><connect><--alias><tunnel.sb.wrapt.example><$net><workplace-tunnel>" "relay joins $net with the tunnel alias"
done
if grep -Eq '<(-p|--publish|--publish-all|--privileged|-v|--volume|--mount)>' "$FAKE_LOG"; then fail 'relay published ports, privilege or host mounts'; fi
ok 'exact relay arguments, config, networks and aliases'
: > "$FAKE_LOG"
run_ok 'relay-up reuses an existing relay and only attaches missing networks' env FAKE_EXISTS=0 /bin/bash "$ROOT/dev/console-gateway.sh" relay-up
contains "$FAKE_LOG" '<start><workplace-tunnel>' 'existing relay started'
if grep -Eq '<run>|<network><connect>.*<harness-net-first>' "$FAKE_LOG"; then fail 'existing relay or attachment recreated'; fi
contains "$FAKE_LOG" '<network><connect><--alias><tunnel.sb.wrapt.example><harness-net-second><workplace-tunnel>' 'missing attachment repaired'
: > "$FAKE_LOG"
run_ok 'relay-down removes relay' env FAKE_EXISTS=0 /bin/bash "$ROOT/dev/console-gateway.sh" relay-down
contains "$FAKE_LOG" '<rm><--force><--volumes><workplace-tunnel>' 'relay removed'
run_ok 'relay-down is idempotent when absent' console relay-down
: > "$FAKE_LOG"
run_ok 'plane-up starts same relay' /bin/bash "$ROOT/dev/threads-vm.sh" plane-up
contains "$FAKE_LOG" "<$IMAGE>" 'plane-up relay image'
cmp -s "$FAKE_CONFIG" "$TMP/expected.cfg" || fail 'plane-up relay config differs'
run_ok 'plane-down removes relay before network' env FAKE_EXISTS=0 /bin/bash "$ROOT/dev/threads-vm.sh" plane-down
awk '/<rm><--force><--volumes><workplace-tunnel>/ { relay=NR } /<network><rm><harness-plane-out>/ { net=NR } END {exit !(relay && net > relay)}' "$FAKE_LOG" || fail 'relay must be removed before plane network'
run_ok 'host guard defaults to core and tunnel only' /bin/bash "$ROOT/dev/threads-vm.sh" host-guard
contains "$FAKE_LIMA" '<bash><-s><--><8081,8091>' 'host guard defaults'
if grep -Fq 8090 "$FAKE_LIMA"; then fail 'public gateway listener allowed from VM'; fi

: > "$FAKE_LOG"
run_ok 'stand-in builds on Docker Desktop without pushing' env DOCKER_HOST=unix:///wrong.sock DOCKER_CONTEXT=wrong DOCKER_TLS_VERIFY=1 /bin/bash "$ROOT/dev/console-gateway.sh" standin-build
contains "$FAKE_LOG" "HOST=<> CONTEXT=<> TLS=<><--context><default><build><--file><$ROOT/dev/console/standin.Dockerfile><--tag><wrapt-console-standin:dev><$ROOT>" 'stand-in build command'
if grep -Fq '<push>' "$FAKE_LOG"; then fail 'stand-in image pushed'; fi
export WRAPT__GATEWAY__CORE_TOKEN=hrn_sat_FICTIONAL-console-test
export WRAPT__GATEWAY__TUNNEL_CA_DIR="$TMP/default CA"
run_ok 'run uses gateway development config and CA from environment' console run
contains "$FAKE_CARGO" "CONFIG=<$ROOT/crates/sandbox/gateway/config> CA=<$TMP/default CA>" 'run configuration'
contains "$FAKE_CARGO" '<run><-p><wrapt-gateway>' 'gateway cargo run'
run_ok 'tunnel-ca uses explicit directory' console tunnel-ca --dir "$TMP/explicit CA"
contains "$FAKE_CARGO" "<run><-p><wrapt-gateway><--><tunnel-ca><init><--dir><$TMP/explicit CA>" 'CA init command'
: > "$FAKE_CARGO"
run_ok 'tunnel-ca does not replace existing CA' console tunnel-ca --dir "$TMP/explicit CA"
[ ! -s "$FAKE_CARGO" ] || fail 'existing CA regenerated'
run_ok 'tunnel-ca defaults to environment directory' console tunnel-ca
contains "$FAKE_CARGO" "<--dir><$TMP/default CA>" 'CA default directory'
unset WRAPT__GATEWAY__TUNNEL_CA_DIR
run_ok 'run defaults CA beneath user config' console run
contains "$FAKE_CARGO" "CA=<$HOME/.config/workplace/tunnel-ca>" 'user config CA default'
if grep -Fq "$WRAPT__GATEWAY__CORE_TOKEN" "$FAKE_CARGO" "$FAKE_LOG" "$FAKE_LIMA" || [[ $OUTPUT == *"$WRAPT__GATEWAY__CORE_TOKEN"* ]]; then fail 'core token exposed'; fi
printf 'Passed %s offline checks.\n' "$PASSED"
