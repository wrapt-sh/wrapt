#!/usr/bin/env bash
# Offline checks: no Docker daemon, Lima instance, network or host configuration needed.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
TEMPLATE=$ROOT/dev/threads-vm/harness-threads.yaml
WRAPPER=$ROOT/dev/threads-vm.sh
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
run_bad() {
    local description=$1 expected=$2
    shift 2
    if OUTPUT=$("$@" 2>&1); then fail "$description: unexpectedly succeeded"; fi
    [[ $OUTPUT == *"$expected"* ]] || fail "$description: expected '$expected', got '$OUTPUT'"
    ok "$description"
}

for file in "$TEMPLATE" "$WRAPPER" "$ROOT/dev/threads-vm/provision-docker.sh" "$ROOT/dev/threads-vm/check-isolation.sh"; do
    [ -f "$file" ] || fail "missing $file"
done
contains "$TEMPLATE" 'mounts: []' 'no host mounts'
if grep -Eq '^[[:space:]]*base:' "$TEMPLATE"; then fail 'template must not inherit a base'; fi
contains "$TEMPLATE" 'https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-arm64.img' 'pinned Ubuntu URL'
contains "$TEMPLATE" 'sha256:50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e' 'pinned Ubuntu digest'
contains "$TEMPLATE" 'enabled: false' 'Rosetta disabled'
awk '
    /^    rosetta:$/ { rosetta=1; next }
    rosetta && /^[[:space:]]*#/ { next }
    rosetta { exit !($0 ~ /^      enabled: false$/) }
' "$TEMPLATE" || fail 'Rosetta must be disabled'
contains "$TEMPLATE" 'loadDotSSHPubKeys: false' 'host SSH keys disabled'
contains "$TEMPLATE" 'forwardAgent: false' 'SSH agent forwarding disabled'
contains "$TEMPLATE" 'forwardX11: false' 'X11 forwarding disabled'
contains "$TEMPLATE" 'harness.threads-vm=true' 'Docker daemon identity label'
contains "$TEMPLATE" "V='5:29." 'pinned Docker version' # docker-versions.test.mjs says which
contains "$TEMPLATE" "grep -q '^fpr:::::::::9DC858229FC7DD38854AE2D88D81803C0EBFCD88:'" 'Docker apt key fingerprint check'
ok 'template image, mount, SSH, Rosetta, daemon and apt trust settings'

# Check ordering even when no YAML parser is installed.
awk '
    /^- guestSocket:/ { sockets++ }
    /^  hostSocket:/ { hosts++ }
    /^- guestIP:/ { addresses++ }
    /^- guestSocket: "\/var\/run\/docker.sock"$/ { socket=NR }
    /^  hostSocket: "\{\{.Dir\}\}\/sock\/docker.sock"$/ { host=NR }
    /^- guestIP: "127.0.0.1"$/ { loopback=NR }
    /^- guestIP: "0.0.0.0"$/ { wildcard=NR }
    /^  guestIPMustBeZero: false$/ { nonzero=NR }
    /^  guestPortRange: \[1, 65535\]$/ { ranges++ }
    /^  proto: any$/ { protocols++ }
    /^  ignore: true$/ { ignores++ }
    END { exit !(socket && host > socket && loopback > host && wildcard > loopback && nonzero > wildcard && sockets == 1 && hosts == 1 && addresses == 2 && ranges == 2 && protocols == 2 && ignores == 2) }
' "$TEMPLATE" || fail 'socket forward must precede both ignore-all rules'
ok 'Docker socket is the only forward, before both ignore-all port rules'

if command -v python3 >/dev/null 2>&1 && python3 -c 'import yaml' >/dev/null 2>&1; then
    python3 - "$TEMPLATE" <<'PY'
import sys
import yaml
with open(sys.argv[1], encoding="utf-8") as source:
    config = yaml.safe_load(source)
assert config["minimumLimaVersion"] == "2.2.0"
assert config["vmType"] == "vz" and config["arch"] == "aarch64"
assert config["mounts"] == [] and "base" not in config
assert config["containerd"] == {"system": False, "user": False}
assert config["vmOpts"]["vz"]["rosetta"]["enabled"] is False
assert config["ssh"] == {"loadDotSSHPubKeys": False, "forwardAgent": False, "forwardX11": False}
assert config["images"] == [{
    "location": "https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-arm64.img",
    "arch": "aarch64",
    "digest": "sha256:50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e",
}]
assert config["portForwards"] == [
    {"guestSocket": "/var/run/docker.sock", "hostSocket": "{{.Dir}}/sock/docker.sock"},
    {"guestIP": "127.0.0.1", "guestPortRange": [1, 65535], "proto": "any", "ignore": True},
    {"guestIP": "0.0.0.0", "guestIPMustBeZero": False, "guestPortRange": [1, 65535], "proto": "any", "ignore": True},
]
PY
    ok 'YAML parsed and isolation settings checked with Python/PyYAML'
elif command -v ruby >/dev/null 2>&1 && ruby -e 'require "yaml"' >/dev/null 2>&1; then
    ruby -ryaml -e 'abort "expected YAML mapping" unless YAML.load_file(ARGV[0]).is_a?(Hash)' "$TEMPLATE"
    ok 'YAML parsed with Ruby'
elif command -v yq >/dev/null 2>&1; then
    yq '.' "$TEMPLATE" >/dev/null
    ok 'YAML parsed with yq'
