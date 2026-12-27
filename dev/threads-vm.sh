#!/usr/bin/env bash
# Dedicated no-host-mount Lima VM for privileged thread containers (ADR-0092).
set -euo pipefail

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

usage() {
    cat <<'USAGE'
Usage: dev/threads-vm.sh COMMAND [OPTIONS]
  create [--cpus N] [--memory GiB] [--disk GiB]  Create, start and check the VM
  start | stop | status                        Manage the VM
  delete [--yes]                               Delete the VM and all its data
  check                                        Check config and guest isolation
  host-guard [--ports LIST]                     Allow plane and thread TCP ports on the Mac
  docker-host                                  Print the VM's Docker socket URL
  docker-env                                   Print export DOCKER_HOST=...
  plane-up [--egress-image IMAGE] [--core-url URL] Start mirror and optional egress
  plane-down [--purge]                         Remove plane and network; keep cache
  relay-up | relay-down                        Manage the console TCP plane relay
  build-image                                  Build AG1's thread image in the VM
  build-egress                                 Build AG3's egress image in the VM
  promote-image VERSION                        Tag AG1's version as stable in the VM
  load-image TAG [--yes]                        Stream from default Docker context
  build-standin                                Build VM test image (stable/canary)

Environment: WRAPT_THREADS_VM_NAME=harness-threads, WRAPT_THREADS_VM_CPUS=4,
  WRAPT_THREADS_VM_MEMORY=8, WRAPT_THREADS_VM_DISK=60, LIMACTL=limactl.
  WRAPT_THREADS_VM_HOST_PORTS=8081,8091 (comma-separated; empty permits no Mac TCP).
Lima >= 2.2.0 and < 3 is required. LIMA_HOME is honoured by limactl.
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
    create|start|stop|delete|status|check|host-guard|docker-host|docker-env|plane-up|plane-down|relay-up|relay-down|build-image|build-egress|promote-image|load-image|build-standin) ;;
    *) usage_error "unknown command: $COMMAND" ;;
esac

