#!/usr/bin/env bash
# Runs as root on the remote threads host, streamed over ssh (sudo -n bash -s -- ARGS); never on the Mac.
#   check-isolation.sh FORWARD_IP PORTS MIRROR_IMAGE
# MIRROR_IMAGE is the alpine-based plane mirror image; its busybox sleep keeps the probe container alive.
set -euo pipefail
FAILED=0
fail() { echo "FAIL $*"; FAILED=1; }
die() { echo "error: $*" >&2; exit 1; }
[ "$#" -eq 3 ] || die 'usage: check-isolation.sh FORWARD_IP PORTS MIRROR_IMAGE'
FORWARD_IP=$1
ALLOWED_PORTS=$2
MIRROR_IMAGE=$3

# The same validation as provision.sh; each script is self-contained.
OCTET='(0|[1-9][0-9]{0,2})'
[[ $FORWARD_IP =~ ^$OCTET(\.$OCTET){3}$ ]] || die 'forward address must be a dotted IPv4 address'
IFS=. read -r -a OCTETS <<< "$FORWARD_IP"
for octet in "${OCTETS[@]}"; do
    (( octet <= 255 )) || die 'forward address must be a dotted IPv4 address'
done
if (( OCTETS[0] == 10 )); then
    (( OCTETS[1] != 210 )) || die 'forward address must be outside Docker pool 10.210.0.0/16'
elif (( OCTETS[0] == 172 && OCTETS[1] >= 16 && OCTETS[1] <= 31 )) || (( OCTETS[0] == 192 && OCTETS[1] == 168 )); then
    :
else
    die 'forward address must be a private address in 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16'
