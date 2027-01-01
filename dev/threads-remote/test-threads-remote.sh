#!/usr/bin/env bash
# Offline checks: no Docker daemon, remote host, network or host configuration needed.
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
DIR=$ROOT/dev/threads-remote
DATA=$DIR/testdata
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
# Prints stdout to a file, then compares it with a golden file.
golden() {
    local description=$1 expected=$2
    shift 2
    "$@" > "$TMP/golden.out" 2> "$TMP/golden.err" || fail "$description: $(cat "$TMP/golden.err")"
    diff -u "$expected" "$TMP/golden.out" || fail "$description: output differs from $expected"
    ok "$description"
}

# --- remote-side scripts (C1) ---
FIP=10.209.255.1
for script in provision.sh host-guard.sh check-isolation.sh; do
    [ -x "$DIR/$script" ] || fail "missing or not executable: $script"
    bash -n "$DIR/$script" || fail "bash -n $script"
done
ok 'remote-side scripts exist, are executable and parse'
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck -x "$DIR"/provision.sh "$DIR"/host-guard.sh "$DIR"/check-isolation.sh "$DIR"/test-threads-remote.sh
    ok 'shellcheck -x on the remote-side scripts'
else
    echo 'skip shellcheck (not installed)'
fi

# host guard: golden rulesets
golden 'host-guard --print 8081,8091' "$DATA/host-guard-8081-8091.nft" "$DIR/host-guard.sh" --print "$FIP" 8081,8091
golden 'host-guard --print with no ports' "$DATA/host-guard-empty.nft" "$DIR/host-guard.sh" --print "$FIP" ''
golden 'host-guard --print 8081,9000' "$DATA/host-guard-8081-9000.nft" "$DIR/host-guard.sh" --print "$FIP" 8081,9000
golden 'host-guard normalises leading zeros' "$DATA/host-guard-8081-8091.nft" "$DIR/host-guard.sh" --print "$FIP" 08081,08091
# F2-11: no port-53 accept may precede the private-range drop in threads_out.
"$DIR/host-guard.sh" --print "$FIP" 8081 | awk '
    /chain threads_out/ { inchain=1; next }
    inchain && /^  }/ { inchain=0 }
    inchain && /dport 53 accept/ { if (!drop) early=1; dns++ }
    inchain && /169\.254\.0\.0\/16.*counter drop/ { drop=1 }
    END { exit !(drop && dns == 2 && !early) }
' || fail 'threads_out: DNS accept must come after the private-range drop'
ok 'host-guard: DNS accept follows the private-range drop'

# host guard marker: written only after the guard unit restarted, read by the probe
golden 'host-guard --print-marker' "$DATA/host-guard-marker.txt" "$DIR/host-guard.sh" --print-marker "$FIP" 08081,8091
[ "$("$DIR/host-guard.sh" --print-marker "$FIP" '')" = "$(printf 'FORWARD_IP=%s\nPORTS=' "$FIP")" ] || fail 'host-guard --print-marker with no ports'
run_bad 'host-guard --print-marker validates its arguments' 'duplicate' "$DIR/host-guard.sh" --print-marker "$FIP" 8081,08081
restart_line=$(grep -n '^systemctl restart wrapt-host-guard.service' "$DIR/host-guard.sh" | cut -d: -f1)
marker_line=$(grep -n '^render_marker > ' "$DIR/host-guard.sh" | cut -d: -f1)
if [ -z "$restart_line" ] || [ -z "$marker_line" ] || [ "$marker_line" -le "$restart_line" ]; then fail 'host-guard must write the marker after the guard unit is restarted'; fi
[ "$(grep -c '^render_marker > ' "$DIR/host-guard.sh")" -eq 1 ] || fail 'host-guard writes the marker once'
grep -Eq '^(printf|echo).*Applied host guard' "$DIR/host-guard.sh" || fail 'host-guard keeps its final report'
rm_line=$(grep -n '^rm -f "[$]GUARD_MARKER"' "$DIR/provision.sh" | head -1 | cut -d: -f1)
install_line=$(grep -n '^install_docker$' "$DIR/provision.sh" | cut -d: -f1)
if [ -z "$rm_line" ] || [ -z "$install_line" ] || [ "$rm_line" -ge "$install_line" ]; then fail 'provision must delete the guard marker before it changes anything'; fi
grep -Fq 'GUARD_MARKER=/etc/wrapt/threads-remote.guard' "$DIR/provision.sh" || fail 'provision names the guard marker'
grep -Fq 'GUARD_MARKER=/etc/wrapt/threads-remote.guard' "$DIR/host-guard.sh" || fail 'host-guard names the guard marker'
ok 'guard marker: written after the restart, deleted by provision before any change'

# validation, on both scripts that take FORWARD_IP and PORTS
for script in host-guard.sh provision.sh; do
    run_bad "$script rejects a public address" 'private' "$DIR/$script" --print 203.0.113.7 8081
    run_bad "$script rejects the Docker pool" 'Docker' "$DIR/$script" --print 10.210.0.5 8081
    run_bad "$script rejects an octet over 255" 'IPv4' "$DIR/$script" --print 10.209.255.256 8081
    run_bad "$script rejects a non-address" 'IPv4' "$DIR/$script" --print host.example 8081
    run_bad "$script rejects an empty port" 'ports' "$DIR/$script" --print "$FIP" 8081,,8091
    run_bad "$script rejects port 0" 'ports' "$DIR/$script" --print "$FIP" 0
    run_bad "$script rejects port 65536" 'ports' "$DIR/$script" --print "$FIP" 65536
    run_bad "$script rejects a non-numeric port" 'ports' "$DIR/$script" --print "$FIP" 80a
    run_bad "$script rejects a duplicate port" 'duplicate' "$DIR/$script" --print "$FIP" 8081,08081
    run_bad "$script rejects missing arguments" 'usage' "$DIR/$script" --print "$FIP"
    # shellcheck disable=SC2016  # the inner shell expands $1
    run_ok "$script accepts 172.16/12 and 192.168/16" bash -c '"$1" --print 172.31.0.9 8081 && "$1" --print 192.168.7.7 ""' bash "$DIR/$script"
    run_bad "$script rejects 172.32.0.1" 'private' "$DIR/$script" --print 172.32.0.1 8081
done
# The real runs are refused without root; never run them as root in a test.
if [ "$(id -u)" -ne 0 ]; then
    run_bad 'host-guard real run needs root' 'root' "$DIR/host-guard.sh" "$FIP" 8081
fi

# provision --check-address
check() { "$DIR/provision.sh" --check-address "$FIP" "$DATA/$1" "$DATA/$2"; }
run_ok 'check-address: default route only passes' check addr-plain.txt route-default.txt
run_ok 'check-address: existing harness-fwd0 /32 passes' check addr-fwd0.txt route-fwd0.txt
run_ok 'check-address: unrelated specific routes pass' check addr-plain.txt route-unrelated.txt
run_bad 'check-address: address on another interface fails' 'eth2' check addr-eth1.txt route-default.txt
run_bad 'check-address: harness-fwd0 with another prefix length fails' 'harness-fwd0' check addr-fwd0-wide.txt route-default.txt
run_bad 'check-address: specific route on another device fails' 'eth1' check addr-plain.txt route-specific.txt
run_bad 'check-address: wide route on another device fails' 'eth1' check addr-plain.txt route-wide.txt
run_bad 'check-address: bad arguments' 'usage' "$DIR/provision.sh" --check-address "$FIP" "$DATA/addr-plain.txt"

# Docker is started as the installer of a runner does it, whose test runs that step.
restart_docker() { sed -n "/^# Docker's unit allows three starts/,/^}/p" "$1"; }
[ -n "$(restart_docker "$DIR/provision.sh")" ] || fail 'provision has no restart_docker'
[ "$(restart_docker "$DIR/provision.sh")" = "$(restart_docker "$ROOT/crates/modules/threads/impl/assets/runner/wrapt-install.sh")" ] \
    || fail 'provision and wrapt-install start Docker in different ways'