LIMACTL=${LIMACTL:-limactl}
command -v "$LIMACTL" >/dev/null 2>&1 || die "limactl not found ($LIMACTL). Install it once: brew install lima"
VERSION=$("$LIMACTL" --version) || die 'could not read Lima version'
if [[ $VERSION =~ ([0-9]+)\.([0-9]+)\.([0-9]+) ]]; then
    MAJOR=${BASH_REMATCH[1]}
    MINOR=${BASH_REMATCH[2]}
    (( 10#$MAJOR == 2 && 10#$MINOR >= 2 )) || die "Lima >= 2.2.0 and < 3 is required (got $VERSION)"
else
    die "Lima >= 2.2.0 and < 3 is required (unrecognised version: $VERSION)"
fi

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TEMPLATE=$ROOT/dev/threads-vm/harness-threads.yaml
NAME=${WRAPT_THREADS_VM_NAME:-harness-threads}
HOST_PORTS=${WRAPT_THREADS_VM_HOST_PORTS-8081,8091}
[[ $NAME =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]*$ ]] || die 'WRAPT_THREADS_VM_NAME must be a Lima instance name'
# Docker Hub's registry:3 manifest index, fetched and SHA-256 verified 2026-10-25.
# The index includes linux/arm64; no moving tag is used to start the mirror.
MIRROR_IMAGE='registry:3@sha256:01cd312e67026f06f5d89c3e133a4a9adc7cb9eeb9b1194e0b2954dfd770efd2'

docker_host() {
    local directory
    directory=$("$LIMACTL" list "$NAME" --format '{{.Dir}}') || die "could not find Lima instance $NAME"
    [[ $directory == /* && $directory != *$'\n'* ]] || die "no Lima directory for $NAME; run dev/threads-vm.sh create"
    printf 'unix://%s/sock/docker.sock\n' "$directory"
}
validate_ports() {
    local port
    local -a ports
    [ -n "$1" ] || return 0
    [[ $1 =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a ports <<< "$1"
    for port in "${ports[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
    done
}
host_guard() {
    validate_ports "$HOST_PORTS"
    "$LIMACTL" shell "$NAME" -- sudo bash -s -- "$HOST_PORTS" < "$ROOT/dev/threads-vm/host-guard.sh"
}
check() (
    # A subshell keeps the listener trap local to this check. Kill and wait only
    # for the PID we started, even if the guest check or listener startup fails.
    local mounts directory listener_pid='' port=''
    validate_ports "$HOST_PORTS"
    mounts=$("$LIMACTL" list "$NAME" --format '{{json .Config.Mounts}}') || die "could not read Lima mounts for $NAME"
    case $mounts in
        '[]'|null) echo 'ok   Lima config has no mounts' ;;
        *) die "Lima config must have no mounts (got: $mounts)" ;;
    esac
    command -v perl >/dev/null 2>&1 || die 'perl is required for the Mac listener isolation check'
    directory=$(mktemp -d)
    : > "$directory/port"
    trap 'if [ -n "$listener_pid" ]; then kill "$listener_pid" 2>/dev/null || true; wait "$listener_pid" 2>/dev/null || true; fi; rm -rf "$directory"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    perl -MIO::Socket::INET -e '
        $| = 1;
        my %allowed = map { (0 + $_) => 1 } split /,/, $ARGV[0];
        my $server;
        do {
            $server = IO::Socket::INET->new(
                LocalAddr => "127.0.0.1", LocalPort => 0,
                Proto => "tcp", Listen => 16
            ) or die "Mac listener: $!";
        } while ($allowed{$server->sockport});
        print $server->sockport, "\n";
        while (my $client = $server->accept()) { close $client; }
    ' "$HOST_PORTS" > "$directory/port" &
    listener_pid=$!
    for ((attempt=0; attempt<300; attempt++)); do  # up to 30 s on a loaded Mac
        if read -r port < "$directory/port" && [[ $port =~ ^[0-9]+$ ]]; then break; fi
        kill -0 "$listener_pid" 2>/dev/null || die 'could not start Mac isolation listener'
        sleep 0.1
    done
    [[ $port =~ ^[0-9]+$ ]] || die 'Mac isolation listener did not report its port'
    "$LIMACTL" shell "$NAME" -- sudo bash -s -- "$port" "$HOST_PORTS" < "$ROOT/dev/threads-vm/check-isolation.sh"
)
require_docker() {
    command -v docker >/dev/null 2>&1 || die 'Docker CLI is required for this command'
    VM_DOCKER_HOST=$(docker_host)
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
        [ "$bridge_name" = harness-plane0 ] || die 'harness-plane-out must use bridge harness-plane0; run dev/threads-vm.sh plane-down, then dev/threads-vm.sh plane-up'
    else
        vm_docker network create --driver bridge --opt com.docker.network.bridge.name=harness-plane0 --label harness.managed=true --label harness.kind=plane harness-plane-out
    fi
}
resolve_host_ip() {
    local octet
    local -a octets
    HOST_IP=$("$LIMACTL" shell "$NAME" -- getent ahostsv4 host.lima.internal | awk 'NR == 1 { print $1 }') || die 'could not resolve host.lima.internal to IPv4 in the VM'
    [[ $HOST_IP =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die 'could not resolve host.lima.internal to IPv4 in the VM'
    IFS=. read -r -a octets <<< "$HOST_IP"
    for octet in "${octets[@]}"; do
        (( 10#$octet <= 255 )) || die 'could not resolve host.lima.internal to IPv4 in the VM'
    done
}
# shellcheck source=dev/console/relay.sh
source "$ROOT/dev/console/relay.sh"

case $COMMAND in
    create)
        validate_ports "$HOST_PORTS"
        CPUS=${WRAPT_THREADS_VM_CPUS:-4}
        MEMORY=${WRAPT_THREADS_VM_MEMORY:-8}
        DISK=${WRAPT_THREADS_VM_DISK:-60}
        while [ "$#" -gt 0 ]; do
            case $1 in
                --cpus|--memory|--disk)
                    [ "$#" -ge 2 ] || usage_error "$1 needs a value"
                    case $1 in --cpus) CPUS=$2 ;; --memory) MEMORY=$2 ;; --disk) DISK=$2 ;; esac
                    shift 2 ;;
                --cpus=*) CPUS=${1#--cpus=}; shift ;;
                --memory=*) MEMORY=${1#--memory=}; shift ;;
                --disk=*) DISK=${1#--disk=}; shift ;;
                *) usage_error "unknown create argument: $1" ;;
            esac
        done
        for value in "$CPUS" "$MEMORY" "$DISK"; do
            [[ $value =~ ^[1-9][0-9]*$ ]] || die 'CPUs, memory and disk must each be a positive integer'
        done
        INSTANCES=$("$LIMACTL" list --format '{{.Name}}')
        if grep -Fxq -- "$NAME" <<< "$INSTANCES"; then die "Lima instance $NAME already exists"; fi
        "$LIMACTL" create --name="$NAME" --cpus="$CPUS" --memory="$MEMORY" --disk="$DISK" "$TEMPLATE"
        "$LIMACTL" start "$NAME"
        host_guard
        check ;;
    start|stop)
        no_arguments "$@"
        "$LIMACTL" "$COMMAND" "$NAME" ;;
    delete)
        YES=false
        while [ "$#" -gt 0 ]; do
            case $1 in --yes) YES=true; shift ;; *) usage_error "unknown delete argument: $1" ;; esac
        done
        if [ "$YES" = false ]; then
            printf 'Delete VM %s and all its images and volumes? [y/N] ' "$NAME" >&2
            REPLY=''
            if ! read -r REPLY; then die 'delete cancelled'; fi
            case $REPLY in y|Y|yes|YES) ;; *) die 'delete cancelled' ;; esac
        fi
        "$LIMACTL" delete --force "$NAME" ;;
    status)
        no_arguments "$@"
        "$LIMACTL" list "$NAME" ;;
    check)
        no_arguments "$@"
        check ;;
    host-guard)
        while [ "$#" -gt 0 ]; do
            case $1 in
                --ports)
                    [ "$#" -ge 2 ] || usage_error '--ports needs a ports list (which may be empty)'
                    HOST_PORTS=$2; shift 2 ;;
                --ports=*) HOST_PORTS=${1#--ports=}; shift ;;
                *) usage_error "unknown host-guard argument: $1" ;;
            esac
        done
        host_guard ;;
    docker-host)
        no_arguments "$@"
        docker_host ;;
    docker-env)
        no_arguments "$@"
        HOST_URL=$(docker_host)
        printf 'export DOCKER_HOST=%q\n' "$HOST_URL" ;;
    plane-up)
        EGRESS_IMAGE=''
        CORE_URL=${WRAPT_THREADS_VM_CORE_URL:-http://host.lima.internal:8081}
        while [ "$#" -gt 0 ]; do
            case $1 in
                --egress-image)
                    [ "$#" -ge 2 ] && [ -n "$2" ] || usage_error '--egress-image needs an image'
                    EGRESS_IMAGE=$2; shift 2 ;;
                --egress-image=*)
                    EGRESS_IMAGE=${1#--egress-image=}
                    [ -n "$EGRESS_IMAGE" ] || usage_error '--egress-image needs an image'
                    shift ;;
                --core-url)
                    [ "$#" -ge 2 ] && [ -n "$2" ] || usage_error '--core-url needs a URL'
                    CORE_URL=$2; shift 2 ;;
                --core-url=*)
                    CORE_URL=${1#--core-url=}
                    [ -n "$CORE_URL" ] || usage_error '--core-url needs a URL'
                    shift ;;
                *) usage_error "unknown plane-up argument: $1" ;;
            esac
        done
        if [ -n "$EGRESS_IMAGE" ]; then
            [ -n "${WRAPT_EGRESS_SERVICE_TOKEN:-}" ] || die 'WRAPT_EGRESS_SERVICE_TOKEN is required; create the wrapt-egress service account with scope sandbox:admin and list its id in the server'\''s WRAPT__SANDBOX__EGRESS_ACCOUNTS'
            # Resolve in the VM, as the host guard does. An explicit hosts entry
            # also works when Docker's resolver cannot answer Lima's special name.
            resolve_host_ip
        fi
        require_docker
        if [ -n "$EGRESS_IMAGE" ] && vm_docker container inspect wrapt-egress >/dev/null 2>&1; then
            # shellcheck disable=SC2016 # Go template variables, not shell expansions.
            EGRESS_NETWORKS=$(vm_docker container inspect wrapt-egress --format '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}')
            THREAD_NETWORKS=$(printf '%s\n' "$EGRESS_NETWORKS" | awk 'NF && $0 != "harness-plane-out"')
            [ -z "$THREAD_NETWORKS" ] || die "wrapt-egress is attached to thread networks:
$THREAD_NETWORKS
Please suspend those threads first (wrapt-sandbox local suspend --sandbox …), then run plane-up --egress-image again."
        fi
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
        if [ -n "$EGRESS_IMAGE" ]; then
            if vm_docker container inspect wrapt-egress >/dev/null 2>&1; then
                vm_docker rm --force --volumes wrapt-egress
            fi
            (
                # Never put the token in argv, a file, or the parent's environment.
                export WRAPT__EGRESS__SERVICE_TOKEN="$WRAPT_EGRESS_SERVICE_TOKEN"
                vm_docker run --detach --name wrapt-egress --restart unless-stopped \
                    --label harness.managed=true --label harness.kind=plane \
                    --network name=harness-plane-out,gw-priority=10 --add-host "host.lima.internal:$HOST_IP" \
                    --sysctl net.ipv4.ip_unprivileged_port_start=80 \
                    --env "WRAPT__EGRESS__CORE_URL=$CORE_URL" \
                    --env WRAPT__EGRESS__SERVICE_TOKEN \
                    --env "WRAPT__EGRESS__DOMAIN=${WRAPT_THREADS_VM_DOMAIN:-sb.wrapt.example}" \
                    --env WRAPT__EGRESS__INJECT_LISTEN=0.0.0.0:80 "$EGRESS_IMAGE"
            )
        fi
        relay_up ;;
    plane-down)
        PURGE=false
        while [ "$#" -gt 0 ]; do
            case $1 in --purge) PURGE=true; shift ;; *) usage_error "unknown plane-down argument: $1" ;; esac
        done
        require_docker
        relay_down
        for container in wrapt-egress workplace-mirror; do
            if vm_docker container inspect "$container" >/dev/null 2>&1; then
                vm_docker rm --force --volumes "$container"
            fi
        done
        if vm_docker network inspect harness-plane-out >/dev/null 2>&1; then
            vm_docker network rm harness-plane-out
        fi
        if [ "$PURGE" = true ] && vm_docker volume inspect workplace-mirror-data >/dev/null 2>&1; then
            vm_docker volume rm workplace-mirror-data
        fi ;;
    relay-up|relay-down)
        no_arguments "$@"
        if [ "$COMMAND" = relay-up ]; then relay_up; else relay_down; fi ;;
    build-egress)
        no_arguments "$@"
        require_docker
        vm_docker build --file "$ROOT/dev/egress.Dockerfile" --tag wrapt-egress:dev "$ROOT" ;;
    build-image)
        no_arguments "$@"
        BUILD_SCRIPT=$ROOT/images/thread/build.sh
        [ -f "$BUILD_SCRIPT" ] || die 'AG1 has not merged: images/thread/build.sh is missing'
        require_docker
        (
            unset DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
            # shellcheck disable=SC2030,SC2031 # the export is local to this fresh subshell
            export DOCKER_HOST="$VM_DOCKER_HOST"
            cd "$ROOT"
            bash "$BUILD_SCRIPT"
        ) ;;
    promote-image)
        [ "$#" -gt 0 ] && [ -n "$1" ] || usage_error 'promote-image needs a version'
        [ "$#" -eq 1 ] || usage_error 'promote-image takes one version'
        PROMOTE_SCRIPT=$ROOT/images/thread/promote.sh
        [ -f "$PROMOTE_SCRIPT" ] || die 'AG1 has not merged: images/thread/promote.sh is missing'
        require_docker
        (
            unset DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
            # shellcheck disable=SC2030,SC2031 # the export is local to this fresh subshell
            export DOCKER_HOST="$VM_DOCKER_HOST"
            cd "$ROOT"
            bash "$PROMOTE_SCRIPT" "$1"
        ) ;;
    load-image)
        TAG=''
        YES=false
        while [ "$#" -gt 0 ]; do
            case $1 in
                --yes) YES=true ;;
                -*) usage_error "unknown load-image argument: $1" ;;
                *) [ -z "$TAG" ] || usage_error 'load-image takes one tag'; TAG=$1 ;;
            esac
            shift
        done
        [ -n "$TAG" ] || usage_error 'load-image needs a tag'
        require_docker
        SIZE=$(default_docker image inspect --format '{{.Size}}' "$TAG")
        [[ $SIZE =~ ^[0-9]+$ ]] || die "could not read image size for $TAG"
        printf 'Image %s: %s bytes (from the default Docker context).\n' "$TAG" "$SIZE"
        if (( SIZE > 5000000000 )) && [ "$YES" = false ]; then
            die 'image is over 5 GB; pass --yes to stream it into the VM'
        fi
        default_docker save "$TAG" | vm_docker load ;;
    build-standin)
        no_arguments "$@"
        STANDIN=$ROOT/crates/sandbox/sandbox/tests/vm/standin.Dockerfile
        [ -f "$STANDIN" ] || die 'VM test standin.Dockerfile is missing; G3 has not landed yet'
        require_docker
        vm_docker build --file "$STANDIN" --tag wrapt-thread-standin:stable --tag wrapt-thread-standin:canary "${STANDIN%/*}" ;;
esac