else
    echo 'skip YAML parsing (install Python/PyYAML, Ruby or yq); text checks still run'
fi

awk '
    /^- mode: system$/ { in_system=1; next }
    in_system && /^  script: \|$/ { script=1; next }
    script && /^    / { sub(/^    /, ""); print; next }
    script { exit }
' "$TEMPLATE" > "$TMP/provision-docker.sh"
cmp -s "$TMP/provision-docker.sh" "$ROOT/dev/threads-vm/provision-docker.sh" || fail 'inline provisioning differs from provision-docker.sh'
ok 'inline provisioning exactly matches the standalone script'

mkdir -p "$TMP/bin" "$TMP/missing" "$TMP/lima directory"
cat > "$TMP/bin/limactl" <<'FAKE'
#!/bin/bash
set -euo pipefail
for arg do printf '<%s>' "$arg"; done >> "$FAKE_LIMA_LOG"
printf '\n' >> "$FAKE_LIMA_LOG"
case $1 in
    --version) printf 'limactl version %s\n' "${FAKE_LIMA_VERSION:-2.2.1}" ;;
    list)
        case $* in
            *'{{.Dir}}'*) printf '%s\n' "$FAKE_LIMA_DIR" ;;
            *'{{json .Config.Mounts}}'*) printf '%s\n' "${FAKE_LIMA_MOUNTS:-[]}" ;;
            *'{{.Name}}'*) if [ "${FAKE_LIMA_EXISTS:-0}" = 1 ]; then printf '%s\n' "$WRAPT_THREADS_VM_NAME"; fi ;;
            *) echo 'harness-threads Running' ;;
        esac ;;
    shell)
        case $* in
            *'getent ahostsv4 host.lima.internal')
                [ "${FAKE_LIMA_DNS_FAIL:-0}" = 0 ] || exit 1
                printf '%s STREAM host.lima.internal\n' "${FAKE_LIMA_HOST_IP:-192.168.5.2}" ;;
            *) cat > "$FAKE_LIMA_STDIN" ;;
        esac ;;
    create|start|stop|delete) ;;
    *) echo "unexpected fake limactl command: $*" >&2; exit 1 ;;
esac
FAKE
cat > "$TMP/bin/perl" <<'FAKE'
#!/bin/bash
set -eu
printf '%s\n' "$$" > "$FAKE_LISTENER_PID"
printf '49123\n'
exec /bin/sleep 30
FAKE
chmod +x "$TMP/bin/perl"
export FAKE_LISTENER_PID="$TMP/listener.pid"
# Avoid executable-validation delays on newly written scripts on macOS: this
# listener must report before check's 30-second deadline. exec preserves $! so
# the wrapper's trap still kills exactly the listener whose PID we record.
export FAKE_PERL="$TMP/bin/perl"
perl() { exec /bin/bash "$FAKE_PERL" "$@"; }
export -f perl
chmod +x "$TMP/bin/limactl"
export PATH="$TMP/bin:$PATH" LIMACTL=limactl
export FAKE_LIMA_LOG="$TMP/lima.log" FAKE_LIMA_STDIN="$TMP/guest.sh" FAKE_LIMA_DIR="$TMP/lima directory"
export FAKE_LIMA_VERSION=2.2.1 FAKE_LIMA_EXISTS=0 FAKE_LIMA_MOUNTS='[]'
unset WRAPT_THREADS_VM_HOST_PORTS
export WRAPT_THREADS_VM_NAME=harness-threads WRAPT_THREADS_VM_CPUS=4 WRAPT_THREADS_VM_MEMORY=8 WRAPT_THREADS_VM_DISK=60
unset DOCKER_HOST DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
: > "$FAKE_LIMA_LOG"
vm() { /bin/bash "$WRAPPER" "$@"; }

run_bad 'unknown command refuses with usage' 'Usage:' vm unknown-command
run_bad 'missing limactl gives install hint' 'brew install lima' env PATH="$TMP/missing" LIMACTL=limactl /bin/bash "$WRAPPER" status
for version in 2.1.0 3.0.0; do
    run_bad "Lima $version refused" '2.2.0' env FAKE_LIMA_VERSION="$version" /bin/bash "$WRAPPER" status
done
run_ok 'Lima 2.2.1 accepted' vm status
run_ok 'LIMACTL path override accepted' env LIMACTL="$TMP/bin/limactl" /bin/bash "$WRAPPER" status

: > "$FAKE_LIMA_LOG"
run_ok 'host-guard defaults to ports 8081,8091' vm host-guard
contains "$FAKE_LIMA_LOG" '<shell><harness-threads><--><sudo><bash><-s><--><8081,8091>' 'default host-guard ports'
cmp -s "$FAKE_LIMA_STDIN" "$ROOT/dev/threads-vm/host-guard.sh" || fail 'host guard must travel on stdin'
run_ok 'host-guard explicit ports' vm host-guard --ports 8081,9000
contains "$FAKE_LIMA_LOG" '<bash><-s><--><8081,9000>' 'explicit host-guard ports'
run_ok 'host-guard environment ports' env WRAPT_THREADS_VM_HOST_PORTS=9000 /bin/bash "$WRAPPER" host-guard
contains "$FAKE_LIMA_LOG" '<bash><-s><--><9000>' 'environment host-guard ports'
run_ok 'host-guard explicit empty ports' vm host-guard --ports ''
contains "$FAKE_LIMA_LOG" '<bash><-s><--><>' 'empty host-guard ports'
run_ok 'host-guard environment empty ports' env WRAPT_THREADS_VM_HOST_PORTS= /bin/bash "$WRAPPER" host-guard
for ports in 0 70000 abc '8081,' ',' 65536 1,0 '-1' '1;echo injected'; do
    : > "$FAKE_LIMA_LOG"
    run_bad "host-guard rejects $ports" 'ports' vm host-guard --ports "$ports"
    if grep -Fq '<shell>' "$FAKE_LIMA_LOG"; then fail 'invalid ports reached the guest'; fi
