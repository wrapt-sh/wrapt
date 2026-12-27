#!/usr/bin/env bash
# Runs as root inside the threads VM, streamed over limactl shell.
# --print renders the same rules without root, nft or host configuration writes.
# Allowed Mac TCP ports serve the plane and threads' direct calls to the core.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
PRINT=false
if [ "${1-}" = --print ]; then PRINT=true; shift; fi
[ "$#" -eq 1 ] || die 'usage: host-guard.sh [--print] PORTS (comma-separated TCP ports, possibly empty)'
PORTS=$1
NORMALIZED=()
if [ -n "$PORTS" ]; then
    [[ $PORTS =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a VALUES <<< "$PORTS"
    for port in "${VALUES[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
        NORMALIZED+=("$((10#$port))")
    done
fi

# ahostsv4 never chooses Lima's IPv6 address. Validate before embedding in nft.
HOST_IP=$(getent ahostsv4 host.lima.internal | awk 'NR == 1 { print $1 }') || die 'could not resolve host.lima.internal to IPv4'
[[ $HOST_IP =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die 'could not resolve host.lima.internal to IPv4'
IFS=. read -r -a OCTETS <<< "$HOST_IP"
for octet in "${OCTETS[@]}"; do
    (( 10#$octet <= 255 )) || die 'could not resolve host.lima.internal to IPv4'
done

render() {
    # Creating, deleting and replacing in one nft transaction is idempotent,
    # including the first invocation; unrelated Docker tables are preserved.
    cat <<'NFT'
table inet wrapt_host_guard
delete table inet wrapt_host_guard
table inet wrapt_host_guard {
NFT
    if [ "${#NORMALIZED[@]}" -gt 0 ]; then
        printf '  set mac_tcp_ports { type inet_service; elements = { '
        printf '%s' "${NORMALIZED[0]}"
        for ((i=1; i<${#NORMALIZED[@]}; i++)); do printf ', %s' "${NORMALIZED[i]}"; done
        printf ' } }\n'
    else
        echo '  set mac_tcp_ports { type inet_service; }'
    fi
    cat <<NFT
  chain input {
    type filter hook input priority filter; policy accept;
    iifname "hth-*" ct state established,related accept
    iifname "hth-*" udp dport 53 accept
    iifname "hth-*" tcp dport 53 accept
    iifname "hth-*" counter drop
  }
  chain output {
    type filter hook output priority filter; policy accept;
    ip daddr $HOST_IP ct state established,related accept
    ip daddr $HOST_IP udp dport { 53, 67 } accept
    ip daddr $HOST_IP tcp dport 53 accept
    ip daddr $HOST_IP counter drop
  }
  chain forward {
    type filter hook forward priority filter; policy accept;
    ip daddr $HOST_IP ct state established,related accept
    ip daddr $HOST_IP udp dport 53 accept
    ip daddr $HOST_IP tcp dport 53 accept
NFT
    if [ "${#NORMALIZED[@]}" -gt 0 ]; then
        printf '    iifname "harness-plane0" ip daddr %s tcp dport @mac_tcp_ports accept\n' "$HOST_IP"
        printf '    iifname "hth-*" ip daddr %s tcp dport @mac_tcp_ports accept\n' "$HOST_IP"
    fi
    cat <<NFT
    ip daddr $HOST_IP counter drop
  }
}
NFT
}

if [ "$PRINT" = true ]; then render; exit 0; fi
[ "$EUID" -eq 0 ] || die 'host guard must run as root inside the threads VM'
install -d -m 0755 /etc/wrapt
render > /etc/wrapt/host-guard.nft
chmod 0644 /etc/wrapt/host-guard.nft
cat > /etc/systemd/system/wrapt-host-guard.service <<'UNIT'
[Unit]
Description=Wrapt threads VM guard for Mac loopback services
DefaultDependencies=no
Wants=network-pre.target
Before=network-pre.target docker.service shutdown.target
Conflicts=shutdown.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/nft -f /etc/wrapt/host-guard.nft

[Install]
WantedBy=multi-user.target
UNIT
chmod 0644 /etc/systemd/system/wrapt-host-guard.service
systemctl daemon-reload
systemctl enable wrapt-host-guard.service
systemctl restart wrapt-host-guard.service
printf 'Applied host guard for Mac %s: VM DNS/DHCP only; plane and thread TCP ports: %s\n' "$HOST_IP" "${PORTS:-none}"