[ "$(grep -cE 'systemctl (re)?start docker' "$DIR/provision.sh")" -eq 1 ] || fail 'provision starts Docker past restart_docker'
ok 'provision starts Docker as the installer of a runner does'
missing_or_older() { sed -n '/^# Of these packages (name=version)/,/^}/p' "$1"; }
[ -n "$(missing_or_older "$DIR/provision.sh")" ] || fail 'provision has no missing_or_older'
[ "$(missing_or_older "$DIR/provision.sh")" = "$(missing_or_older "$ROOT/crates/modules/threads/impl/assets/runner/wrapt-install.sh")" ] \
    || fail 'provision and wrapt-install choose the packages of Docker in different ways'
ok 'provision keeps a newer Docker as the installer of a runner does'

# provision --print
"$DIR/provision.sh" --print "$FIP" 8081,8091 > "$TMP/p-default.out"
"$DIR/provision.sh" --print "$FIP" '' > "$TMP/p-empty.out"
"$DIR/provision.sh" --print "$FIP" 8081,9000 > "$TMP/p-custom.out"
VM_SCRIPT=$ROOT/dev/threads-vm/provision-docker.sh
PIN=$(sed -n "s/^V='\(.*\)'$/\1/p" "$VM_SCRIPT")
[ -n "$PIN" ] || fail 'could not extract the Docker pin from the VM provisioning script'
FPR=$(grep -o "fpr:::::::::[0-9A-F]*:" "$VM_SCRIPT" | head -n 1)
[ -n "$FPR" ] || fail 'could not extract the key fingerprint from the VM provisioning script'
CONTAINERD=$(grep -o 'containerd.io=[^"]*' "$VM_SCRIPT")
BUILDX=$(grep -o 'docker-buildx-plugin=[^"]*' "$VM_SCRIPT")
contains "$TMP/p-default.out" "docker-ce=$PIN" 'docker-ce pin equals the VM pin'
contains "$TMP/p-default.out" "docker-ce-cli=$PIN" 'docker-ce-cli pin equals the VM pin'
contains "$TMP/p-default.out" "$CONTAINERD" 'containerd.io pin equals the VM pin'
contains "$TMP/p-default.out" "$BUILDX" 'buildx pin equals the VM pin'
contains "$TMP/p-default.out" "$FPR" 'Docker apt key fingerprint check'
contains "$TMP/p-default.out" 'dpkg --print-architecture' 'apt architecture comes from dpkg'
if grep -Fq 'arch=arm64' "$TMP/p-default.out"; then fail 'architecture must not be hard-coded'; fi
ok 'provision --print: Docker pins, key fingerprint and architecture'
contains "$TMP/p-default.out" '{"labels": ["harness.threads-vm=true"], "default-address-pools": [{"base": "10.210.0.0/16", "size": 24}], "log-driver": "local"}' 'daemon.json'
if grep -Fq '"hosts"' "$TMP/p-default.out"; then fail 'daemon.json must have no hosts key'; fi
ok 'provision --print: daemon.json has the label and pool and no hosts'
contains "$TMP/p-default.out" 'merge rule: an existing top-level "runtimes" object' 'provision --print shows the runtimes merge rule'
# daemon.json merge: a registered sysbox-runc survives, a repeat run renders the same bytes.
printf '%s\n' '{"runtimes": {"sysbox-runc": {"path": "/usr/bin/sysbox-runc"}}, "log-driver": "json-file"}' > "$TMP/daemon-sysbox.json"
"$DIR/provision.sh" --render-daemon "$TMP/daemon-sysbox.json" > "$TMP/daemon-merged.json"
python3 - "$TMP/daemon-merged.json" <<'PY' || fail 'daemon.json merge keeps sysbox-runc and the fixed keys'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["runtimes"] == {"sysbox-runc": {"path": "/usr/bin/sysbox-runc"}}, d
assert d["labels"] == ["harness.threads-vm=true"] and d["log-driver"] == "local", d
assert d["default-address-pools"] == [{"base": "10.210.0.0/16", "size": 24}], d
PY
"$DIR/provision.sh" --render-daemon "$TMP/daemon-merged.json" > "$TMP/daemon-merged2.json"
cmp -s "$TMP/daemon-merged.json" "$TMP/daemon-merged2.json" || fail 'a repeat render must be byte-identical'
printf '%s\n' '{"log-driver": "json-file"}' > "$TMP/daemon-plain.json"
"$DIR/provision.sh" --render-daemon "$TMP/daemon-plain.json" > "$TMP/daemon-plain.out"
printf '%s\n' '{"labels": ["harness.threads-vm=true"], "default-address-pools": [{"base": "10.210.0.0/16", "size": 24}], "log-driver": "local"}' | cmp -s - "$TMP/daemon-plain.out" || fail 'without runtimes the fixed document is rendered unchanged'
"$DIR/provision.sh" --render-daemon "$TMP/does-not-exist.json" | cmp -s - "$TMP/daemon-plain.out" || fail 'a missing daemon.json renders the fixed document'
ok 'daemon.json: an existing runtimes object (sysbox-runc) is merged, repeat renders are byte-identical'
contains "$TMP/p-default.out" "ExecStart=/usr/sbin/ip addr replace $FIP/32 dev harness-fwd0" 'forward address unit'
contains "$TMP/p-default.out" 'Before=ssh.service ssh.socket docker.service' 'unit ordering'
ok 'provision --print: forward address unit'
for want in 'Managed by dev/threads-remote.sh provision' 'GatewayPorts clientspecified' 'PasswordAuthentication no' \
    'KbdInteractiveAuthentication no' 'PermitRootLogin prohibit-password' 'AllowAgentForwarding no' \
    'X11Forwarding no' 'ClientAliveInterval 15' 'ClientAliveCountMax 3' \
    "PermitListen $FIP:8081 $FIP:8091"; do
    contains "$TMP/p-default.out" "$want" "sshd drop-in: $want"
done
contains "$TMP/p-empty.out" 'PermitListen none' 'empty list: PermitListen none'
contains "$TMP/p-custom.out" "PermitListen $FIP:8081 $FIP:9000" 'custom list: PermitListen'
if grep -Fq "PermitListen $FIP:8091" "$TMP/p-custom.out"; then fail 'custom list must not permit 8091'; fi
ok 'provision --print: sshd drop-in for default, empty and custom lists'
for p in 8081 8091; do
    contains "$TMP/p-default.out" "ufw allow proto tcp from 10.210.0.0/16 to $FIP port $p comment harness-threads" "ufw rule for $p"
done
contains "$TMP/p-default.out" 'ufw default deny incoming' 'ufw default deny'
SSH_AT=$(grep -n 'ufw allow <each port from sshd -T>' "$TMP/p-default.out" | head -n 1 | cut -d: -f1)
DENY_AT=$(grep -n '^ufw default deny incoming' "$TMP/p-default.out" | head -n 1 | cut -d: -f1)
{ [ -n "$SSH_AT" ] && [ -n "$DENY_AT" ] && [ "$SSH_AT" -lt "$DENY_AT" ]; } || fail 'sshd ports must be allowed before ufw default deny'
contains "$TMP/p-default.out" 'ufw --force enable' 'ufw enable'
if grep -Fq 'ufw reset' "$TMP/p-default.out"; then fail 'ufw reset must never be used'; fi
if grep -Fq 'from 10.210.0.0/16' "$TMP/p-empty.out"; then fail 'empty list must add no forward rule'; fi
contains "$TMP/p-custom.out" "to $FIP port 9000 comment harness-threads" 'custom ufw rule'
ok 'provision --print: ufw rules per port, none for an empty list'
contains "$TMP/p-default.out" "FORWARD_IP=$FIP" 'record: address'
contains "$TMP/p-default.out" 'PORTS=8081,8091' 'record: ports'
contains "$TMP/p-empty.out" 'PORTS=' 'record: empty ports'
ok 'provision --print: record file'
if [ "$(id -u)" -ne 0 ]; then
    run_bad 'provision real run needs root' 'root' "$DIR/provision.sh" "$FIP" 8081
