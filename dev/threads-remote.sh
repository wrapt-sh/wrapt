#!/usr/bin/env bash
# Thread sandboxes on a remote x86 Linux host, driven from the Mac over one SSH alias (plan D7-D11, ADR-0092).
# The Mac-side counterpart of dev/threads-vm.sh. Remote scripts live in dev/threads-remote/.
# Must work under macOS /bin/bash 3.2 as well as bash 5.
set -euo pipefail

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=dev/lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

usage() {
    cat <<'USAGE'
Usage: dev/threads-remote.sh COMMAND [OPTIONS]
  provision [--yes]                Install Docker, sshd limits, ufw and the guard on the host, then the guard
  host-guard                       Re-apply the host guard (nftables) on the host
  check                            Check the host's isolation (runs on the host)
  tunnels [up]                     Start the SSH tunnels in the background (socket and reverse ports)
  tunnels run                      Run the tunnel loop in the foreground (for launchd)
  tunnels down | status            Stop the background tunnels / show them
  tunnels plist                    Print a launchd agent to keep the tunnels running
  docker-host | docker-env         Print the forwarded Docker socket URL / export DOCKER_HOST=...
  sandbox-env                      Print exports for the local sandbox provider
  plane [up]                       Start the plane: network, image mirror and console relay
  plane down [--purge]             Remove the plane; --purge also deletes the mirror cache
  image build                      Build the thread image on the host (platform from the host's daemon)
  image promote VERSION            Tag a built image version as stable on the host
  image load TAG [--yes]           Stream a local image to the host (architectures must match)
  status                           Show tunnels, daemon, plane and host state
  down [--plane]                   Stop the tunnels (with --plane, remove the plane first)

Environment:
  WRAPT_THREADS_REMOTE_HOST          SSH alias of the host (required); a name from your ssh config
  WRAPT_THREADS_REMOTE_SSH_CONFIG    ssh config file, passed as ssh -F (default: none)
  WRAPT_THREADS_REMOTE_FORWARD_IP    private address on the host for reverse ports (default 10.209.255.1)
  WRAPT_THREADS_REMOTE_PORTS         reverse TCP ports, comma-separated, may be empty (default 8081,8091)
  WRAPT_THREADS_REMOTE_STATE_DIR     state directory (default $HOME/.workplace/threads-remote)
  WRAPT_THREADS_REMOTE_DOMAIN        sandbox domain; relay alias tunnel.<domain> (default sb.wrapt.example)
  WRAPT_THREADS_REMOTE_CAFFEINATE    1 (default) keeps the Mac awake while the background tunnels run; 0 turns it off
Every ssh call uses BatchMode=yes. Nothing is installed on the Mac; launchd is never loaded by this script.
USAGE
}
die() { echo "error: $*" >&2; exit 1; }
usage_error() { echo "error: $*" >&2; usage >&2; exit 2; }
no_arguments() { [ "$#" -eq 0 ] || usage_error "unexpected argument: $1"; }

[ "$#" -gt 0 ] || { usage >&2; exit 2; }
COMMAND=$1
shift
case $COMMAND in
    -h|--help|help) usage; exit 0 ;;
    provision|host-guard|check|tunnels|docker-host|docker-env|sandbox-env|plane|image|status|down) ;;
    *) usage_error "unknown command: $COMMAND" ;;
esac

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
DIR=$ROOT/dev/threads-remote
OCTET='(0|[1-9][0-9]{0,2})'
# Docker Hub's registry:3 manifest index, fetched and SHA-256 verified 2026-10-25.
# The index includes linux/arm64; no moving tag is used to start the mirror.
MIRROR_IMAGE='registry:3@sha256:01cd312e67026f06f5d89c3e133a4a9adc7cb9eeb9b1194e0b2954dfd770efd2'
CONF_FILE=/etc/wrapt/threads-remote.conf