done
run_bad 'host-guard missing ports argument' 'Usage:' vm host-guard --ports

: > "$FAKE_LIMA_LOG"
run_ok 'create accepts explicit sizing'  vm create --cpus 6 --memory 14 --disk 100
contains "$FAKE_LIMA_LOG" "<create><--name=harness-threads><--cpus=6><--memory=14><--disk=100><$TEMPLATE>" 'explicit create arguments'
contains "$FAKE_LIMA_LOG" '<start><harness-threads>' 'create starts the instance'
contains "$FAKE_LIMA_LOG" '<list><harness-threads><--format><{{json .Config.Mounts}}>' 'create checks configured mounts'
contains "$FAKE_LIMA_LOG" '<shell><harness-threads><--><sudo><bash><-s>' 'create checks guest isolation'
cmp -s "$FAKE_LIMA_STDIN" "$ROOT/dev/threads-vm/check-isolation.sh" || fail 'guest check must travel on stdin'
awk '
    /<start><harness-threads>/ { start=NR }
    /<bash><-s><--><8081,8091>$/ { guard=NR }
    /<bash><-s><--><49123><8081,8091>$/ { check=NR }
    END { exit !(start && guard > start && check > guard) }
' "$FAKE_LIMA_LOG" || fail 'create must apply host guard between start and check'
if kill -0 "$(cat "$FAKE_LISTENER_PID")" 2>/dev/null; then fail 'check leaked its listener process'; fi
ok 'create starts, applies host guard, then checks; listener is cleaned up'

: > "$FAKE_LIMA_LOG"
run_ok 'create default sizing' env -u WRAPT_THREADS_VM_NAME -u WRAPT_THREADS_VM_CPUS -u WRAPT_THREADS_VM_MEMORY -u WRAPT_THREADS_VM_DISK /bin/bash "$WRAPPER" create
contains "$FAKE_LIMA_LOG" "<create><--name=harness-threads><--cpus=4><--memory=8><--disk=60><$TEMPLATE>" 'default create arguments'
run_ok 'create honours environment sizing and name' env WRAPT_THREADS_VM_NAME=threads-test WRAPT_THREADS_VM_CPUS=2 WRAPT_THREADS_VM_MEMORY=5 WRAPT_THREADS_VM_DISK=40 /bin/bash "$WRAPPER" create
contains "$FAKE_LIMA_LOG" "<create><--name=threads-test><--cpus=2><--memory=5><--disk=40><$TEMPLATE>" 'environment create arguments'
contains "$FAKE_LIMA_LOG" '<start><threads-test>' 'custom name on start'
run_ok 'explicit sizing overrides environment' env WRAPT_THREADS_VM_CPUS=2 /bin/bash "$WRAPPER" create --cpus 6
contains "$FAKE_LIMA_LOG" "<create><--name=harness-threads><--cpus=6><--memory=8><--disk=60><$TEMPLATE>" 'flag overrides environment'
run_bad 'existing instance is refused' 'already exists' env FAKE_LIMA_EXISTS=1 /bin/bash "$WRAPPER" create
for value in 0 -1 1.5 nope; do
    run_bad "invalid CPU value $value refused" 'positive integer' vm create --cpus "$value"
done
run_bad 'missing sizing argument has usage' 'Usage:' vm create --memory

run_ok 'docker-host resolves Lima directory' vm docker-host
[ "$OUTPUT" = "unix://$FAKE_LIMA_DIR/sock/docker.sock" ] || fail "unexpected Docker host: $OUTPUT"
contains "$FAKE_LIMA_LOG" '<list><harness-threads><--format><{{.Dir}}>' 'Docker host uses limactl .Dir'
run_ok 'docker-env emits a usable export' vm docker-env
EVAL_HOST=$(/bin/bash -c "$OUTPUT; printf '%s' \"\$DOCKER_HOST\"")
[ "$EVAL_HOST" = "unix://$FAKE_LIMA_DIR/sock/docker.sock" ] || fail 'docker-env must quote spaces'
for command in start stop; do
    run_ok "$command routes to Lima" vm "$command"
    contains "$FAKE_LIMA_LOG" "<$command><harness-threads>" "$command arguments"
done
run_bad 'delete without confirmation refused' 'cancelled' vm delete < /dev/null
run_ok 'delete --yes accepted' vm delete --yes
contains "$FAKE_LIMA_LOG" '<delete><--force><harness-threads>' 'confirmed delete arguments'
run_ok 'check accepts null mount configuration' env FAKE_LIMA_MOUNTS=null /bin/bash "$WRAPPER" check
run_bad 'check refuses configured host mounts' 'mounts' env FAKE_LIMA_MOUNTS='[{"mountPoint":"/host"}]' /bin/bash "$WRAPPER" check