fi

# check-isolation.sh arguments
run_bad 'check-isolation: no arguments' 'usage' "$DIR/check-isolation.sh"
run_bad 'check-isolation: two arguments' 'usage' "$DIR/check-isolation.sh" "$FIP" 8081
run_bad 'check-isolation: four arguments' 'usage' "$DIR/check-isolation.sh" "$FIP" 8081 image extra
run_bad 'check-isolation: bad address' 'private' "$DIR/check-isolation.sh" 203.0.113.7 8081 image
run_bad 'check-isolation: bad ports' 'ports' "$DIR/check-isolation.sh" "$FIP" 8081,x image

# boot ordering: the two host units must not form an ordering cycle (systemd would drop a job)
FWD_UNIT=wrapt-forward-address.service
GUARD_UNIT=wrapt-host-guard.service
"$DIR/provision.sh" --print "$FIP" 8081,8091 | awk '
    /^### forward address unit / { on = 1; next }
    /^###/ { on = 0 }
    on' > "$TMP/forward.service"
"$DIR/host-guard.sh" --print-unit "$FIP" 8081,8091 > "$TMP/guard.service"
[ -s "$TMP/forward.service" ] || fail 'could not extract the forward address unit from provision --print'
[ -s "$TMP/guard.service" ] || fail 'host-guard --print-unit printed nothing'
# unit_edges UNIT-NAME FILE: "from to" lines; A After=B is B -> A, A Before=B is A -> B
unit_edges() {
    awk -v unit="$1" '
        /^After=/  { sub(/^After=/, "");  for (i = 1; i <= NF; i++) print $i, unit }
        /^Before=/ { sub(/^Before=/, ""); for (i = 1; i <= NF; i++) print unit, $i }' "$2"
}
# has_cycle FILE: succeeds when the edge list has a cycle (Kahn: what cannot be removed is on or behind a cycle)
has_cycle() {
    awk '
        { if (!($1 in seen)) { seen[$1] = 1; indeg[$1] = 0 }
          if (!($2 in seen)) { seen[$2] = 1; indeg[$2] = 0 }
          n++; from[n] = $1; to[n] = $2; indeg[$2]++ }
        END {
            removed = 0; total = 0
            for (k in seen) total++
            do {
                progress = 0
                for (k in seen) if (seen[k] == 1 && indeg[k] == 0) {
                    seen[k] = 2; removed++; progress = 1
                    for (e = 1; e <= n; e++) if (from[e] == k) indeg[to[e]]--
                }
            } while (progress)
            exit (removed == total) ? 1 : 0
        }' "$1"
}
{ unit_edges "$FWD_UNIT" "$TMP/forward.service"; unit_edges "$GUARD_UNIT" "$TMP/guard.service"; } > "$TMP/order.edges"
# the detector itself: it finds a loop and passes a chain
printf 'a b\nb c\nc a\n' > "$TMP/loop.edges"
has_cycle "$TMP/loop.edges" || fail 'cycle check missed a three-node loop'
printf 'a b\nb c\n' > "$TMP/chain.edges"
! has_cycle "$TMP/chain.edges" || fail 'cycle check reported a loop in a chain'
if has_cycle "$TMP/order.edges"; then
    fail "the host units have an ordering cycle (forward <-> guard via network-pre.target):