fi
PORTS=()
if [ -n "$ALLOWED_PORTS" ]; then
    [[ $ALLOWED_PORTS =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a VALUES <<< "$ALLOWED_PORTS"
    for port in "${VALUES[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
        port=$((10#$port))
        for seen in ${PORTS[@]+"${PORTS[@]}"}; do
            [ "$seen" != "$port" ] || die "duplicate port $port"
        done
        PORTS+=("$port")
    done
fi
[ "$EUID" -eq 0 ] || die 'check must run as root on the threads host'
NORMALIZED_LIST=''
for port in ${PORTS[@]+"${PORTS[@]}"}; do NORMALIZED_LIST+="${NORMALIZED_LIST:+,}$port"; done

# The positional arguments belong to the inner Bash TCP probe.
# shellcheck disable=SC2016
TCP_PROBE='exec 3<>/dev/tcp/$1/$2'

# Docker daemon identity and exposure.
if LABELS=$(docker info --format '{{range .Labels}}{{println .}}{{end}}') && \
        grep -Fxq 'harness.threads-vm=true' <<< "$LABELS"; then
    echo 'ok   Docker daemon has harness.threads-vm=true'
else
    fail 'Docker daemon must have harness.threads-vm=true'
fi
if LISTENERS=$(ss -Hltnp 2>/dev/null) && ! grep -Eq 'users:\(\("dockerd"' <<< "$LISTENERS"; then
    echo 'ok   dockerd has no TCP listener'
else
    fail 'dockerd listens on TCP (or ss could not run)'
fi
if UNIT=$(systemctl cat docker.service) && ! grep -Eq 'tcp://|-H[ =]*tcp' <<< "$UNIT"; then
    echo 'ok   docker.service (with drop-ins) has no tcp:// host'
else
    fail 'docker.service mentions a TCP host'
fi
if [ -f /etc/docker/daemon.json ] && ! grep -Fq '"hosts"' /etc/docker/daemon.json; then
    echo 'ok   daemon.json has no hosts key'
else
    fail 'daemon.json must exist and have no hosts key'
fi

# Managed containers must not bind-mount host paths.
BIND=()
if MANAGED=$(docker ps --filter label=harness.managed=true --format '{{.ID}}'); then
    for id in $MANAGED; do
        if MOUNTS=$(docker inspect --format '{{range .Mounts}}{{.Type}} {{end}}' "$id") && [[ " $MOUNTS" == *' bind '* ]]; then
            BIND+=("$id")
        fi
    done
    if [ "${#BIND[@]}" -eq 0 ]; then
        echo 'ok   no running harness.managed container has a bind mount'
    else
        fail "managed containers with bind mounts: ${BIND[*]}"
    fi
else
    fail 'could not list managed containers'
fi

if [ -e /Users ] || [ -L /Users ]; then
    fail '/Users is visible on the host'
else
    echo 'ok   /Users is absent'
fi

# Forward address, services, firewall and sshd.
if ip -o -4 addr show dev harness-fwd0 2>/dev/null | grep -Eq "inet $FORWARD_IP/32( |$)"; then
    echo "ok   harness-fwd0 carries $FORWARD_IP/32"
else
    fail "harness-fwd0 must carry $FORWARD_IP/32; run dev/threads-remote.sh provision"
fi
for service in wrapt-forward-address.service wrapt-host-guard.service; do
    if systemctl is-enabled --quiet "$service" && systemctl is-active --quiet "$service"; then
        echo "ok   $service is enabled and active"
    else
        fail "$service must be enabled and active; run dev/threads-remote.sh provision and host-guard"
    fi
done
if nft list table inet wrapt_host_guard >/dev/null 2>&1; then
    echo 'ok   host guard table is loaded'
else
    fail 'host guard table inet wrapt_host_guard is not loaded'
fi
if UFW=$(ufw status verbose 2>/dev/null) && grep -Fq 'Status: active' <<< "$UFW" && grep -Eq 'Default: deny \(incoming\)' <<< "$UFW"; then
    echo 'ok   ufw is active and denies incoming'
else
    fail 'ufw must be active with default deny incoming'
fi
if SSHD=$(sshd -T 2>/dev/null | tr '[:upper:]' '[:lower:]'); then
    if grep -Fxq 'gatewayports clientspecified' <<< "$SSHD"; then
        echo 'ok   sshd gatewayports is clientspecified'
    else
        fail 'sshd gatewayports must be clientspecified'
    fi
    EXPECTED=''
    for port in ${PORTS[@]+"${PORTS[@]}"}; do EXPECTED+="${EXPECTED:+ }$FORWARD_IP:$port"; done
    if [ "$(grep '^permitlisten ' <<< "$SSHD" || true)" = "permitlisten ${EXPECTED:-none}" ]; then
        echo "ok   sshd permitlisten is ${EXPECTED:-none}"
    else
        fail "sshd permitlisten must be exactly: ${EXPECTED:-none}"
    fi
else
    fail 'sshd -T could not run'
fi
if [ -f /etc/wrapt/threads-remote.conf ] && \
        [ "$(cat /etc/wrapt/threads-remote.conf)" = "$(printf 'FORWARD_IP=%s\nPORTS=%s' "$FORWARD_IP" "$NORMALIZED_LIST")" ]; then
    echo 'ok   /etc/wrapt/threads-remote.conf matches the configured address and ports'
else
    fail '/etc/wrapt/threads-remote.conf does not match the configured address and ports; run provision'
fi

# Probes from a temporary container on a bridge the guard treats as a thread bridge (hth-*).
PROBE_NET=wrapt-check-$$
PROBE_CONTAINER=wrapt-check-$$
# shellcheck disable=SC2317,SC2329  # runs from the EXIT trap (SC2317 on shellcheck < 0.10)
cleanup() {
    docker rm -f "$PROBE_CONTAINER" >/dev/null 2>&1 || true
    docker network rm "$PROBE_NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM

probe() { # PID HOST PORT; returns the probe exit status (0 connected, 1 refused, 124 timed out)
    local rc=0
    nsenter -t "$1" -n timeout 3 bash -c "$TCP_PROBE" bash "$2" "$3" >/dev/null 2>&1 || rc=$?
    return "$rc"
}

if docker network create --driver bridge -o com.docker.network.bridge.name=hth-check --label harness.kind=check "$PROBE_NET" >/dev/null && \
        docker run -d --rm --name "$PROBE_CONTAINER" --network "$PROBE_NET" --label harness.kind=check --entrypoint sleep "$MIRROR_IMAGE" 300 >/dev/null && \
        PID=$(docker inspect --format '{{.State.Pid}}' "$PROBE_CONTAINER") && [[ $PID =~ ^[1-9][0-9]*$ ]]; then
    for port in ${PORTS[@]+"${PORTS[@]}"}; do
        result=0
        probe "$PID" "$FORWARD_IP" "$port" || result=$?
        case $result in
            0|1) echo "ok   thread bridge reaches $FORWARD_IP:$port (connected or refused)" ;;
            124) fail "thread bridge is filtered from $FORWARD_IP:$port; run dev/threads-remote.sh host-guard" ;;
            *) fail "TCP probe for $FORWARD_IP:$port could not run (exit $result)" ;;
        esac
    done
    # The host's own global addresses, except the forward address and Docker bridges.
    HOST_ADDRESSES=()
    while IFS= read -r line; do
        read -r -a fields <<< "$line"
        dev=${fields[1]-}
        dev=${dev%%@*}
        case $dev in harness-fwd0|docker0|br-*|hth-*|harness-plane0|veth*) continue ;; esac
        for ((i=0; i<${#fields[@]}; i++)); do
            if [ "${fields[i]}" = inet ]; then HOST_ADDRESSES+=("${fields[i+1]%%/*}"); break; fi
        done
    done < <(ip -o -4 addr show scope global)
    for target in "$FORWARD_IP" ${HOST_ADDRESSES[@]+"${HOST_ADDRESSES[@]}"}; do
        result=0
        probe "$PID" "$target" 22 || result=$?
        case $result in
            124) echo "ok   thread bridge cannot reach $target:22 (filtered)" ;;
            0|1) fail "thread bridge reached $target:22 (exit $result)" ;;
            *) fail "TCP probe for $target:22 could not run (exit $result)" ;;
        esac
    done
    result=0
    probe "$PID" 169.254.169.254 80 || result=$?
    case $result in
        0) fail 'thread bridge reached the metadata service 169.254.169.254:80' ;;
        1|124) echo 'ok   thread bridge cannot reach the metadata service' ;;
        *) fail "TCP probe for the metadata service could not run (exit $result)" ;;
    esac
else
    fail 'could not start the probe container; is the mirror image present and the hth-check bridge free?'
fi
exit "$FAILED"