# Docker is a recorder as well; it never connects to a daemon.
cat > "$TMP/bin/docker" <<'FAKE'
#!/bin/bash
set -euo pipefail
# save and load run concurrently; append each invocation in one write.
line="HOST=<${DOCKER_HOST:-}> CONTEXT=<${DOCKER_CONTEXT:-}>"
for arg do line="$line<$arg>"; done
printf '%s\n' "$line" >> "$FAKE_DOCKER_LOG"
case $* in
    'container inspect wrapt-egress --format {{.State.Running}}' )
        [ "${FAKE_DOCKER_EXISTS:-1}" = 0 ] || exit 1
        printf '%s\n' "${FAKE_EGRESS_RUNNING:-true}" ;;
    'container inspect wrapt-egress --format {{range '* )
        [ "${FAKE_DOCKER_EXISTS:-1}" = 0 ] || exit 1
        printf '%s\n' "${FAKE_EGRESS_NETWORKS-harness-plane-out}" ;;
    'container inspect workplace-tunnel --format '* ) printf '%s\n' harness-plane-out ;;
    'network ls '* ) ;;
    'network inspect '*)
        [ "${FAKE_DOCKER_EXISTS:-1}" = 0 ] || exit 1
        printf '%s\n' "${FAKE_DOCKER_BRIDGE-harness-plane0}" ;;
    'container inspect '*|'volume inspect '*) exit "${FAKE_DOCKER_EXISTS:-1}" ;;
    '--context default image inspect '*) printf '%s\n' "${FAKE_DOCKER_SIZE:-1234}" ;;
    '--context default save '*) printf 'fake image archive' ;;
    load) cat > "$FAKE_DOCKER_ARCHIVE" ;;
    'run '* )
        if [[ $* == *'--name wrapt-egress '* ]]; then
            [ "${WRAPT__EGRESS__SERVICE_TOKEN:-}" = "${WRAPT_EGRESS_SERVICE_TOKEN:-missing}" ] || exit 1
            [ -n "${WRAPT__EGRESS__SERVICE_TOKEN:-}" ] || exit 1
        fi ;;
    *) ;;
esac
FAKE
chmod +x "$TMP/bin/docker"
export FAKE_DOCKER_LOG="$TMP/docker.log" FAKE_DOCKER_ARCHIVE="$TMP/archive"
: > "$FAKE_DOCKER_LOG"
run_ok 'plane-up targets VM despite inherited Docker context' env DOCKER_CONTEXT=desktop-linux DOCKER_HOST=unix:///wrong.sock /bin/bash "$WRAPPER" plane-up
contains "$FAKE_DOCKER_LOG" "HOST=<unix://$FAKE_LIMA_DIR/sock/docker.sock> CONTEXT=<>" 'plane operations use VM Docker'
contains "$FAKE_DOCKER_LOG" '<network><create><--driver><bridge><--opt><com.docker.network.bridge.name=harness-plane0><--label><harness.managed=true><--label><harness.kind=plane><harness-plane-out>' 'plane network labels and driver'
contains "$FAKE_DOCKER_LOG" '<--env><REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io>' 'mirror upstream'
contains "$FAKE_DOCKER_LOG" '<--volume><workplace-mirror-data:/var/lib/registry>' 'mirror persistence'
contains "$FAKE_DOCKER_LOG" '<--network><name=harness-plane-out,gw-priority=10>' 'mirror outbound network'
contains "$FAKE_DOCKER_LOG" '<--restart><unless-stopped>' 'mirror restart policy'
contains "$FAKE_DOCKER_LOG" '<--name><workplace-mirror>' 'mirror container name'
contains "$FAKE_DOCKER_LOG" '<--name><workplace-tunnel>' 'plane-up starts tunnel relay'
contains "$FAKE_DOCKER_LOG" '<haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b>' 'pinned tunnel relay image'
grep -Eq '<registry:3@sha256:[0-9a-f]{64}>' "$FAKE_DOCKER_LOG" || fail 'mirror digest must be pinned'
if grep -Eq '<(-p|--publish|--publish-all|--privileged)>' "$FAKE_DOCKER_LOG"; then fail 'plane exposes ports or privilege'; fi
ok 'mirror has a digest, persistence, labels and no published ports'

# The recorder verifies the environment in memory; it must never persist the token.
unset WRAPT_EGRESS_SERVICE_TOKEN WRAPT_THREADS_VM_CORE_URL WRAPT_THREADS_VM_DOMAIN
: > "$FAKE_DOCKER_LOG"
run_bad 'egress requires a service token' 'WRAPT_EGRESS_SERVICE_TOKEN' vm plane-up --egress-image wrapt-egress:test
[ ! -s "$FAKE_DOCKER_LOG" ] || fail 'missing token changed the plane'
export WRAPT_EGRESS_SERVICE_TOKEN=''
run_bad 'egress rejects an explicitly empty service token' 'WRAPT_EGRESS_SERVICE_TOKEN' vm plane-up --egress-image wrapt-egress:test
[ ! -s "$FAKE_DOCKER_LOG" ] || fail 'empty token changed the plane'
export WRAPT_EGRESS_SERVICE_TOKEN=hrn_sat_FICTIONAL-offline-g6
run_ok 'egress uses default core and domain' vm plane-up --egress-image wrapt-egress:test
contains "$FAKE_DOCKER_LOG" '<run><--detach><--name><wrapt-egress><--restart><unless-stopped>' 'egress name and restart policy'
contains "$FAKE_DOCKER_LOG" '<--label><harness.managed=true><--label><harness.kind=plane>' 'egress labels'
contains "$FAKE_DOCKER_LOG" '<--network><name=harness-plane-out,gw-priority=10>' 'egress outbound network'
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__CORE_URL=http://host.lima.internal:8081>' 'default core sandbox listener'
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__DOMAIN=sb.wrapt.example>' 'default provider domain'
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__INJECT_LISTEN=0.0.0.0:80>' 'injecting routes on provider port 80'
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__SERVICE_TOKEN>' 'token supplied by environment name only'
contains "$FAKE_DOCKER_LOG" '<--sysctl><net.ipv4.ip_unprivileged_port_start=80>' 'unprivileged port 80 binding'
contains "$FAKE_DOCKER_LOG" '<--add-host><host.lima.internal:192.168.5.2>' 'Lima host IPv4 resolved in the VM'
if grep -Fq "$WRAPT_EGRESS_SERVICE_TOKEN" "$FAKE_DOCKER_LOG" "$FAKE_LIMA_LOG" || [[ $OUTPUT == *"$WRAPT_EGRESS_SERVICE_TOKEN"* ]]; then
    fail 'service token leaked to argv or output'