# Same rules as dev/threads-remote/provision.sh.
validate_forward_ip() {
    local ip=$1 octet
    local -a o
    [[ $ip =~ ^$OCTET(\.$OCTET){3}$ ]] || die 'forward address must be a dotted IPv4 address'
    IFS=. read -r -a o <<< "$ip"
    for octet in "${o[@]}"; do
        (( octet <= 255 )) || die 'forward address must be a dotted IPv4 address'
    done
    if (( o[0] == 10 )); then
        (( o[1] != 210 )) || die 'forward address must be outside Docker pool 10.210.0.0/16'
    elif (( o[0] == 172 && o[1] >= 16 && o[1] <= 31 )) || (( o[0] == 192 && o[1] == 168 )); then
        :
    else
        die 'forward address must be a private address in 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16'
    fi
}
# Sets PORTS (leading zeros stripped, duplicates rejected).
validate_ports() {
    local port seen
    local -a values
    PORTS=''
    [ -n "$1" ] || return 0
    [[ $1 =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a values <<< "$1"
    for port in "${values[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
        port=$((10#$port))
        for seen in ${PORT_LIST[@]+"${PORT_LIST[@]}"}; do
            [ "$seen" != "$port" ] || die "duplicate port $port"
        done
        PORT_LIST+=("$port")
        PORTS="${PORTS:+$PORTS,}$port"
    done
}

ALIAS=${WRAPT_THREADS_REMOTE_HOST-}
[ -n "$ALIAS" ] || die 'WRAPT_THREADS_REMOTE_HOST is required: the SSH alias of the threads host'
[[ $ALIAS =~ ^[A-Za-z0-9][A-Za-z0-9_.-]*$ ]] || die 'WRAPT_THREADS_REMOTE_HOST must be an SSH alias: letters, digits, dot, underscore and dash, not starting with a dash'
SSH_CONFIG=${WRAPT_THREADS_REMOTE_SSH_CONFIG-}
FORWARD_IP=${WRAPT_THREADS_REMOTE_FORWARD_IP:-10.209.255.1}
validate_forward_ip "$FORWARD_IP"
PORT_LIST=()
validate_ports "${WRAPT_THREADS_REMOTE_PORTS-8081,8091}"
STATE_ROOT=${WRAPT_THREADS_REMOTE_STATE_DIR:-${HOME:-}/.workplace/threads-remote}
case $STATE_ROOT in /*) ;; *) die 'WRAPT_THREADS_REMOTE_STATE_DIR must be an absolute path' ;; esac
DOMAIN=${WRAPT_THREADS_REMOTE_DOMAIN:-sb.wrapt.example}
[[ $DOMAIN =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]] || die 'WRAPT_THREADS_REMOTE_DOMAIN must be a DNS name'
CAFFEINATE=${WRAPT_THREADS_REMOTE_CAFFEINATE:-1}
case $CAFFEINATE in 0|1) ;; *) die 'WRAPT_THREADS_REMOTE_CAFFEINATE must be 0 or 1' ;; esac
# Test-only (not for normal use): another caffeinate binary, and shorter waits in seconds.
CAFFEINATE_BIN=${WRAPT_THREADS_REMOTE_TEST_CAFFEINATE_BIN:-/usr/bin/caffeinate}
WAIT_UP=${WRAPT_THREADS_REMOTE_TEST_WAIT_UP:-30}
WAIT_DOWN=${WRAPT_THREADS_REMOTE_TEST_WAIT_DOWN:-15}

STATE_DIR=$STATE_ROOT/$ALIAS
SOCKET=$STATE_DIR/docker.sock
PIDFILE=$STATE_DIR/tunnel.pid
LOCK=$STATE_DIR/tunnel.lock
LOG=$STATE_DIR/tunnel.log
LABEL=com.harness.threads-remote.$ALIAS
SOCKET_URL=unix://$SOCKET

need_socket_path() {
    [ "${#SOCKET}" -le 100 ] || die "the socket path is ${#SOCKET} bytes, over the 100-byte limit: $SOCKET. Set a shorter WRAPT_THREADS_REMOTE_STATE_DIR"
}

SSH_CFG=()
if [ -n "$SSH_CONFIG" ]; then SSH_CFG=(-F "$SSH_CONFIG"); fi
ssh_run() {
    ssh -o BatchMode=yes ${SSH_CFG[@]+"${SSH_CFG[@]}"} -o ConnectTimeout=15 "$ALIAS" "$@"
}
# Arguments are validated addresses, ports and a pinned image: words of these characters reach the
# remote shell unchanged and the empty word (no ports) is sent as ''. Anything else is a bug.
shell_word() {
    if [ -z "$1" ]; then
        printf "''"
    elif [[ $1 =~ ^[A-Za-z0-9_.:@/,+=-]+$ ]]; then
        printf '%s' "$1"
    else
        die "internal error: unexpected remote argument: $1"
    fi
}
# Streams dev/threads-remote/SCRIPT to `sudo -n bash -s -- ARGS` on the host. Each argument is
# quoted, so an empty one (no ports) survives ssh's joining of the command words.
remote_script() {
    local script=$1 arg
    local -a quoted=()
    shift
    for arg in "$@"; do quoted+=("$(shell_word "$arg")"); done
    ssh_run sudo -n bash -s -- ${quoted[@]+"${quoted[@]}"} < "$DIR/$script"
}

# Exports for the tunnel loop, which derives its own paths from them.
export_loop_env() {
    export WRAPT_THREADS_REMOTE_HOST=$ALIAS WRAPT_THREADS_REMOTE_FORWARD_IP=$FORWARD_IP
    export WRAPT_THREADS_REMOTE_PORTS=$PORTS WRAPT_THREADS_REMOTE_STATE_DIR=$STATE_ROOT
    export WRAPT_THREADS_REMOTE_DOMAIN=$DOMAIN WRAPT_THREADS_REMOTE_CAFFEINATE=$CAFFEINATE
    if [ -n "$SSH_CONFIG" ]; then export WRAPT_THREADS_REMOTE_SSH_CONFIG=$SSH_CONFIG; fi
}

launchd_loaded() {
    command -v launchctl >/dev/null 2>&1 && launchctl print "gui/$(id -u)/$LABEL" >/dev/null 2>&1
}
refuse_if_launchd() {
    if launchd_loaded; then
        die "the launchd agent $LABEL is loaded and would restart the tunnels. Manage it with launchd instead. To unload it: launchctl bootout gui/$(id -u)/$LABEL"
    fi
}

# D8a: the host's applied address and port list must equal the local ones.
check_conf() {
    local out line conf_ip='' conf_ports='' has_ports=false
    if ! out=$(ssh_run cat "$CONF_FILE" 2>&1); then
        die "cannot read $CONF_FILE on $ALIAS (it is missing, or ssh failed: ${out:-no output}). Run: dev/threads-remote.sh provision"
    fi
    while IFS= read -r line; do
        case $line in
            FORWARD_IP=*) conf_ip=${line#FORWARD_IP=} ;;
            PORTS=*) conf_ports=${line#PORTS=}; has_ports=true ;;
        esac
    done <<< "$out"
    if [ -z "$conf_ip" ] || [ "$has_ports" = false ]; then
        die "$CONF_FILE on $ALIAS is incomplete. Run: dev/threads-remote.sh provision"
    fi
    if [ "$conf_ip" != "$FORWARD_IP" ] || [ "$conf_ports" != "$PORTS" ]; then
        die "the host was provisioned with forward address $conf_ip and ports '$conf_ports', but this shell has $FORWARD_IP and '$PORTS'. Either change WRAPT_THREADS_REMOTE_FORWARD_IP and WRAPT_THREADS_REMOTE_PORTS, or run: dev/threads-remote.sh provision --yes, then: dev/threads-remote.sh tunnels down, and: dev/threads-remote.sh tunnels up"
    fi
}

# Prints the PID of a live tunnel loop, or nothing. Sets PID_STATE: none, stale, foreign or loop.
loop_pid() {
    local pid
    PID_STATE=none
    PID=''
    [ -f "$PIDFILE" ] || return 0
    pid=$(cat "$PIDFILE" 2>/dev/null || true)
    if [[ ! $pid =~ ^[0-9]+$ ]] || ! kill -0 "$pid" 2>/dev/null; then PID_STATE=stale; return 0; fi
    PID=$pid
    if [[ $(ps -o command= -p "$pid" 2>/dev/null) == *tunnel-loop.sh* ]]; then PID_STATE=loop; else PID_STATE=foreign; fi
}

xml_escape() { printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g"; }
env_entry() { printf '        <key>%s</key>\n        <string>%s</string>\n' "$1" "$(xml_escape "$2")"; }

render_plist() {
    local entries caffeinate_args=''
    entries=$(env_entry WRAPT_THREADS_REMOTE_HOST "$ALIAS"
        env_entry WRAPT_THREADS_REMOTE_FORWARD_IP "$FORWARD_IP"
        env_entry WRAPT_THREADS_REMOTE_PORTS "$PORTS"
        env_entry WRAPT_THREADS_REMOTE_STATE_DIR "$STATE_ROOT"
        env_entry WRAPT_THREADS_REMOTE_DOMAIN "$DOMAIN"
        env_entry WRAPT_THREADS_REMOTE_CAFFEINATE "$CAFFEINATE")
    if [ -n "$SSH_CONFIG" ]; then entries+=$'\n'$(env_entry WRAPT_THREADS_REMOTE_SSH_CONFIG "$SSH_CONFIG"); fi
    if [ "$CAFFEINATE" = 1 ]; then
        caffeinate_args=$'        <string>/usr/bin/caffeinate</string>\n        <string>-i</string>'
    fi
    # awk with ENVIRON keeps '&', backslashes and quotes in the values literal.
    R_LABEL=$(xml_escape "$LABEL") R_BASH=$(xml_escape "$BASH") R_REPO=$(xml_escape "$ROOT") R_LOG=$(xml_escape "$LOG") \
    R_ENV=$entries R_CAFF=$caffeinate_args \
    awk '
        function rep(s, token, value,   out, i) {
            out = ""
            while ((i = index(s, token)) > 0) {
                out = out substr(s, 1, i - 1) value
                s = substr(s, i + length(token))
            }
            return out s
        }
        {
            if ($0 == "@CAFFEINATE_ARGS@") { if (ENVIRON["R_CAFF"] != "") print ENVIRON["R_CAFF"]; next }
            if ($0 == "@ENV_ENTRIES@") { print ENVIRON["R_ENV"]; next }
            $0 = rep($0, "@LABEL@", ENVIRON["R_LABEL"])
            $0 = rep($0, "@BASH@", ENVIRON["R_BASH"])
            $0 = rep($0, "@REPO@", ENVIRON["R_REPO"])
            $0 = rep($0, "@LOG@", ENVIRON["R_LOG"])
            print
        }' "$DIR/com.harness.threads-remote.plist.template"
}

tunnels_status() {
    loop_pid
    case $PID_STATE in
        loop) echo "tunnels: running (PID $PID), $SOCKET_URL" ;;
        foreign) echo "tunnels: not running (PID file names an unrelated process $PID)" ;;
        stale) echo 'tunnels: not running (stale PID file)' ;;
        *) echo 'tunnels: not running' ;;
    esac
    if [ -S "$SOCKET" ]; then echo "socket: present ($SOCKET)"; else echo "socket: absent ($SOCKET)"; fi
    if launchd_loaded; then echo "launchd: agent $LABEL is loaded"; fi
}

tunnels_up() {
    local tries limit pid
    echo 'The SSH tunnel is being replaced by pairing: pair this host from Admin → Runners → Add a machine. The tunnel keeps working until the next release.' >&2
    need_socket_path
    refuse_if_launchd
    loop_pid
    [ "$PID_STATE" != loop ] || die "tunnels are already running (PID $PID)"
    check_conf
    ( umask 077; mkdir -p "$STATE_DIR" ) && chmod 700 "$STATE_DIR"
    export_loop_env
    if [ "$CAFFEINATE" = 1 ]; then
        nohup "$CAFFEINATE_BIN" -i "$BASH" "$DIR/tunnel-loop.sh" >> "$LOG" 2>&1 < /dev/null &
    else
        nohup "$BASH" "$DIR/tunnel-loop.sh" >> "$LOG" 2>&1 < /dev/null &
    fi
    pid=$!
    limit=$(( WAIT_UP * 10 ))
    for ((tries=0; tries<limit; tries++)); do
        if [ -f "$PIDFILE" ] && [ -S "$SOCKET" ]; then
            echo "tunnels up: $SOCKET_URL"
            return 0
        fi
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    echo "error: the tunnels did not come up; last log lines from $LOG:" >&2
    tail -n 10 "$LOG" >&2 || true
    die 'tunnels failed to start. If the loop is still running, stop it with: dev/threads-remote.sh tunnels down'
}

tunnels_run() {
    need_socket_path
    check_conf
    export_loop_env
    exec "$BASH" "$DIR/tunnel-loop.sh"
}

# A lock whose recorded owner is dead is left over from a killed loop; a live owner's lock is never touched.
drop_stale_lock() {
    local owner
    [ -d "$LOCK" ] || return 0
    owner=$(cat "$LOCK/pid" 2>/dev/null || true)
    if [[ $owner =~ ^[0-9]+$ ]] && ! kill -0 "$owner" 2>/dev/null; then rm -rf "$LOCK"; fi
}

tunnels_down() {
    local tries limit
    need_socket_path
    refuse_if_launchd
    loop_pid
    case $PID_STATE in
        none) drop_stale_lock; echo 'tunnels are not running'; return 0 ;;
        stale)
            rm -f "$PIDFILE" "$SOCKET"
            drop_stale_lock
            echo 'tunnels are not running (removed a stale PID file)'
            return 0 ;;
        foreign) die "$PIDFILE names process $PID, which is not a tunnel loop; not stopping it. Remove the file if it is stale" ;;
    esac
    kill -TERM "$PID"
    limit=$(( WAIT_DOWN * 10 ))
    for ((tries=0; tries<limit; tries++)); do
        kill -0 "$PID" 2>/dev/null || break
        sleep 0.1
    done
    if kill -0 "$PID" 2>/dev/null; then die "the tunnel loop (PID $PID) did not stop within ${WAIT_DOWN}s"; fi
    rm -f "$PIDFILE" "$SOCKET"
    echo 'tunnels stopped'
}

# ---- Docker through the forwarded socket ----
require_docker() {
    command -v docker >/dev/null 2>&1 || die 'Docker CLI is required for this command'
    need_socket_path
    [ -S "$SOCKET" ] || die "the forwarded Docker socket is missing ($SOCKET). Run: dev/threads-remote.sh tunnels up"
    VM_DOCKER_HOST=$SOCKET_URL
}
# DOCKER_CONTEXT overrides DOCKER_HOST. Clear it and TLS settings in a subshell
# so the caller's Desktop configuration cannot redirect an operation to the Mac.
vm_docker() (
    unset DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
    # shellcheck disable=SC2030 # the subshell is the point: the caller's DOCKER_HOST stays as it was
    export DOCKER_HOST="$VM_DOCKER_HOST"
    docker "$@"
)
default_docker() (
    unset DOCKER_HOST DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
    docker --context default "$@"
)
ensure_plane_network() {
    local bridge_name
    if bridge_name=$(vm_docker network inspect harness-plane-out --format '{{index .Options "com.docker.network.bridge.name"}}' 2>/dev/null); then
        [ "$bridge_name" = harness-plane0 ] || die 'harness-plane-out must use bridge harness-plane0; run dev/threads-remote.sh plane down, then plane up'
    else
        vm_docker network create --driver bridge --opt com.docker.network.bridge.name=harness-plane0 --label harness.managed=true --label harness.kind=plane harness-plane-out
    fi
}
# The relay container reaches the forwarded ports at the forward address, which the host
# listens on; relay.sh maps host.lima.internal to HOST_IP inside the relay container only.
resolve_host_ip() { HOST_IP=$FORWARD_IP; }
# relay.sh reads the sandbox domain from the VM wrapper's variable.
export WRAPT_THREADS_VM_DOMAIN=$DOMAIN
# shellcheck source=dev/console/relay.sh
source "$ROOT/dev/console/relay.sh"

daemon_arch() {
    local arch
    arch=$(vm_docker info --format '{{.Architecture}}') || die 'could not read the host daemon architecture'
    case $arch in
        x86_64) DAEMON_ARCH=amd64 ;;
        aarch64) DAEMON_ARCH=arm64 ;;
        *) die "unsupported host architecture: $arch (x86_64 and aarch64 are supported)" ;;
    esac
}

plane_up() {
    require_docker
    ensure_plane_network
    if vm_docker container inspect workplace-mirror >/dev/null 2>&1; then
        vm_docker start workplace-mirror
    else
        vm_docker volume create --label harness.managed=true --label harness.kind=plane workplace-mirror-data
        vm_docker run --detach --name workplace-mirror --restart unless-stopped \
            --label harness.managed=true --label harness.kind=plane \
            --env REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io \
            --volume workplace-mirror-data:/var/lib/registry --network name=harness-plane-out,gw-priority=10 "$MIRROR_IMAGE"
    fi
    relay_up
}
plane_down() {
    local purge=$1
    require_docker
    relay_down
    if vm_docker container inspect workplace-mirror >/dev/null 2>&1; then
        vm_docker rm --force --volumes workplace-mirror
    fi
    if vm_docker network inspect harness-plane-out >/dev/null 2>&1; then
        vm_docker network rm harness-plane-out
    fi
    if [ "$purge" = true ] && vm_docker volume inspect workplace-mirror-data >/dev/null 2>&1; then
        vm_docker volume rm workplace-mirror-data
    fi
}

# Runs a script from the repository against the host's daemon, in a fresh subshell.
run_with_host_docker() (
    unset DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
    # shellcheck disable=SC2030,SC2031 # the export is local to this fresh subshell
    export DOCKER_HOST="$VM_DOCKER_HOST"
    cd "$ROOT"
    bash "$@"
)

case $COMMAND in
    provision)
        YES=false
        while [ "$#" -gt 0 ]; do
            case $1 in --yes) YES=true; shift ;; *) usage_error "unknown provision argument: $1" ;; esac
        done
        if [ "$YES" = false ]; then
            printf 'Provision %s: install Docker, change sshd and ufw, and start the host guard? [y/N] ' "$ALIAS" >&2
            REPLY=''
            if ! read -r REPLY; then die 'provision cancelled'; fi
            case $REPLY in y|Y|yes|YES) ;; *) die 'provision cancelled' ;; esac
        fi
        remote_script provision.sh "$FORWARD_IP" "$PORTS"
        remote_script host-guard.sh "$FORWARD_IP" "$PORTS" ;;
    host-guard)
        no_arguments "$@"
        remote_script host-guard.sh "$FORWARD_IP" "$PORTS" ;;
    check)
        no_arguments "$@"
        remote_script check-isolation.sh "$FORWARD_IP" "$PORTS" "$MIRROR_IMAGE" ;;
    tunnels)
        SUB=${1:-up}
        [ "$#" -eq 0 ] || shift
        no_arguments "$@"
        case $SUB in
            up) tunnels_up ;;
            run) tunnels_run ;;
            down) tunnels_down ;;
            status) tunnels_status ;;
            plist) render_plist ;;
            *) usage_error "unknown tunnels command: $SUB" ;;
        esac ;;
    docker-host)
        no_arguments "$@"
        need_socket_path
        printf '%s\n' "$SOCKET_URL" ;;
    docker-env)
        no_arguments "$@"
        need_socket_path
        printf 'export DOCKER_HOST=%q\n' "$SOCKET_URL" ;;
    sandbox-env)
        no_arguments "$@"
        need_socket_path
        printf 'export WRAPT_SANDBOX_DOCKER_HOST=%q\n' "$SOCKET_URL"
        printf 'export WRAPT_SANDBOX_GUEST_CORE_HOST=%q\n' "$FORWARD_IP" ;;
    plane)
        SUB=${1:-up}
        [ "$#" -eq 0 ] || shift
        case $SUB in
            up) no_arguments "$@"; plane_up ;;
            down)
                PURGE=false
                while [ "$#" -gt 0 ]; do
                    case $1 in --purge) PURGE=true; shift ;; *) usage_error "unknown plane down argument: $1" ;; esac
                done
                plane_down "$PURGE" ;;
            *) usage_error "unknown plane command: $SUB" ;;
        esac ;;
    image)
        SUB=${1:-}
        [ -n "$SUB" ] || usage_error 'image needs build, promote or load'
        shift
        case $SUB in
            build)
                no_arguments "$@"
                [ -f "$ROOT/images/thread/build.sh" ] || die 'images/thread/build.sh is missing'
                require_docker
                daemon_arch
                # The guard image is the plane's mirror image, which plane up pulled on the host.
                WRAPT_THREAD_PLATFORM=linux/$DAEMON_ARCH WRAPT_THREAD_GUARD_IMAGE=$MIRROR_IMAGE \
                    run_with_host_docker images/thread/build.sh ;;
            promote)
                if [ "$#" -eq 0 ] || [ -z "$1" ]; then usage_error 'image promote needs a version'; fi
                [ "$#" -eq 1 ] || usage_error 'image promote takes one version'
                [ -f "$ROOT/images/thread/promote.sh" ] || die 'images/thread/promote.sh is missing'
                require_docker
                run_with_host_docker images/thread/promote.sh "$1" ;;
            load)
                TAG=''
                YES=false
                while [ "$#" -gt 0 ]; do
                    case $1 in
                        --yes) YES=true ;;
                        -*) usage_error "unknown image load argument: $1" ;;
                        *) [ -z "$TAG" ] || usage_error 'image load takes one tag'; TAG=$1 ;;
                    esac
                    shift
                done
                [ -n "$TAG" ] || usage_error 'image load needs a tag'
                require_docker
                daemon_arch
                LOCAL_ARCH=$(default_docker image inspect --format '{{.Architecture}}' "$TAG") || die "could not inspect $TAG in the default Docker context"
                [ "$LOCAL_ARCH" = "$DAEMON_ARCH" ] || die "image $TAG is $LOCAL_ARCH but the host daemon is $DAEMON_ARCH; build it for $DAEMON_ARCH (image build runs on the host)"
                SIZE=$(default_docker image inspect --format '{{.Size}}' "$TAG") || die "could not read image size for $TAG"
                [[ $SIZE =~ ^[0-9]+$ ]] || die "could not read image size for $TAG"
                printf 'Image %s: %s bytes (%s, from the default Docker context).\n' "$TAG" "$SIZE" "$LOCAL_ARCH"
                if (( SIZE > 5000000000 )) && [ "$YES" = false ]; then
                    die 'image is over 5 GB; pass --yes to stream it to the host'
                fi
                default_docker save "$TAG" | vm_docker load ;;
            *) usage_error "unknown image command: $SUB" ;;
        esac ;;
    status)
        no_arguments "$@"
        need_socket_path
        tunnels_status
        if command -v docker >/dev/null 2>&1 && [ -S "$SOCKET" ]; then
            VM_DOCKER_HOST=$SOCKET_URL
            if vm_docker info >/dev/null 2>&1; then
                # shellcheck disable=SC2016 # Go template, not shell expansion.
                vm_docker info --format 'daemon labels: {{json .Labels}}
architecture: {{.Architecture}}
server version: {{.ServerVersion}}'
                echo 'plane containers:'
                vm_docker container ls --all --filter label=harness.kind=plane --format '  {{.Names}}  {{.Status}}'
                echo 'thread image tags:'
                vm_docker image ls wrapt-thread --format '  {{.Repository}}:{{.Tag}}  {{.Size}}'
            else
                echo 'daemon: the socket does not answer'
            fi
        fi
        echo "host $ALIAS:"
        ssh_run systemctl is-active wrapt-host-guard.service || true
        ssh_run 'sudo -n ufw status | head -n 1' || true
        ssh_run cat "$CONF_FILE" || true ;;
    down)
        WITH_PLANE=false
        while [ "$#" -gt 0 ]; do
            case $1 in --plane) WITH_PLANE=true; shift ;; *) usage_error "unknown down argument: $1" ;; esac
        done
        if [ "$WITH_PLANE" = true ]; then plane_down false; fi
        tunnels_down ;;
esac
