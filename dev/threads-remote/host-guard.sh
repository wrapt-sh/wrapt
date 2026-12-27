#!/usr/bin/env bash
# Runs as root on the remote threads host, streamed over ssh (sudo -n bash -s -- ARGS).
# --print renders the same rules without root, nft or host configuration writes;
# --print-unit renders the systemd unit the same way, --print-marker the guard marker.
# Threads reach only the forward address and its allowed TCP ports on this host.
# threads_out drops private ranges before the port-53 accepts, so DNS reaches public resolvers only.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
PRINT=false
PRINT_UNIT=false
PRINT_MARKER=false
if [ "${1-}" = --print ]; then PRINT=true; shift
elif [ "${1-}" = --print-unit ]; then PRINT_UNIT=true; shift
elif [ "${1-}" = --print-marker ]; then PRINT_MARKER=true; shift; fi
[ "$#" -eq 2 ] || die 'usage: host-guard.sh [--print | --print-unit | --print-marker] FORWARD_IP PORTS (comma-separated TCP ports, possibly empty)'
FORWARD_IP=$1
PORTS=$2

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
NORMALIZED=()
if [ -n "$PORTS" ]; then
    [[ $PORTS =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a VALUES <<< "$PORTS"
    for port in "${VALUES[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
        port=$((10#$port))
        for seen in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do
            [ "$seen" != "$port" ] || die "duplicate port $port"
        done
        NORMALIZED+=("$port")
    done
fi

GUARD_MARKER=/etc/wrapt/threads-remote.guard
# The settings of the guard that is running; written only after the unit restarted, so the
# probe of `wrapt runner remote setup` can tell a guard that matches the record from an older one.
render_marker() {
    printf 'FORWARD_IP=%s\nPORTS=%s\n' "$FORWARD_IP" "$(IFS=,; echo "${NORMALIZED[*]-}")"
}

render() {
    # Creating, deleting and replacing in one nft transaction is idempotent,
    # including the first invocation; unrelated Docker tables are preserved.
    cat <<'NFT'
table inet wrapt_host_guard
delete table inet wrapt_host_guard
table inet wrapt_host_guard {
NFT
    if [ "${#NORMALIZED[@]}" -gt 0 ]; then
        printf '  set forward_tcp_ports { type inet_service; elements = { '
        printf '%s' "${NORMALIZED[0]}"
        for ((i=1; i<${#NORMALIZED[@]}; i++)); do printf ', %s' "${NORMALIZED[i]}"; done
        printf ' } }\n'
    else
        echo '  set forward_tcp_ports { type inet_service; }'
    fi
    cat <<'NFT'
  chain from_threads {
    ct state established,related accept
NFT
    if [ "${#NORMALIZED[@]}" -gt 0 ]; then
        printf '    ip daddr %s tcp dport @forward_tcp_ports accept\n' "$FORWARD_IP"
    fi
    cat <<'NFT'
    counter drop
  }
  chain threads_out {
    meta nfproto ipv6 counter drop
    ip daddr 10.210.0.0/16 accept
    ip daddr { 169.254.0.0/16, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, 127.0.0.0/8 } counter drop
    tcp dport 53 accept
    udp dport 53 accept
  }
NFT
    cat <<NFT
  chain input {
    type filter hook input priority filter; policy accept;
    iifname "hth-*" jump from_threads
    iifname "harness-plane0" jump from_threads
    iifname != "lo" ip daddr $FORWARD_IP counter drop
  }
  chain output {
    type filter hook output priority filter; policy accept;
    ip daddr $FORWARD_IP ct state established,related accept
    ip daddr $FORWARD_IP counter drop
  }
  chain forward {
    type filter hook forward priority filter; policy accept;
    iifname "hth-*" jump threads_out
    iifname "harness-plane0" jump threads_out
  }
}
NFT
}

# The guard needs neither the dummy interface nor its address (the rules match by name and
# destination), so it is not ordered after wrapt-forward-address.service: that unit is
# After=network-pre.target and the guard is Before=network-pre.target, which would be a cycle.
render_unit() {
    cat <<'UNIT'
[Unit]
Description=Wrapt threads host guard for the forward address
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
}

if [ "$PRINT_MARKER" = true ]; then render_marker; exit 0; fi
if [ "$PRINT" = true ]; then render; exit 0; fi
if [ "$PRINT_UNIT" = true ]; then render_unit; exit 0; fi
[ "$EUID" -eq 0 ] || die 'host guard must run as root on the threads host'
install -d -m 0755 /etc/wrapt
render > /etc/wrapt/host-guard.nft
chmod 0644 /etc/wrapt/host-guard.nft
nft -c -f /etc/wrapt/host-guard.nft
render_unit > /etc/systemd/system/wrapt-host-guard.service
chmod 0644 /etc/systemd/system/wrapt-host-guard.service
systemctl daemon-reload
systemctl enable wrapt-host-guard.service
systemctl restart wrapt-host-guard.service
# Only now is the guard of these settings running.
render_marker > "$GUARD_MARKER.new"
chmod 0644 "$GUARD_MARKER.new"
mv "$GUARD_MARKER.new" "$GUARD_MARKER"
printf 'Applied host guard for forward address %s: thread TCP ports: %s\n' "$FORWARD_IP" "${PORTS:-none}"