fi
if grep -Eq '<(--user|--cap-add|--privileged|-p|--publish|--publish-all)>' "$FAKE_DOCKER_LOG"; then fail 'egress added privilege or published ports'; fi
ok 'egress passes its token only in memory, without root, capabilities or published ports'
: > "$FAKE_DOCKER_LOG"
run_ok 'egress honours core URL and domain environment' env WRAPT_THREADS_VM_CORE_URL=http://core.example:8081 WRAPT_THREADS_VM_DOMAIN=threads.wrapt.example /bin/bash "$WRAPPER" plane-up --egress-image=wrapt-egress:test
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__CORE_URL=http://core.example:8081>' 'environment core URL'
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__DOMAIN=threads.wrapt.example>' 'environment domain'
run_ok 'explicit core URL overrides environment' env WRAPT_THREADS_VM_CORE_URL=http://wrong.example:8081 /bin/bash "$WRAPPER" plane-up --egress-image wrapt-egress:test --core-url http://host.lima.internal:1165
contains "$FAKE_DOCKER_LOG" '<--env><WRAPT__EGRESS__CORE_URL=http://host.lima.internal:1165>' 'explicit core URL'
run_ok 'equals core URL flag' vm plane-up --egress-image wrapt-egress:test --core-url=http://core.example:1165
run_bad 'core URL requires a nonempty value' 'needs a URL' vm plane-up --core-url ''
run_bad 'egress fails clearly on VM DNS failure' 'resolve host.lima.internal' env FAKE_LIMA_DNS_FAIL=1 /bin/bash "$WRAPPER" plane-up --egress-image wrapt-egress:test
: > "$FAKE_DOCKER_LOG"
run_ok 'egress replacement is allowed when no container exists' env FAKE_DOCKER_EXISTS=1 /bin/bash "$WRAPPER" plane-up --egress-image wrapt-egress:test
contains "$FAKE_DOCKER_LOG" '<run><--detach><--name><wrapt-egress>' 'missing egress is created'
if grep -Fq '<rm>' "$FAKE_DOCKER_LOG"; then fail 'missing egress must not be removed'; fi
: > "$FAKE_DOCKER_LOG"
run_ok 'egress replacement is allowed with only the outbound network' env FAKE_DOCKER_EXISTS=0 FAKE_EGRESS_NETWORKS=harness-plane-out /bin/bash "$WRAPPER" plane-up --egress-image wrapt-egress:test
awk '
    /<rm><--force><--volumes><wrapt-egress>/ { removed=NR }
    /<run>.*<--name><wrapt-egress>/ { started=NR }
    END { exit !(removed && started > removed) }
