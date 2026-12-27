#!/usr/bin/env bash
# Lets a disposable Linux machine (a GitHub runner) play both parts of the threads VM setup, so the
# isolation tests run without a Mac (.github/workflows/threads-isolation.yml, ADR-0092):
#
#   the VM   is the machine itself: the pinned Docker of provision-docker.sh, the host guard, the plane;
#   the Mac  is the network namespace "wrapt-mac", at 192.168.5.2 as in Lima. As Lima does, it answers
#            there for whatever listens on its own 127.0.0.1.
#
# dev/threads-vm.sh, host-guard.sh, check-isolation.sh and the tests run unchanged. They reach "the VM"
# through ci-limactl.sh (LIMACTL).
#
# It replaces Docker, writes to /etc and undoes nothing: never run it on a machine you keep.
set -euo pipefail

usage() {
    cat >&2 <<'USAGE'
Usage: dev/threads-vm/ci-host.sh COMMAND
  up            Install the pinned Docker, make the Mac's network and its DNS name
  mac CMD...    Run a command as the Mac: in its network, as the calling user
USAGE
    exit 2
}

NETNS=wrapt-mac
MAC_IP=192.168.5.2
VM_IP=192.168.5.15
DNS_IP=192.168.5.3
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

up() {
    [ "${CI:-}" = true ] || { echo 'error: ci-host.sh replaces Docker and network settings; it runs only in CI' >&2; exit 1; }
    [ "$(uname -s)-$(uname -m)" = Linux-aarch64 ] || { echo 'error: the pinned images and packages are for Arm Linux' >&2; exit 1; }

    # The runner's own Docker goes, so that provision-docker.sh installs the version of the VM.
    local installed
    # dpkg-query fails when one of the patterns matches nothing.
    installed=$({ dpkg-query -W -f='${Package} ${Status}\n' 'docker*' 'moby*' containerd.io 2>/dev/null || true; } | awk '/ installed$/ { print $1 }')
    printf 'Docker packages of the runner: %s\n' "${installed//$'\n'/ }"
    if [ -n "$installed" ]; then
        # shellcheck disable=SC2086 # one package per word
        sudo apt-get remove -y -q $installed
    fi
    hash -r
    if command -v docker >/dev/null 2>&1; then
        echo "error: $(command -v docker) is not from a package; provision-docker.sh would keep it" >&2
        exit 1
    fi
    sudo bash "$HERE/provision-docker.sh"
    # The VM's Ubuntu image has nft; the runner's may not.
    command -v nft >/dev/null 2>&1 || "$HERE/../../.github/scripts/apt-retry.sh" 2 install -y -q nftables

    # Two ends of one cable: the VM's side here, the Mac's side in its own namespace.
    sudo ip netns add "$NETNS"
    sudo ip link add wrapt-vm0 type veth peer name mac0 netns "$NETNS"
    sudo ip addr add "$VM_IP/24" dev wrapt-vm0
    sudo ip addr add "$DNS_IP/32" dev wrapt-vm0
    sudo ip link set wrapt-vm0 up
    sudo ip -n "$NETNS" addr add "$MAC_IP/24" dev mac0
    sudo ip -n "$NETNS" link set lo up
    sudo ip -n "$NETNS" link set mac0 up
    # Answers to threads and the plane go back through the VM.
    sudo ip -n "$NETNS" route add default via "$VM_IP"
    sudo ip netns exec "$NETNS" sysctl -q -w net.ipv4.conf.mac0.route_localnet=1
    sudo ip netns exec "$NETNS" nft -f - <<NFT
table ip lima {
  chain prerouting {
    type nat hook prerouting priority dstnat;
    iifname "mac0" ip daddr $MAC_IP meta l4proto tcp dnat to 127.0.0.1
  }
}
NFT

    # Lima's resolver knows host.lima.internal. Here systemd-resolved answers from /etc/hosts, at an
    # address that containers can reach.
    echo "$MAC_IP host.lima.internal" | sudo tee -a /etc/hosts >/dev/null
    sudo install -d /etc/systemd/resolved.conf.d
    printf '[Resolve]\nDNSStubListenerExtra=%s\n' "$DNS_IP" | sudo tee /etc/systemd/resolved.conf.d/wrapt.conf >/dev/null
    sudo systemctl restart systemd-resolved
    jq --arg dns "$DNS_IP" '. + {dns: [$dns]}' /etc/docker/daemon.json | sudo tee /etc/docker/daemon.json.new >/dev/null
    sudo mv /etc/docker/daemon.json.new /etc/docker/daemon.json
    # The third start within a minute; systemd refuses a fourth.
    sudo systemctl reset-failed docker
    sudo systemctl restart docker

    # The path ci-limactl.sh gives for the VM's directory; Lima has its Docker socket there.
    sudo install -d /run/wrapt-ci-vm/sock
    sudo ln -sfn /run/docker.sock /run/wrapt-ci-vm/sock/docker.sock
    docker version
    docker info --format '{{json .Labels}}'
}

[ "$#" -gt 0 ] || usage
COMMAND=$1
shift
case $COMMAND in
    up) [ "$#" -eq 0 ] || usage; up ;;
    mac)
        [ "$#" -gt 0 ] || usage
        # sudo resets PATH, so it is passed on.
        exec sudo -E nsenter --net="/run/netns/$NETNS" -- sudo -E -u "$(id -un)" env "PATH=$PATH" "$@" ;;
    *) usage ;;
esac
