#!/usr/bin/env bash
# Development console gateway on the Mac; its TCP plane relay runs in the threads VM.
set -euo pipefail

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/lib/legacy-env.sh"

usage() {
    cat <<'USAGE'
Usage: dev/console-gateway.sh COMMAND [OPTIONS]
  run                     Run wrapt-gateway on Mac loopback (8090/8091)
  tunnel-ca [--dir DIR]    Create the development tunnel CA once
  relay-up                Start/attach the threads VM's TCP plane relay
  relay-down              Remove the relay, keeping the rest of the plane
  standin-build           Build wrapt-console-standin:dev on Docker Desktop

WRAPT__GATEWAY__TUNNEL_CA_DIR defaults to ~/.config/workplace/tunnel-ca.
run inherits WRAPT__GATEWAY__CORE_TOKEN (the gateway service account's token).
Relay commands use dev/threads-vm.sh's Lima selection and VM Docker socket.
USAGE
}
usage_error() { echo "error: $*" >&2; usage >&2; exit 2; }
no_arguments() { [ "$#" -eq 0 ] || usage_error "unexpected argument: $1"; }
[ "$#" -gt 0 ] || { usage >&2; exit 2; }
COMMAND=$1
shift
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CA_DIR=${WRAPT__GATEWAY__TUNNEL_CA_DIR:-$HOME/.config/workplace/tunnel-ca}
case $COMMAND in
    -h|--help|help) no_arguments "$@"; usage ;;
    run)
        no_arguments "$@"
        cd "$ROOT"
        export WRAPT_CONFIG_DIR="$ROOT/crates/sandbox/gateway/config"
        export WRAPT__GATEWAY__TUNNEL_CA_DIR="$CA_DIR"
        export WRAPT__GATEWAY__ENVIRONMENT=development
        exec cargo run -p wrapt-gateway ;;
    tunnel-ca)
        while [ "$#" -gt 0 ]; do
            case $1 in
                --dir)
                    [ "$#" -ge 2 ] && [ -n "$2" ] || usage_error '--dir needs a directory'
                    CA_DIR=$2; shift 2 ;;
                --dir=*)
                    CA_DIR=${1#--dir=}
                    [ -n "$CA_DIR" ] || usage_error '--dir needs a directory'
                    shift ;;
                *) usage_error "unknown tunnel-ca argument: $1" ;;
            esac
        done
        if [ -f "$CA_DIR/ca.pem" ] && [ -f "$CA_DIR/ca.key" ]; then
            echo "Tunnel CA already exists in $CA_DIR"
        else
            # The gateway refuses partial/existing CAs rather than replacing signing keys.
            cd "$ROOT"
            exec cargo run -p wrapt-gateway -- tunnel-ca init --dir "$CA_DIR"
        fi ;;
    relay-up|relay-down)
        no_arguments "$@"
        exec /bin/bash "$ROOT/dev/threads-vm.sh" "$COMMAND" ;;
    standin-build)
        no_arguments "$@"
        # Stand-in topology tests use Desktop, never the privileged threads VM.
        unset DOCKER_HOST DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH
        exec docker --context default build --file "$ROOT/dev/console/standin.Dockerfile" --tag wrapt-console-standin:dev "$ROOT" ;;
    *) usage_error "unknown command: $COMMAND" ;;
esac