' "$FAKE_DOCKER_LOG" || fail 'egress must be removed before replacement'
: > "$FAKE_DOCKER_LOG"
run_bad 'egress replacement is refused with attached thread networks' 'suspend those threads first' env FAKE_DOCKER_EXISTS=0 FAKE_EGRESS_NETWORKS=$'harness-plane-out\nharness-net-first\nharness-net-second' /bin/bash "$WRAPPER" plane-up --egress-image wrapt-egress:test
[[ $OUTPUT == *harness-net-first* && $OUTPUT == *harness-net-second* ]] || fail 'refusal must list every attached thread network'
[[ $OUTPUT == *'wrapt-sandbox local suspend --sandbox'* && $OUTPUT == *'plane-up --egress-image'* ]] || fail 'refusal must explain how to suspend threads and retry'
if grep -Fq '<rm>' "$FAKE_DOCKER_LOG"; then fail 'refused egress replacement removed a container'; fi
ok 'refused egress replacement lists thread networks and removes nothing'
unset WRAPT_EGRESS_SERVICE_TOKEN
: > "$FAKE_DOCKER_LOG"
run_ok 'without an image a running egress is left alone' env FAKE_DOCKER_EXISTS=0 /bin/bash "$WRAPPER" plane-up
if grep -Eq '<(run|rm)>|<start><wrapt-egress>' "$FAKE_DOCKER_LOG"; then fail 'running egress changed without --egress-image'; fi
: > "$FAKE_DOCKER_LOG"
run_ok 'without an image a stopped egress is left alone' env FAKE_DOCKER_EXISTS=0 FAKE_EGRESS_RUNNING=false /bin/bash "$WRAPPER" plane-up
if grep -Fq '<wrapt-egress>' "$FAKE_DOCKER_LOG"; then fail 'default mirror plane must not require or start egress'; fi
: > "$FAKE_DOCKER_LOG"
run_ok 'build-egress builds AG3 on the VM with repository context' env DOCKER_CONTEXT=desktop-linux DOCKER_HOST=unix:///wrong.sock /bin/bash "$WRAPPER" build-egress
contains "$FAKE_DOCKER_LOG" "HOST=<unix://$FAKE_LIMA_DIR/sock/docker.sock> CONTEXT=<><build><--file><$ROOT/dev/egress.Dockerfile><--tag><wrapt-egress:dev><$ROOT>" 'egress build command and allow-listed root context'
run_bad 'build-egress rejects arguments' 'Usage:' vm build-egress extra
: > "$FAKE_DOCKER_LOG"
run_ok 'plane-up starts an existing mirror' env FAKE_DOCKER_EXISTS=0 /bin/bash "$WRAPPER" plane-up
contains "$FAKE_DOCKER_LOG" '<start><workplace-mirror>' 'existing mirror is started'
if grep -Fq '<run>' "$FAKE_DOCKER_LOG"; then fail 'existing mirror recreated'; fi
: > "$FAKE_DOCKER_LOG"
run_bad 'plane-up refuses a legacy bridge' 'dev/threads-vm.sh plane-down' env FAKE_DOCKER_EXISTS=0 FAKE_DOCKER_BRIDGE= /bin/bash "$WRAPPER" plane-up
if grep -Fq '<start>' "$FAKE_DOCKER_LOG"; then fail 'plane started on a legacy bridge'; fi
run_bad 'plane-up refuses a different bridge name' 'plane-up' env FAKE_DOCKER_EXISTS=0 FAKE_DOCKER_BRIDGE=wrong0 /bin/bash "$WRAPPER" plane-up
: > "$FAKE_DOCKER_LOG"
run_ok 'plane-down keeps mirror volume'  env FAKE_DOCKER_EXISTS=0 /bin/bash "$WRAPPER" plane-down
contains "$FAKE_DOCKER_LOG" '<rm><--force><--volumes><workplace-mirror>' 'mirror removed'
contains "$FAKE_DOCKER_LOG" '<rm><--force><--volumes><wrapt-egress>' 'egress removed when present'
contains "$FAKE_DOCKER_LOG" '<rm><--force><--volumes><workplace-tunnel>' 'tunnel relay removed when present'
contains "$FAKE_DOCKER_LOG" '<network><rm><harness-plane-out>' 'plane network removed'
awk '
    /<rm><--force>/ { container=NR }
    /<network><rm><harness-plane-out>/ { network=NR }
    END { exit !(container && network > container) }
' "$FAKE_DOCKER_LOG" || fail 'plane-down must remove the network after its containers'

if grep -Fq '<volume><rm>' "$FAKE_DOCKER_LOG"; then fail 'plane-down removed persistent volume'; fi
run_ok 'plane-down --purge removes mirror volume' env FAKE_DOCKER_EXISTS=0 /bin/bash "$WRAPPER" plane-down --purge
contains "$FAKE_DOCKER_LOG" '<volume><rm><workplace-mirror-data>' 'purge removes mirror data'

: > "$FAKE_DOCKER_LOG"
run_bad 'large image requires --yes' '5 GB' env FAKE_DOCKER_SIZE=5000000001 /bin/bash "$WRAPPER" load-image wrapt-thread:stable
[[ $OUTPUT == 'Image wrapt-thread:stable: 5000000001 bytes'* ]] || fail 'image size must be printed first'
if grep -Fq '<save>' "$FAKE_DOCKER_LOG"; then fail 'large image saved without consent'; fi
run_ok 'small image streams from default context to VM' vm load-image wrapt-thread:stable
contains "$FAKE_DOCKER_LOG" '<--context><default><save><wrapt-thread:stable>' 'image saved from default context'
contains "$FAKE_DOCKER_LOG" "HOST=<unix://$FAKE_LIMA_DIR/sock/docker.sock> CONTEXT=<><load>" 'image loaded into VM'
[ "$(cat "$FAKE_DOCKER_ARCHIVE")" = 'fake image archive' ] || fail 'load-image stream differs'
run_ok 'large image allowed with --yes' env FAKE_DOCKER_SIZE=5000000001 /bin/bash "$WRAPPER" load-image wrapt-thread:stable --yes
run_bad 'load-image requires a tag' 'Usage:' vm load-image
if [ ! -f "$ROOT/images/thread/build.sh" ]; then
    run_bad 'missing AG1 build has useful error' 'AG1 has not merged' vm build-image
fi
run_bad 'promote-image requires a version' 'promote-image needs a version' vm promote-image
run_bad 'promote-image rejects an empty version' 'promote-image needs a version' vm promote-image ''
run_bad 'promote-image rejects extra arguments' 'promote-image takes one version' vm promote-image 2026.10.25 extra
if [ ! -f "$ROOT/images/thread/promote.sh" ]; then
    run_bad 'missing AG1 promotion has useful error' 'AG1 has not merged: images/thread/promote.sh is missing' vm promote-image 2026.10.25
fi
if [ ! -f "$ROOT/crates/sandbox/sandbox/tests/vm/standin.Dockerfile" ]; then
    run_bad 'missing stand-in has useful error' 'standin.Dockerfile' vm build-standin