$(cat "$TMP/order.edges")"
fi
ok 'boot ordering: forward-address and host-guard units have no ordering cycle'
before_of() { grep -E '^Before=' "$1" | tr '\n' ' '; }
[[ "$(before_of "$TMP/guard.service")" == *docker.service* ]] || fail 'guard unit must stay Before=docker.service'
[[ "$(before_of "$TMP/guard.service")" == *network-pre.target* ]] || fail 'guard unit must stay Before=network-pre.target'
[[ "$(before_of "$TMP/forward.service")" == *docker.service* ]] || fail 'forward unit must stay Before=docker.service'
ok 'boot ordering: guard stays before network-pre.target and docker.service, forward address before docker.service'
# --- end of remote-side scripts (C1) ---
# --- Mac-side wrapper (C2) ---
# Fake ssh, docker, caffeinate and launchctl on PATH log their calls; nothing real is contacted.
# Fake behaviour is driven by FAKE_* variables. The real images/thread/build.sh and promote.sh run
# against the fake docker (they need no network), so the platform and guard image are checked as built.
W=$ROOT/dev/threads-remote.sh
for v in ${!WRAPT_THREADS_REMOTE_*}; do unset "$v"; done
STATE=$(mktemp -d /tmp/htr.XXXXXX)   # short: the socket path must stay under 100 bytes
BIN=$TMP/fakebin
LOGS=$TMP/fakelogs
mkdir -p "$BIN" "$LOGS"
export FAKE_LOGS=$LOGS
cleanup_c2() {
    [ -z "${KEEP_C2-}" ] || { echo "kept $LOGS $STATE" >&2; return 0; }
    local f pid
    for f in "$STATE"/*/tunnel.pid; do
        [ -f "$f" ] || continue
        pid=$(cat "$f")
        if [[ $pid =~ ^[0-9]+$ ]]; then kill "$pid" 2>/dev/null || true; fi
    done
    for pid in $BGPIDS; do kill "$pid" 2>/dev/null || true; done
    if [ -f "$LOGS/ssh.pids" ]; then
        while read -r pid; do kill "$pid" 2>/dev/null || true; done < "$LOGS/ssh.pids"
    fi
    rm -rf "${STATE:?}" "${TMP:?}"
}
BGPIDS=''   # background processes the tests start themselves, stopped by PID on exit
trap cleanup_c2 EXIT

cat > "$BIN/ssh" <<'FAKE'
#!/bin/bash
L=$FAKE_LOGS
line=''
for a in "$@"; do line="$line<$a>"; done
printf '%s\n' "$line" >> "$L/ssh.log"
sock=''
prev=''
for a in "$@"; do
    if [ "$prev" = -L ]; then sock=${a%%:/var/run/docker.sock}; fi
    prev=$a
done
case " $* " in
    *' -N '*)
        n=$(( $(cat "$L/ssh.count" 2>/dev/null || echo 0) + 1 ))
        echo "$n" > "$L/ssh.count"
        echo $$ >> "$L/ssh.pids"
        [ "$n" -gt "${FAKE_SSH_QUICK_EXITS:-0}" ] || exit 0
        exec python3 -c 'import os, socket, sys, time
p = sys.argv[1]
try:
    os.unlink(p)
except OSError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(p)
s.listen(1)
time.sleep(float(sys.argv[2]))' "$sock" "${FAKE_SSH_LIFETIME:-60}" ;;
esac
case "$*" in
    *threads-remote.conf*)
        if [ -n "${FAKE_CONF+x}" ]; then printf '%s\n' "$FAKE_CONF"; else echo 'cat: /etc/wrapt/threads-remote.conf: No such file or directory' >&2; exit 1; fi ;;
    *'bash -s'*)
        cat > "$L/ssh.stdin.$(wc -l < "$L/ssh.log" | tr -d ' ')" ;;
esac
exit "${FAKE_SSH_RC:-0}"
FAKE
cat > "$BIN/docker" <<'FAKE'
#!/bin/bash
L=$FAKE_LOGS
ctx=unset
[ -z "${DOCKER_CONTEXT+x}" ] || ctx=set
pidfile=no
[ -z "${FAKE_PIDFILE-}" ] || [ ! -f "$FAKE_PIDFILE" ] || pidfile=yes
line=''
for a in "$@"; do line="$line<$a>"; done
printf 'DH=%s CTX=%s PIDFILE=%s ARGS=%s\n' "${DOCKER_HOST-unset}" "$ctx" "$pidfile" "$line" >> "$L/docker.log"
# Objects the wrapper creates exist for later inspects (a marker file per name).
made() { [ -n "${FAKE_EXISTS-}" ] || [ -e "$L/made.$1" ]; }
case "$*" in
    '--context default image inspect --format {{.Architecture}}'*) echo "${FAKE_IMAGE_ARCH:-amd64}" ;;
    '--context default image inspect --format {{.Size}}'*) echo "${FAKE_IMAGE_SIZE:-1000}" ;;
    '--context default save'*) echo TARBALL ;;
    'load'*) cat > "$L/docker.load" ;;
    'info --format {{.Architecture}}'*) echo "${FAKE_DAEMON_ARCH:-x86_64}" ;;
    'image inspect -f'*) echo "${FAKE_IMAGE_SIZE:-1000}" ;;
    'run --rm --pull=never'*) printf 'Filesystem 1K-blocks Used Available\nfs 1 1 99999999\n' ;;
    'network create'*) touch "$L/made.${@: -1}" ;;
    'volume create'*) touch "$L/made.${@: -1}" ;;
    'run --detach'*)
        prev=''
        for a in "$@"; do if [ "$prev" = --name ]; then touch "$L/made.$a"; fi; prev=$a; done ;;
    'network inspect harness-plane-out --format'*) if made harness-plane-out; then echo harness-plane0; else exit 1; fi ;;
    'container inspect '*|'network inspect '*|'volume inspect '*) made "$3" || exit 1 ;;
    *' inspect '*) [ -n "${FAKE_EXISTS-}" ] || exit 1 ;;
esac
exit 0
FAKE
cat > "$BIN/caffeinate" <<'FAKE'
#!/bin/bash
line=''
for a in "$@"; do line="$line<$a>"; done
printf '%s\n' "$line" >> "$FAKE_LOGS/caffeinate.log"
shift
exec "$@"
FAKE
cat > "$BIN/launchctl" <<'FAKE'
#!/bin/bash
line=''
for a in "$@"; do line="$line<$a>"; done
printf '%s\n' "$line" >> "$FAKE_LOGS/launchctl.log"
exit "${FAKE_LAUNCHCTL_RC:-1}"
FAKE
chmod +x "$BIN/ssh" "$BIN/docker" "$BIN/caffeinate" "$BIN/launchctl"
export PATH="$BIN:$PATH"

reset() {
    rm -rf "${LOGS:?}"/* "${STATE:?}"/*
    unset FAKE_CONF FAKE_SSH_QUICK_EXITS FAKE_SSH_RC FAKE_EXISTS FAKE_DAEMON_ARCH FAKE_IMAGE_ARCH FAKE_IMAGE_SIZE FAKE_LAUNCHCTL_RC FAKE_PIDFILE FAKE_SSH_LIFETIME
}
# The wrapper under the bash that runs this test (so 3.2 is covered when the test runs under /bin/bash).
w() {
    env WRAPT_THREADS_REMOTE_HOST="${WRAPT_THREADS_REMOTE_HOST-testhost}" WRAPT_THREADS_REMOTE_STATE_DIR="${WRAPT_THREADS_REMOTE_STATE_DIR-$STATE}" \
        WRAPT_THREADS_REMOTE_TEST_CAFFEINATE_BIN="$BIN/caffeinate" WRAPT_THREADS_REMOTE_TEST_BACKOFF_FIXED=0.1 \
        WRAPT_THREADS_REMOTE_TEST_WAIT_UP=5 WRAPT_THREADS_REMOTE_TEST_WAIT_DOWN=5 "$BASH" "$W" "$@"
}
expect_rc() {
    local description=$1 want=$2 rc=0
    shift 2
    OUTPUT=$("$@" 2>&1) || rc=$?
    [ "$rc" -eq "$want" ] || fail "$description: exit $rc, wanted $want: $OUTPUT"
}
refused() {   # refused DESC WANT-TEXT cmd...: nonzero exit, text in the message, and no ssh call
    local description=$1 text=$2
    shift 2
    expect_rc "$description" 1 "$@"
    [[ $OUTPUT == *"$text"* ]] || fail "$description: expected '$text', got '$OUTPUT'"
    [ ! -s "$LOGS/ssh.log" ] || fail "$description: ssh was called: $(cat "$LOGS/ssh.log")"
    ok "$description"
}
wait_for() { local i; for ((i=0; i<100; i++)); do if eval "$1"; then return 0; fi; sleep 0.1; done; return 1; }
alive() { kill -0 "$1" 2>/dev/null; }
no_fake_ssh_alive() {
    local pid
    [ -f "$LOGS/ssh.pids" ] || return 0
    while read -r pid; do if alive "$pid"; then return 1; fi; done < "$LOGS/ssh.pids"
}
mksock() { python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1])' "$1"; }
# Every docker call line (the relay config argument spans lines) is on the forwarded socket, without a context.
all_docker_on_socket() { ! grep '^DH=' "$LOGS/docker.log" | grep -Fvq "DH=unix://$SOCK CTX=unset "; }
lines_of() { wc -l < "$1" | tr -d ' '; }
SOCK=$STATE/testhost/docker.sock
CONF_OK=$'FORWARD_IP=10.209.255.1\nPORTS=8081,8091'
LOOP_OPTS="<-o><BatchMode=yes><-o><ExitOnForwardFailure=yes><-o><ServerAliveInterval=15><-o><ServerAliveCountMax=3><-o><StreamLocalBindUnlink=yes><-o><StreamLocalBindMask=0177><-o><ControlMaster=no><-o><ControlPath=none><-o><ForwardAgent=no><-o><ForwardX11=no><-o><RequestTTY=no><-o><PermitLocalCommand=no>"
tunnel_args() {   # tunnel_args PORT... : the exact ssh arguments of the loop
    local out="<-N>$LOOP_OPTS<-L><$SOCK:/var/run/docker.sock>" p
    for p in "$@"; do out="$out<-R><10.209.255.1:$p:127.0.0.1:$p>"; done
    printf '%s<testhost>' "$out"
}

# usage
reset
expect_rc 'help' 0 w --help
[[ $OUTPUT == Usage:* ]] || fail "help output: $OUTPUT"
expect_rc '-h' 0 w -h
expect_rc 'help word' 0 w help
ok 'usage: help, -h and --help exit 0 with the usage text'
expect_rc 'no arguments' 2 env "$BASH" "$W"
[[ $OUTPUT == *Usage:* ]] || fail 'no arguments must print the usage'
expect_rc 'unknown command' 2 w frobnicate
[[ $OUTPUT == *'unknown command'* ]] || fail 'unknown command message'
expect_rc 'unknown tunnels command' 2 w tunnels frobnicate
expect_rc 'unknown plane command' 2 w plane frobnicate
ok 'usage: no arguments and unknown commands exit 2'

# the alias
refused 'missing WRAPT_THREADS_REMOTE_HOST is refused' 'WRAPT_THREADS_REMOTE_HOST is required' env "$BASH" "$W" check
# shellcheck disable=SC2016  # a literal dollar sign is the point
for bad in 'a b' 'a;b' '-oProxyCommand=x' '-bad' 'a/b' '.hidden' 'a$b'; do
    WRAPT_THREADS_REMOTE_HOST=$bad refused "malformed alias '$bad' is refused" 'must be an SSH alias' w check
done

# every ssh call: BatchMode, alias after all options, -F when configured
reset
CFG=$STATE/ssh_config
: > "$CFG"
WRAPT_THREADS_REMOTE_SSH_CONFIG=$CFG w check > /dev/null
WRAPT_THREADS_REMOTE_SSH_CONFIG=$CFG w host-guard > /dev/null
WRAPT_THREADS_REMOTE_SSH_CONFIG=$CFG w provision --yes > /dev/null
[ "$(lines_of "$LOGS/ssh.log")" -eq 4 ] || fail "expected 4 ssh calls: $(cat "$LOGS/ssh.log")"
while IFS= read -r line; do
    [[ $line == "<-o><BatchMode=yes><-F><$CFG><-o><ConnectTimeout=15><testhost><sudo><-n><bash><-s><--><10.209.255.1><"* ]] || fail "ssh call shape: $line"
done < "$LOGS/ssh.log"
ok 'every ssh call: BatchMode=yes, -F config, alias after all options, then sudo -n bash -s --'
reset
w check > /dev/null
contains "$LOGS/ssh.log" '<-o><BatchMode=yes><-o>' 'BatchMode without a config'
if grep -Fq '<-F>' "$LOGS/ssh.log"; then fail '-F without a config'; fi
contains "$LOGS/ssh.log" "<testhost><sudo><-n><bash><-s><--><10.209.255.1><8081,8091><$(sed -n "s/^MIRROR_IMAGE='\(.*\)'$/\1/p" "$W")>" 'check arguments'
cmp -s "$LOGS/ssh.stdin.1" "$DIR/check-isolation.sh" || fail 'check streams check-isolation.sh'
ok 'check: no -F by default; streams check-isolation.sh with address, ports and mirror image'

# provision
reset
expect_rc 'provision declined' 1 w provision <<< n
[ ! -s "$LOGS/ssh.log" ] || fail 'declined provision called ssh'
[[ $OUTPUT == *cancelled* ]] || fail "declined provision message: $OUTPUT"
expect_rc 'provision on closed stdin' 1 w provision < /dev/null
[ ! -s "$LOGS/ssh.log" ] || fail 'provision without an answer called ssh'
ok 'provision without --yes and an answer of n or none: refused, no ssh call'
w provision --yes > /dev/null
[ "$(lines_of "$LOGS/ssh.log")" -eq 2 ] || fail 'provision --yes makes two ssh calls'
[ "$(grep -c -F '<testhost><sudo><-n><bash><-s><--><10.209.255.1><8081,8091>' "$LOGS/ssh.log")" -eq 2 ] || fail 'both calls carry the address and ports'
cmp -s "$LOGS/ssh.stdin.1" "$DIR/provision.sh" || fail 'first call streams provision.sh'
cmp -s "$LOGS/ssh.stdin.2" "$DIR/host-guard.sh" || fail 'second call streams host-guard.sh'
ok 'provision --yes: provision.sh then host-guard.sh, streamed, with address and ports'
reset
w provision <<< y > /dev/null
[ "$(lines_of "$LOGS/ssh.log")" -eq 2 ] || fail 'provision after y makes two ssh calls'
reset
WRAPT_THREADS_REMOTE_PORTS='' w host-guard > /dev/null
contains "$LOGS/ssh.log" "<--><10.209.255.1><''>" 'an empty port list survives ssh as a quoted empty word'
cmp -s "$LOGS/ssh.stdin.1" "$DIR/host-guard.sh" || fail 'host-guard streams host-guard.sh'
ok 'host-guard: empty port list is quoted; provision accepts y'
reset
WRAPT_THREADS_REMOTE_PORTS=08081,9000 w host-guard > /dev/null
contains "$LOGS/ssh.log" '<10.209.255.1><8081,9000>' 'ports are normalised'
ok 'ports are normalised before use'

# validation before any ssh call
reset
WRAPT_THREADS_REMOTE_FORWARD_IP=203.0.113.7 refused 'public forward address is refused' 'private address' w provision --yes
WRAPT_THREADS_REMOTE_FORWARD_IP=10.210.0.5 refused 'Docker-pool forward address is refused' 'Docker pool' w provision --yes
WRAPT_THREADS_REMOTE_FORWARD_IP=10.209.255.256 refused 'octet over 255 is refused' 'IPv4' w check
WRAPT_THREADS_REMOTE_FORWARD_IP=host.example refused 'non-address is refused' 'IPv4' w check
for bad in '8081,,8091' 0 65536 80a '8081,08081'; do
    WRAPT_THREADS_REMOTE_PORTS=$bad refused "invalid ports '$bad' are refused" 'port' w provision --yes
done

# conf check (D8a)
refused_after_conf() {   # like refused, but the conf read is the only ssh call
    local description=$1 text=$2
    shift 2
    expect_rc "$description" 1 "$@"
    [[ $OUTPUT == *"$text"* ]] || fail "$description: expected '$text', got '$OUTPUT'"
    [ "$(lines_of "$LOGS/ssh.log")" -eq 1 ] || fail "$description: more than the conf read: $(cat "$LOGS/ssh.log")"
    contains "$LOGS/ssh.log" '<cat><'"/etc/wrapt/threads-remote.conf"'>' "$description: reads the conf"
    [ ! -f "$LOGS/ssh.count" ] || fail "$description: a tunnel was started"
    ok "$description"
}
reset
refused_after_conf 'tunnels run refuses when the conf is missing' 'Run: dev/threads-remote.sh provision' w tunnels run
reset
FAKE_CONF=$'FORWARD_IP=10.209.255.1\nPORTS=8081' refused_after_conf 'tunnels run refuses when PORTS differ' 'provision --yes' w tunnels run
[[ $OUTPUT == *'tunnels down'* && $OUTPUT == *'tunnels up'* && $OUTPUT == *8081* && $OUTPUT == *8091* ]] || fail "ports message must name both lists and the fix: $OUTPUT"
reset
FAKE_CONF=$'FORWARD_IP=10.209.255.2\nPORTS=8081,8091' refused_after_conf 'tunnels up refuses when FORWARD_IP differs' 'provision --yes' w tunnels up
[[ $OUTPUT == *10.209.255.2* && $OUTPUT == *10.209.255.1* ]] || fail "address message must name both addresses: $OUTPUT"
reset
FAKE_CONF='FORWARD_IP=10.209.255.1' refused_after_conf 'tunnels run refuses an incomplete conf' 'incomplete' w tunnels run

# tunnels run: the loop, its ssh arguments, restarts and cleanup
loop_case() {   # loop_case DESC QUICK_EXITS PORTS_ENV CONF_PORTS PORT...
    local description=$1 quick=$2 ports_env=$3 conf_ports=$4 bg pid line rc calls=0
    shift 4
    reset
    local expected_calls=$(( quick + 1 ))
    FAKE_CONF=$'FORWARD_IP=10.209.255.1\nPORTS='$conf_ports FAKE_SSH_QUICK_EXITS=$quick WRAPT_THREADS_REMOTE_PORTS=$ports_env \
        w tunnels run > "$TMP/run.out" 2>&1 &
    bg=$!
    wait_for "[ -S '$SOCK' ] && [ -f '$STATE/testhost/tunnel.pid' ]" || fail "$description: tunnel did not come up: $(cat "$TMP/run.out")"
    pid=$(cat "$STATE/testhost/tunnel.pid")
    [ "$(cat "$LOGS/ssh.count")" -eq "$expected_calls" ] || fail "$description: expected $expected_calls ssh starts, got $(cat "$LOGS/ssh.count")"
    while IFS= read -r line; do
        case $line in
            *'<-N>'*)
                calls=$((calls + 1))
                [ "$line" = "$(tunnel_args "$@")" ] || fail "$description: ssh arguments differ:
$line
$(tunnel_args "$@")" ;;
        esac
    done < "$LOGS/ssh.log"
    [ "$calls" -eq "$expected_calls" ] || fail "$description: $calls tunnel calls"
    [ "$(stat -c %a "$STATE/testhost" 2>/dev/null || stat -f %Lp "$STATE/testhost")" = 700 ] || fail "$description: state dir must be mode 0700"
    kill -TERM "$pid"
    rc=0
    wait "$bg" || rc=$?
    [ "$rc" -eq 0 ] || fail "$description: loop exit $rc after SIGTERM: $(cat "$TMP/run.out")"
    if alive "$pid"; then fail "$description: loop still alive"; fi
    no_fake_ssh_alive || fail "$description: a fake ssh child is still alive"
    if [ -e "$SOCK" ] || [ -e "$STATE/testhost/tunnel.pid" ]; then fail "$description: socket or PID file left behind"; fi
    ok "$description"
}
loop_case 'tunnels run: default ports, restarted after two quick exits, SIGTERM cleans up' 2 8081,8091 8081,8091 8081 8091
contains "$TMP/run.out" 'reconnecting in' 'the loop logs reconnects'
contains "$TMP/run.out" 'stopping on signal' 'the loop logs the stop'
loop_case 'tunnels run: custom ports 8081,9000' 0 8081,9000 8081,9000 8081 9000
loop_case 'tunnels run: empty port list carries only the socket' 0 '' ''

# a second loop is refused while the first lives (the loop guards its own PID file)
reset
FAKE_CONF=$CONF_OK w tunnels up > /dev/null
pid=$(cat "$STATE/testhost/tunnel.pid")
expect_rc 'second loop' 1 env WRAPT_THREADS_REMOTE_HOST=testhost WRAPT_THREADS_REMOTE_FORWARD_IP=10.209.255.1 WRAPT_THREADS_REMOTE_PORTS=8081,8091 WRAPT_THREADS_REMOTE_STATE_DIR="$STATE" "$BASH" "$DIR/tunnel-loop.sh"
[[ $OUTPUT == *'already running'* ]] || fail "second loop message: $OUTPUT"
alive "$pid" || fail 'the first loop must survive a refused second loop'
w tunnels down > /dev/null
ok 'tunnel-loop.sh refuses to start while a live loop owns the PID file'

# two loops started together: exactly one runs, one ssh, and nothing of the winner is removed
reset
BARRIER=$TMP/start.barrier
rm -f "$BARRIER"
RACE=()
for n in 1 2; do
    env WRAPT_THREADS_REMOTE_HOST=testhost WRAPT_THREADS_REMOTE_FORWARD_IP=10.209.255.1 WRAPT_THREADS_REMOTE_PORTS=8081,8091 \
        WRAPT_THREADS_REMOTE_STATE_DIR="$STATE" WRAPT_THREADS_REMOTE_TEST_START_BARRIER="$BARRIER" \
        "$BASH" "$DIR/tunnel-loop.sh" > "$TMP/race.$n.out" 2>&1 &
    RACE[n]=$!
    BGPIDS="$BGPIDS $!"
done
: > "$BARRIER"
wait_for "! kill -0 ${RACE[1]} 2>/dev/null || ! kill -0 ${RACE[2]} 2>/dev/null" || fail 'neither of two simultaneous loops refused to start'
wait_for "[ -S '$SOCK' ]" || fail "the winning loop did not bring the tunnel up: $(cat "$TMP"/race.*.out)"
sleep 0.3   # a second loop that wrongly survived would show by now
race_alive=0
for n in 1 2; do
    if alive "${RACE[n]}"; then race_alive=$((race_alive + 1)); WINNER=${RACE[n]}; else LOSER=${RACE[n]}; LOSE_N=$n; fi
done
[ "$race_alive" -eq 1 ] || fail "exactly one of two simultaneous loops must stay alive, $race_alive did"
rc=0
wait "$LOSER" || rc=$?
[ "$rc" -ne 0 ] || fail 'the losing loop must exit nonzero'
contains "$TMP/race.$LOSE_N.out" 'already running' 'the losing loop says a loop is already running'
[ "$(grep -c '<-N>' "$LOGS/ssh.log")" -eq 1 ] || fail "exactly one tunnel ssh call expected: $(cat "$LOGS/ssh.log")"
[ "$(lines_of "$LOGS/ssh.pids")" -eq 1 ] || fail 'exactly one fake ssh process expected'
[ "$(cat "$STATE/testhost/tunnel.pid")" = "$WINNER" ] || fail "tunnel.pid must name the live loop $WINNER, has $(cat "$STATE/testhost/tunnel.pid")"
{ [ -S "$SOCK" ] && [ -d "$STATE/testhost/tunnel.lock" ]; } || fail 'the loser must not remove the winner socket or lock'
expect_rc 'down after the race' 0 w tunnels down
if alive "$WINNER"; then fail 'the winning loop must be gone after tunnels down'; fi
no_fake_ssh_alive || fail 'a fake ssh child is still alive after the race and tunnels down'
if [ -e "$SOCK" ] || [ -e "$STATE/testhost/tunnel.pid" ] || [ -e "$STATE/testhost/tunnel.lock" ]; then fail 'socket, PID file or lock left behind after the race'; fi
ok 'two loops started together: one runs with one ssh, the other is refused, tunnels down leaves nothing'

# a stale lock is recovered: owner dead, owner PID reused by an unrelated process, owner never wrote its PID
stale_lock_case() {   # stale_lock_case DESC PID-OR-EMPTY
    local description=$1 recorded=$2 pid
    reset
    mkdir -p "$STATE/testhost/tunnel.lock"
    if [ -n "$recorded" ]; then echo "$recorded" > "$STATE/testhost/tunnel.lock/pid"; fi
    FAKE_CONF=$CONF_OK WRAPT_THREADS_REMOTE_TEST_LOCK_GRACE_TICKS=4 expect_rc "$description: tunnels up" 0 w tunnels up
    pid=$(cat "$STATE/testhost/tunnel.pid")
    [ "$(cat "$STATE/testhost/tunnel.lock/pid")" = "$pid" ] || fail "$description: the lock must name the new loop $pid"
    alive "$pid" || fail "$description: the loop must be running"
    expect_rc "$description: tunnels down" 0 w tunnels down
    if [ -e "$STATE/testhost/tunnel.lock" ] || [ -e "$STATE/testhost/tunnel.pid" ]; then fail "$description: lock or PID file left behind"; fi
    no_fake_ssh_alive || fail "$description: a fake ssh child is still alive"
    ok "$description"
}
sleep 0.1 &
DEAD=$!
wait "$DEAD"
stale_lock_case 'a lock naming a dead PID is recovered' "$DEAD"
sleep 30 &
UNRELATED=$!
BGPIDS="$BGPIDS $UNRELATED"
stale_lock_case 'a lock naming a live unrelated process (reused PID) is recovered' "$UNRELATED"
alive "$UNRELATED" || fail 'recovering a lock killed the unrelated process'
kill "$UNRELATED"
wait "$UNRELATED" 2>/dev/null || true
stale_lock_case 'a lock without a PID file is recovered after the grace period' ''
# tunnels down drops a stale lock but never a live loop's lock
reset
mkdir -p "$STATE/testhost/tunnel.lock"
echo "$DEAD" > "$STATE/testhost/tunnel.lock/pid"
expect_rc 'down with only a stale lock' 0 w tunnels down
[ ! -e "$STATE/testhost/tunnel.lock" ] || fail 'tunnels down must remove a stale lock'
ok 'tunnels down removes a lock whose owner is dead'

# tunnels up / status / down
reset
FAKE_CONF=$CONF_OK expect_rc 'tunnels up' 0 w tunnels up
[[ $OUTPUT == *"unix://$SOCK"* ]] || fail "tunnels up prints the docker host: $OUTPUT"
{ [ -S "$SOCK" ] && [ -f "$STATE/testhost/tunnel.pid" ]; } || fail 'tunnels up leaves a socket and a PID file'
pid=$(cat "$STATE/testhost/tunnel.pid")
alive "$pid" || fail 'the loop must be running after tunnels up'
contains "$LOGS/caffeinate.log" '<-i>' 'caffeinate -i wraps the loop'
contains "$LOGS/caffeinate.log" "tunnel-loop.sh>" 'caffeinate runs the loop'
expect_rc 'status' 0 w tunnels status
[[ $OUTPUT == *"running (PID $pid)"* && $OUTPUT == *'socket: present'* ]] || fail "tunnels status: $OUTPUT"
FAKE_CONF=$CONF_OK expect_rc 'second tunnels up' 1 w tunnels up
[[ $OUTPUT == *'already running'* ]] || fail "second tunnels up message: $OUTPUT"
alive "$pid" || fail 'the first loop must survive a refused second tunnels up'
ok 'tunnels up: background loop under caffeinate -i, PID file, socket, docker host printed; a second up is refused'
expect_rc 'tunnels down' 0 w tunnels down
if alive "$pid"; then fail 'the loop must be gone after tunnels down'; fi
no_fake_ssh_alive || fail 'a fake ssh child is still alive after tunnels down'
if [ -e "$SOCK" ] || [ -e "$STATE/testhost/tunnel.pid" ]; then fail 'tunnels down must remove the socket and the PID file'; fi
ok 'tunnels down: loop and ssh child gone, PID file and socket removed'

# The pairing notice: once, on stderr, stdout unchanged.
NOTICE='The SSH tunnel is being replaced by pairing: pair this host from Admin → Runners → Add a machine. The tunnel keeps working until the next release.'
reset
FAKE_CONF=$CONF_OK w tunnels up > "$TMP/up.out" 2> "$TMP/up.err" || fail "tunnels up for the notice: $(cat "$TMP/up.err")"
[ "$(grep -cF -- "$NOTICE" "$TMP/up.err")" -eq 1 ] || fail "tunnels up must print the pairing notice once on stderr: $(cat "$TMP/up.err")"
if grep -Fq 'SSH tunnel is being replaced' "$TMP/up.out"; then fail 'the notice must stay off stdout'; fi
[ "$(cat "$TMP/up.out")" = "tunnels up: unix://$SOCK" ] || fail "tunnels up stdout changed: $(cat "$TMP/up.out")"
expect_rc 'tunnels down after the notice' 0 w tunnels down
ok 'tunnels up: the pairing notice is printed once on stderr, stdout unchanged'
expect_rc 'down when not running' 0 w tunnels down
[[ $OUTPUT == *'not running'* ]] || fail "down when not running: $OUTPUT"
ok 'tunnels down without a PID file: not running, exit 0'
reset
FAKE_CONF=$CONF_OK WRAPT_THREADS_REMOTE_CAFFEINATE=0 w tunnels up > /dev/null
[ ! -e "$LOGS/caffeinate.log" ] || fail 'CAFFEINATE=0 must not call caffeinate'
w tunnels down > /dev/null
ok 'WRAPT_THREADS_REMOTE_CAFFEINATE=0: the loop starts without caffeinate'
reset
mkdir -p "$STATE/testhost"
sleep 30 &
UNRELATED=$!
echo "$UNRELATED" > "$STATE/testhost/tunnel.pid"
expect_rc 'down with an unrelated PID' 1 w tunnels down
alive "$UNRELATED" || fail 'tunnels down killed an unrelated process'
[[ $OUTPUT == *'not a tunnel loop'* ]] || fail "unrelated PID message: $OUTPUT"
kill "$UNRELATED"
wait "$UNRELATED" 2>/dev/null || true
ok 'tunnels down refuses to kill an unrelated live process named in the PID file'
reset
mkdir -p "$STATE/testhost"
echo 999999 > "$STATE/testhost/tunnel.pid"
expect_rc 'down with a stale PID' 0 w tunnels down
[ ! -e "$STATE/testhost/tunnel.pid" ] || fail 'a stale PID file is removed'
ok 'tunnels down removes a stale PID file'

# launchd
reset
FAKE_LAUNCHCTL_RC=0 FAKE_CONF=$CONF_OK expect_rc 'up under launchd' 1 w tunnels up
[[ $OUTPUT == *launchd* ]] || fail "up under launchd message: $OUTPUT"
[ ! -s "$LOGS/ssh.log" ] || fail 'up under launchd must not call ssh'
FAKE_LAUNCHCTL_RC=0 expect_rc 'down under launchd' 1 w tunnels down
[[ $OUTPUT == *"launchctl bootout gui/$(id -u)/com.harness.threads-remote.testhost"* ]] || fail "down under launchd must print the bootout command: $OUTPUT"
contains "$LOGS/launchctl.log" "<print><gui/$(id -u)/com.harness.threads-remote.testhost>" 'launchctl print is asked about the label'
if grep -Fq '<bootout>' "$LOGS/launchctl.log" || grep -Fq '<bootstrap>' "$LOGS/launchctl.log"; then fail 'the script must never bootstrap or bootout'; fi
ok 'launchd: up and down refuse while the agent is loaded; down prints launchctl bootout; the script never loads or unloads'

# paths
reset
LONG=$STATE/$(printf 'x%.0s' $(seq 1 100))
WRAPT_THREADS_REMOTE_STATE_DIR=$LONG refused 'an over-long state directory is refused' '100-byte' w docker-host
WRAPT_THREADS_REMOTE_STATE_DIR=relative refused 'a relative state directory is refused' 'absolute' w docker-host

# plist
reset
w tunnels plist > "$TMP/agent.plist"
for want in com.harness.threads-remote.testhost "$ROOT/dev/threads-remote.sh" '<string>testhost</string>' '<string>tunnels</string>' '<string>run</string>' \
    /usr/bin/caffeinate '<string>-i</string>' "<string>$BASH</string>" RunAtLoad KeepAlive "$STATE/testhost/tunnel.log" \
    WRAPT_THREADS_REMOTE_PORTS '<string>8081,8091</string>' 'launchctl bootstrap gui/'; do
    contains "$TMP/agent.plist" "$want" "plist contains $want"
done
if command -v plutil >/dev/null 2>&1; then plutil -lint "$TMP/agent.plist" > /dev/null || fail 'plutil -lint on the plist'; fi
WRAPT_THREADS_REMOTE_CAFFEINATE=0 WRAPT_THREADS_REMOTE_PORTS='' WRAPT_THREADS_REMOTE_SSH_CONFIG='/tmp/a&b<c>.conf' w tunnels plist > "$TMP/agent2.plist"
if grep -F '/usr/bin/caffeinate' "$TMP/agent2.plist" | grep -Fq '<string>'; then fail 'CAFFEINATE=0 must drop caffeinate from ProgramArguments'; fi
contains "$TMP/agent2.plist" '/tmp/a&amp;b&lt;c&gt;.conf' 'plist values are XML-escaped'
if command -v plutil >/dev/null 2>&1; then plutil -lint "$TMP/agent2.plist" > /dev/null || fail 'plutil -lint on the escaped plist'; fi
ok 'tunnels plist: label, repository, alias, run, caffeinate, RunAtLoad, KeepAlive; XML-escaped; plutil -lint'

# docker-host, docker-env, sandbox-env
[ "$(w docker-host)" = "unix://$SOCK" ] || fail 'docker-host'
[ "$(w docker-env)" = "export DOCKER_HOST=unix://$SOCK" ] || fail 'docker-env'
[ "$(w sandbox-env)" = "export WRAPT_SANDBOX_DOCKER_HOST=unix://$SOCK
export WRAPT_SANDBOX_GUEST_CORE_HOST=10.209.255.1" ] || fail 'sandbox-env'
[ "$(WRAPT_THREADS_REMOTE_FORWARD_IP=192.168.7.7 w sandbox-env | tail -n 1)" = 'export WRAPT_SANDBOX_GUEST_CORE_HOST=192.168.7.7' ] || fail 'sandbox-env forward address'
ok 'docker-host, docker-env and sandbox-env outputs'

# plane, through the forwarded socket only (the caller's Desktop settings must not leak in)
export DOCKER_CONTEXT=desktop-linux DOCKER_HOST=unix:///nonexistent/mac.sock
reset
refused 'plane up without the socket is refused' 'tunnels up' w plane up
mkdir -p "$STATE/testhost"
mksock "$SOCK"
expect_rc 'plane up' 0 w plane up
VM_MIRROR=$(sed -n "s/^MIRROR_IMAGE='\(.*\)'$/\1/p" "$ROOT/dev/threads-vm.sh")
MY_MIRROR=$(sed -n "s/^MIRROR_IMAGE='\(.*\)'$/\1/p" "$W")
{ [ -n "$VM_MIRROR" ] && [ "$VM_MIRROR" = "$MY_MIRROR" ]; } || fail 'MIRROR_IMAGE must equal the one in dev/threads-vm.sh'
[ "$(lines_of "$LOGS/docker.log")" -gt 5 ] || fail 'plane up should call docker several times'
all_docker_on_socket || fail 'every docker call must use the forwarded socket and no DOCKER_CONTEXT'
contains "$LOGS/docker.log" "<run><--detach><--name><workplace-mirror>" 'mirror run'
contains "$LOGS/docker.log" "<--volume><workplace-mirror-data:/var/lib/registry><--network><name=harness-plane-out,gw-priority=10><$VM_MIRROR>" 'mirror image and volume'
contains "$LOGS/docker.log" '<network><create><--driver><bridge><--opt><com.docker.network.bridge.name=harness-plane0>' 'plane network on bridge harness-plane0'
contains "$LOGS/docker.log" '<--name><workplace-tunnel>' 'relay run'
contains "$LOGS/docker.log" '<--add-host><host.lima.internal:10.209.255.1>' 'relay host entry maps to the forward address'
contains "$LOGS/docker.log" '<--network-alias><tunnel.sb.wrapt.example>' 'relay network alias'
ok 'plane up: forwarded socket only, DOCKER_CONTEXT cleared, mirror pinned like the VM, relay with the forward address'
reset
mkdir -p "$STATE/testhost"
mksock "$SOCK"
WRAPT_THREADS_REMOTE_DOMAIN=lab.example w plane up > /dev/null
contains "$LOGS/docker.log" '<--network-alias><tunnel.lab.example>' 'relay alias follows the configured domain'
reset
mkdir -p "$STATE/testhost"
mksock "$SOCK"
FAKE_EXISTS=1 w plane down --purge > /dev/null
contains "$LOGS/docker.log" '<rm><--force><--volumes><workplace-tunnel>' 'plane down removes the relay'
contains "$LOGS/docker.log" '<rm><--force><--volumes><workplace-mirror>' 'plane down removes the mirror'
contains "$LOGS/docker.log" '<network><rm><harness-plane-out>' 'plane down removes the network'
contains "$LOGS/docker.log" '<volume><rm><workplace-mirror-data>' 'plane down --purge removes the volume'
all_docker_on_socket || fail 'plane down used something other than the forwarded socket'
rm -f "${LOGS:?}/docker.log"
FAKE_EXISTS=1 w plane down > /dev/null
if grep -Fq '<volume><rm>' "$LOGS/docker.log"; then fail 'plane down without --purge keeps the cache volume'; fi
ok 'plane down removes relay, mirror and network; --purge also the volume'

# image build: platform from the remote daemon, guard image = mirror image
reset
mkdir -p "$STATE/testhost"
mksock "$SOCK"
FAKE_DAEMON_ARCH=x86_64 expect_rc 'image build x86_64' 0 w image build
contains "$LOGS/docker.log" '<build><--platform><linux/amd64>' 'amd64 build'
contains "$LOGS/docker.log" "<run><--rm><--pull=never><$VM_MIRROR><df>" 'guard image equals the mirror image'
if grep -F '<build>' "$LOGS/docker.log" | grep -Fvq "DH=unix://$SOCK CTX=unset "; then fail 'build must use the forwarded socket'; fi
rm -f "${LOGS:?}/docker.log"
FAKE_DAEMON_ARCH=aarch64 expect_rc 'image build aarch64' 0 w image build
contains "$LOGS/docker.log" '<build><--platform><linux/arm64>' 'arm64 build'
rm -f "${LOGS:?}/docker.log"
FAKE_DAEMON_ARCH=s390x expect_rc 'image build s390x' 1 w image build
[[ $OUTPUT == *unsupported* ]] || fail "s390x message: $OUTPUT"
if grep -Fq '<build>' "$LOGS/docker.log"; then fail 'an unsupported architecture must not build'; fi
ok 'image build: linux/amd64 for x86_64, linux/arm64 for aarch64, others refused; guard image is the mirror image'
rm -f "${LOGS:?}/docker.log"
FAKE_EXISTS=1 w image promote 2026.10.28 > /dev/null
contains "$LOGS/docker.log" '<tag><wrapt-thread:2026.10.28><wrapt-thread:stable>' 'promote tags stable'
ok 'image promote: runs promote.sh against the forwarded socket'

# image load
reset
mkdir -p "$STATE/testhost"
mksock "$SOCK"
FAKE_DAEMON_ARCH=x86_64 FAKE_IMAGE_ARCH=arm64 expect_rc 'load arm64 into x86_64' 1 w image load wrapt-thread:canary
[[ $OUTPUT == *arm64* && $OUTPUT == *amd64* ]] || fail "arch mismatch message: $OUTPUT"
if grep -Fq '<save>' "$LOGS/docker.log"; then fail 'an architecture mismatch must not stream'; fi
FAKE_DAEMON_ARCH=x86_64 FAKE_IMAGE_ARCH=amd64 FAKE_IMAGE_SIZE=6000000000 expect_rc 'load over 5 GB' 1 w image load wrapt-thread:canary
[[ $OUTPUT == *'--yes'* ]] || fail "5 GB message: $OUTPUT"
if grep -Fq '<save>' "$LOGS/docker.log"; then fail 'an image over 5 GB must not stream without --yes'; fi
FAKE_DAEMON_ARCH=x86_64 FAKE_IMAGE_ARCH=amd64 FAKE_IMAGE_SIZE=6000000000 expect_rc 'load over 5 GB with --yes' 0 w image load wrapt-thread:canary --yes
contains "$LOGS/docker.log" 'DH=unset CTX=unset PIDFILE=no ARGS=<--context><default><save><wrapt-thread:canary>' 'save runs in the default context'
contains "$LOGS/docker.log" "DH=unix://$SOCK CTX=unset PIDFILE=no ARGS=<load>" 'load runs on the forwarded socket'
contains "$LOGS/docker.load" TARBALL 'the saved stream reaches docker load'
ok 'image load: refuses an arm64 image for an x86_64 daemon, asks --yes above 5 GB, streams save into load'

# status
reset
expect_rc 'status' 0 w status
[[ $OUTPUT == *'tunnels: not running'* ]] || fail "status: $OUTPUT"
ok 'status: reports tunnels not running'

# down --plane: the plane goes first, while the tunnels still run
reset
FAKE_CONF=$CONF_OK w tunnels up > /dev/null
pid=$(cat "$STATE/testhost/tunnel.pid")
FAKE_PIDFILE=$STATE/testhost/tunnel.pid FAKE_EXISTS=1 expect_rc 'down --plane' 0 w down --plane
[ "$(lines_of "$LOGS/docker.log")" -gt 3 ] || fail 'down --plane should call docker'
if grep -Fvq 'PIDFILE=yes' "$LOGS/docker.log"; then fail 'every docker call of down --plane must happen while the tunnels still run'; fi
if alive "$pid"; then fail 'down --plane must stop the tunnels afterwards'; fi
[ ! -e "$SOCK" ] || fail 'down --plane removes the socket'
ok 'down --plane: plane removed before the tunnels stop, then the tunnels stop'
unset DOCKER_CONTEXT DOCKER_HOST

echo "$PASSED checks passed"
