#!/usr/bin/env bash
# Runs inside the threads VM, streamed over limactl shell; never on the Mac.
set -euo pipefail
FAILED=0
fail() { echo "FAIL $*"; FAILED=1; }
[ "$#" -eq 2 ] || { fail 'check needs the Mac listener port and allowed plane/thread ports'; exit 1; }
LISTENER_PORT=$1
ALLOWED_PORTS=$2
# The positional arguments belong to the inner Bash TCP probe.
# shellcheck disable=SC2016
TCP_PROBE='exec 3<>/dev/tcp/$1/$2'

# Match whole filesystem types: fusectl is a kernel control mount, not a share.
BAD_MOUNTS=()
if FSTYPES=$(findmnt --noheadings --raw --output FSTYPE) && [ -n "$FSTYPES" ]; then
    while IFS= read -r fstype; do
        case $fstype in
            virtiofs|9p|fuse.sshfs|nfs|nfs4) BAD_MOUNTS+=("$fstype") ;;
        esac
    done <<< "$FSTYPES"
    if [ "${#BAD_MOUNTS[@]}" -eq 0 ]; then
        echo 'ok   no host-share filesystem mounts'
    else
        fail "host-share filesystem mounts: ${BAD_MOUNTS[*]}"
    fi
else
    fail 'could not inspect filesystem mounts'
fi

# Bound devices are symlinks beside bind/unbind/uevent; module is not a device.
BAD_DEVICES=()
for driver in /sys/bus/virtio/drivers/virtio_fs /sys/bus/virtio/drivers/9pnet_virtio; do
    for device in "$driver"/*; do
        if [ -L "$device" ] && [ "${device##*/}" != module ]; then
            BAD_DEVICES+=("$device")
        fi
    done
done
if [ "${#BAD_DEVICES[@]}" -eq 0 ]; then
    echo 'ok   no devices bound to virtio_fs or 9pnet_virtio'
else
    fail "host-share devices bound: ${BAD_DEVICES[*]}"
fi

if [ -e /Users ] || [ -L /Users ]; then
    fail '/Users is visible in the VM'
else
    echo 'ok   /Users is absent'
fi

if LABELS=$(docker info --format '{{range .Labels}}{{println .}}{{end}}') && \
        grep -Fxq 'harness.threads-vm=true' <<< "$LABELS"; then
    echo 'ok   Docker daemon has harness.threads-vm=true'
else
    fail 'Docker daemon must have harness.threads-vm=true'
fi

if nft list table inet wrapt_host_guard >/dev/null 2>&1 && \
        systemctl is-enabled --quiet wrapt-host-guard.service && \
        systemctl is-active --quiet wrapt-host-guard.service; then
    echo 'ok   host guard is loaded, enabled and active'
else
    fail 'host guard must be loaded, enabled and active; run dev/threads-vm.sh host-guard'
fi

if HOST_IP=$(getent ahostsv4 host.lima.internal | awk 'NR == 1 { print $1 }') && \
        [[ $HOST_IP =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]]; then
    if timeout 3 bash -c "$TCP_PROBE" bash "$HOST_IP" "$LISTENER_PORT" >/dev/null 2>&1; then
        fail 'VM reached the Mac isolation listener'
    else
        result=$?
        case $result in
            1|124) echo 'ok   VM cannot reach the Mac isolation listener' ;;
            *) fail "VM TCP probe could not run (exit $result)" ;;
        esac
    fi
    MIRROR=$(docker inspect --format '{{.State.Running}} {{.State.Pid}}' workplace-mirror 2>/dev/null) || MIRROR=''
    read -r MIRROR_RUNNING MIRROR_PID <<< "$MIRROR"
    if [ "$MIRROR_RUNNING" = true ] && [[ $MIRROR_PID =~ ^[1-9][0-9]*$ ]]; then
        if nsenter -t "$MIRROR_PID" -n timeout 3 bash -c "$TCP_PROBE" bash "$HOST_IP" "$LISTENER_PORT" >/dev/null 2>&1; then
            fail 'plane reached the Mac isolation listener'
        else
            result=$?
            case $result in
                1|124) echo 'ok   plane cannot reach the Mac isolation listener' ;;
                *) fail "plane TCP probe could not run (exit $result)" ;;
            esac
        fi
        if [ -n "$ALLOWED_PORTS" ]; then
            IFS=, read -r -a PORTS <<< "$ALLOWED_PORTS"
            for port in "${PORTS[@]}"; do
                if nsenter -t "$MIRROR_PID" -n timeout 3 bash -c "$TCP_PROBE" bash "$HOST_IP" "$port" >/dev/null 2>&1; then
                    result=0
                else
                    result=$?
                fi
                case $result in
                    0|1) echo "ok   plane Mac TCP port $port is not filtered (connected or refused)" ;;
                    124) fail "plane Mac TCP port $port is filtered; run dev/threads-vm.sh host-guard" ;;
                    *) fail "plane TCP probe for port $port could not run (exit $result)" ;;
                esac
            done
        fi
    else
        echo 'ok   plane probes skipped because the plane is not up'
    fi
else
    fail 'could not resolve host.lima.internal to IPv4 for TCP isolation probes'
fi

# A thread's own bridge: the VM's gateway address (Lima's sshd on port 22) must be filtered
# by the guard's input chain. The probe container is temporary, on an hth-* bridge.
PROBE_NET=wrapt-check-$$
PROBE_CONTAINER=wrapt-check-$$
# shellcheck disable=SC2317,SC2329  # runs from the EXIT trap
cleanup() {
    docker rm -f "$PROBE_CONTAINER" >/dev/null 2>&1 || true
    docker network rm "$PROBE_NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM
MIRROR_IMAGE=$(docker inspect --format '{{.Config.Image}}' workplace-mirror 2>/dev/null) || MIRROR_IMAGE=''
if [ -z "$MIRROR_IMAGE" ]; then
    echo 'ok   thread-bridge gateway probe skipped because the plane is not up'
elif docker network create --driver bridge -o com.docker.network.bridge.name=hth-check --label harness.kind=check "$PROBE_NET" >/dev/null && \
        GATEWAY=$(docker network inspect --format '{{(index .IPAM.Config 0).Gateway}}' "$PROBE_NET") && \
        [[ $GATEWAY =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] && \
        docker run -d --rm --name "$PROBE_CONTAINER" --network "$PROBE_NET" --label harness.kind=check --entrypoint sleep "$MIRROR_IMAGE" 300 >/dev/null && \
        PROBE_PID=$(docker inspect --format '{{.State.Pid}}' "$PROBE_CONTAINER") && [[ $PROBE_PID =~ ^[1-9][0-9]*$ ]]; then
    result=0
    nsenter -t "$PROBE_PID" -n timeout 3 bash -c "$TCP_PROBE" bash "$GATEWAY" 22 >/dev/null 2>&1 || result=$?
    case $result in
        124) echo "ok   thread bridge cannot reach $GATEWAY:22 (filtered)" ;;
        0|1) fail "thread bridge reached $GATEWAY:22 (exit $result)" ;;
        *) fail "TCP probe for $GATEWAY:22 could not run (exit $result)" ;;
    esac
else
    fail 'could not start the thread-bridge probe container; is the hth-check bridge free?'
fi
exit "$FAILED"