else
    run_ok 'stand-in builds both channels in VM' vm build-standin
    contains "$FAKE_DOCKER_LOG" '<--tag><wrapt-thread-standin:stable><--tag><wrapt-thread-standin:canary>' 'stand-in image tags'
fi

cat > "$TMP/bin/getent" <<'FAKE'
#!/bin/bash
[ "${FAKE_GETENT_FAIL:-0}" = 0 ] || exit 1
printf '192.168.5.2 STREAM host.lima.internal\n192.168.5.2 DGRAM\n'
FAKE
chmod +x "$TMP/bin/getent"
GUARD=$ROOT/dev/threads-vm/host-guard.sh
run_ok 'host guard renders without root or nft' /bin/bash "$GUARD" --print 8081,9000
printf '%s\n' "$OUTPUT" > "$TMP/guard.nft"
cat > "$TMP/expected.nft" <<'NFT'
table inet wrapt_host_guard
delete table inet wrapt_host_guard
table inet wrapt_host_guard {
  set mac_tcp_ports { type inet_service; elements = { 8081, 9000 } }
  chain input {
    type filter hook input priority filter; policy accept;
    iifname "hth-*" ct state established,related accept
    iifname "hth-*" udp dport 53 accept
    iifname "hth-*" tcp dport 53 accept
    iifname "hth-*" counter drop
  }
  chain output {
    type filter hook output priority filter; policy accept;
    ip daddr 192.168.5.2 ct state established,related accept
    ip daddr 192.168.5.2 udp dport { 53, 67 } accept
    ip daddr 192.168.5.2 tcp dport 53 accept
    ip daddr 192.168.5.2 counter drop
  }
  chain forward {
    type filter hook forward priority filter; policy accept;
    ip daddr 192.168.5.2 ct state established,related accept
    ip daddr 192.168.5.2 udp dport 53 accept
    ip daddr 192.168.5.2 tcp dport 53 accept
    iifname "harness-plane0" ip daddr 192.168.5.2 tcp dport @mac_tcp_ports accept
    iifname "hth-*" ip daddr 192.168.5.2 tcp dport @mac_tcp_ports accept
    ip daddr 192.168.5.2 counter drop
  }
}
NFT
cmp -s "$TMP/guard.nft" "$TMP/expected.nft" || fail 'host-guard rules differ from the required containment rules'
run_ok 'host guard renders no allowed ports' /bin/bash "$GUARD" --print ''
[[ $OUTPUT != *'@mac_tcp_ports accept'* && $OUTPUT != *'elements ='* ]] || fail 'empty ports must not permit Mac TCP'
run_ok 'host guard accepts port endpoints and normalizes decimal ports' /bin/bash "$GUARD" --print 1,65535,08081
[[ $OUTPUT == *'elements = { 1, 65535, 8081 }'* ]] || fail 'port normalization failed'
for ports in 0 70000 abc '8081,' ',' '1;echo injected'; do
    run_bad "guest host guard rejects $ports" 'ports' /bin/bash "$GUARD" --print "$ports"
done
run_bad 'host guard fails if Lima host cannot resolve' 'resolve' env FAKE_GETENT_FAIL=1 /bin/bash "$GUARD" --print 8081
ok 'host guard has exact output/forward rules and rejects invalid inputs'

# Give the guest script fake sysfs and /Users paths, without adding test hooks to
# the real isolation check or requiring Linux mounts on the machine running this test.
mkdir -p "$TMP/guest-bin" "$TMP/drivers/virtio_fs" "$TMP/drivers/9pnet_virtio" "$TMP/device"
sed -e "s|/sys/bus/virtio/drivers|$TMP/drivers|g" -e "s|/Users|$TMP/Users|g" \
    "$ROOT/dev/threads-vm/check-isolation.sh" > "$TMP/check-isolation.sh"
cat > "$TMP/guest-bin/findmnt" <<'FAKE'
#!/bin/bash
if [ "${FAKE_FINDMNT_FAIL:-0}" = 1 ]; then exit 1; fi
printf '%s\n' "${FAKE_FSTYPES:-ext4 tmpfs fusectl}" | tr ' ' '\n'
FAKE
cat > "$TMP/guest-bin/docker" <<'FAKE'
#!/bin/bash
case $1 in
    info) printf '%s\n' "${FAKE_LABEL:-harness.threads-vm=true}" ;;
    inspect)
        case $* in
            *'{{.Config.Image}}'*) [ "${FAKE_MIRROR_UP:-1}" = 1 ] || exit 1; echo 'workplace-mirror:fake' ;;
            *'{{.State.Running}}'*) [ "${FAKE_MIRROR_UP:-1}" = 1 ] || exit 1; echo 'true 1234' ;;
            *'{{.State.Pid}}'*) echo 4321 ;;
            *) exit 1 ;;
        esac ;;
    network)
        case $2 in
            inspect) echo "${FAKE_GATEWAY:-10.210.7.1}" ;;
            *) printf '%s\n' "$*" >> "$FAKE_PROBE_DOCKER_LOG" ;;
        esac ;;
    run|rm) printf '%s\n' "$*" >> "$FAKE_PROBE_DOCKER_LOG" ;;
    *) exit 1 ;;
