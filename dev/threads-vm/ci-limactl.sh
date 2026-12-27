#!/usr/bin/env bash
# The part of limactl that dev/threads-vm.sh uses, for a machine prepared by ci-host.sh: "the VM" is the
# machine itself. Set LIMACTL to this file.
set -euo pipefail
case ${1-} in
    --version) echo 'limactl version 2.2.0' ;;
    list)
        case $* in
            *'{{.Dir}}'*) echo /run/wrapt-ci-vm ;;
            *'{{json .Config.Mounts}}'*) echo '[]' ;;
            *) echo "ci-limactl: unsupported: $*" >&2; exit 1 ;;
        esac ;;
    shell)
        [ "${3-}" = -- ] && [ "$#" -gt 3 ] || { echo "ci-limactl: unsupported: $*" >&2; exit 1; }
        shift 3
        # Out of the Mac's network, into the machine's own.
        exec sudo nsenter --target 1 --net --mount -- "$@" ;;
    *) echo "ci-limactl: unsupported: $*" >&2; exit 1 ;;
esac