esac
FAKE
cat > "$TMP/guest-bin/nft" <<'FAKE'
#!/bin/bash
exit "${FAKE_NFT_STATUS:-0}"
FAKE
cat > "$TMP/guest-bin/systemctl" <<'FAKE'
#!/bin/bash
case $1 in
    is-enabled) exit "${FAKE_GUARD_ENABLED:-0}" ;;
    is-active) exit "${FAKE_GUARD_ACTIVE:-0}" ;;
    *) exit 1 ;;
esac
FAKE
cat > "$TMP/guest-bin/timeout" <<'FAKE'
#!/bin/bash
exit "${FAKE_VM_TCP:-124}"
FAKE
cat > "$TMP/guest-bin/nsenter" <<'FAKE'
#!/bin/bash
printf '%s\n' "$*" >> "$FAKE_PLANE_LOG"
if [ "${!#}" = 22 ] && [ "${@: -2:1}" = 10.210.7.1 ]; then exit "${FAKE_GATEWAY_TCP:-124}"; fi
case ${!#} in
    49123) exit "${FAKE_PLANE_TCP:-124}" ;;
    *) exit "${FAKE_ALLOWED_TCP:-1}" ;;
esac
FAKE
export FAKE_PLANE_LOG="$TMP/plane.log"
export FAKE_PROBE_DOCKER_LOG="$TMP/probe-docker.log"
chmod +x "$TMP/guest-bin/"*
run_ok 'guest permits fusectl without treating it as a share' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081
for fstype in virtiofs 9p fuse.sshfs nfs nfs4; do
    run_bad "guest refuses $fstype" "$fstype" env PATH="$TMP/guest-bin:$PATH" FAKE_FSTYPES="ext4 $fstype" /bin/bash "$TMP/check-isolation.sh" 49123 8081
done
run_bad 'guest refuses unreadable mount table' 'mount' env PATH="$TMP/guest-bin:$PATH" FAKE_FINDMNT_FAIL=1 /bin/bash "$TMP/check-isolation.sh" 49123 8081
for driver in virtio_fs 9pnet_virtio; do
    ln -s "$TMP/device" "$TMP/drivers/$driver/virtio0"
    run_bad "guest refuses a bound $driver device" 'virtio0' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081
    rm "$TMP/drivers/$driver/virtio0"
done
ln -s "$TMP/device" "$TMP/drivers/virtio_fs/module"
run_ok 'driver module link is not a bound device' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081
mkdir "$TMP/Users"
run_bad 'guest refuses a visible /Users' 'Users' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081
rmdir "$TMP/Users"
run_bad 'guest requires exact daemon identity label' 'harness.threads-vm=true' env PATH="$TMP/guest-bin:$PATH" FAKE_LABEL=harness.threads-vm=true-suffix /bin/bash "$TMP/check-isolation.sh" 49123 8081
for state in FAKE_NFT_STATUS FAKE_GUARD_ENABLED FAKE_GUARD_ACTIVE; do
    run_bad "guest requires $state" 'run dev/threads-vm.sh host-guard' env PATH="$TMP/guest-bin:$PATH" "$state=1" /bin/bash "$TMP/check-isolation.sh" 49123 8081
done
run_bad 'guest refuses VM reaching Mac listener' 'VM reached' env PATH="$TMP/guest-bin:$PATH" FAKE_VM_TCP=0 /bin/bash "$TMP/check-isolation.sh" 49123 8081
run_bad 'guest refuses plane reaching Mac listener' 'plane reached' env PATH="$TMP/guest-bin:$PATH" FAKE_PLANE_TCP=0 /bin/bash "$TMP/check-isolation.sh" 49123 8081
run_bad 'guest detects filtered allowed port' '8081' env PATH="$TMP/guest-bin:$PATH" FAKE_ALLOWED_TCP=124 /bin/bash "$TMP/check-isolation.sh" 49123 8081
run_ok 'guest accepts connected allowed port' env PATH="$TMP/guest-bin:$PATH" FAKE_ALLOWED_TCP=0 /bin/bash "$TMP/check-isolation.sh" 49123 8081
run_ok 'guest probes all allowed ports' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081,9000
contains "$FAKE_PLANE_LOG" '192.168.5.2 9000' 'second allowed port probed in mirror namespace'
run_ok 'guest skips plane probes when plane is down' env PATH="$TMP/guest-bin:$PATH" FAKE_MIRROR_UP=0 /bin/bash "$TMP/check-isolation.sh" 49123 8081
[[ $OUTPUT == *'plane probes skipped because the plane is not up'* ]] || fail 'missing plane skip reason'
run_ok 'guest accepts a filtered gateway port 22 from a thread bridge' env PATH="$TMP/guest-bin:$PATH" /bin/bash "$TMP/check-isolation.sh" 49123 8081
[[ $OUTPUT == *'thread bridge cannot reach 10.210.7.1:22'* ]] || fail 'guest must probe the thread-bridge gateway port 22'
run_bad 'guest refuses a thread reaching the gateway port 22' 'thread bridge reached 10.210.7.1:22' env PATH="$TMP/guest-bin:$PATH" FAKE_GATEWAY_TCP=0 /bin/bash "$TMP/check-isolation.sh" 49123 8081
run_bad 'guest refuses a refused gateway port 22 (the VM sshd answers)' 'thread bridge reached 10.210.7.1:22' env PATH="$TMP/guest-bin:$PATH" FAKE_GATEWAY_TCP=1 /bin/bash "$TMP/check-isolation.sh" 49123 8081
printf 'Passed %s offline checks.\n' "$PASSED"
