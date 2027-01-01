#!/usr/bin/env bash
# Runs as root on the remote threads host, streamed over ssh (sudo -n bash -s -- ARGS).
#   provision.sh [--print] FORWARD_IP PORTS
#   provision.sh --check-address FORWARD_IP ADDR_FILE ROUTE_FILE   (test entry; no root)
#   provision.sh --render-daemon EXISTING_DAEMON_JSON               (test entry; no root)
# --print renders what a fresh host would receive, without root or any system tool.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }

FWD_IF=harness-fwd0
POOL=10.210.0.0/16
# Pins identical to dev/threads-vm/provision-docker.sh; the offline test compares them.
DOCKER_V='5:29.10.2-1~ubuntu.24.04~noble'
CONTAINERD_V='2.4.3-1~ubuntu.24.04~noble'
BUILDX_V='0.39.1-1~ubuntu.24.04~noble'
DOCKER_KEY_FPR=9DC858229FC7DD38854AE2D88D81803C0EBFCD88
DAEMON_JSON='{"labels": ["harness.threads-vm=true"], "default-address-pools": [{"base": "10.210.0.0/16", "size": 24}], "log-driver": "local"}'
SSHD_DROPIN=/etc/ssh/sshd_config.d/10-harness-threads.conf
RECORD=/etc/wrapt/threads-remote.conf
# Written by host-guard.sh once the guard of the recorded settings runs; deleted here first, so an
# interrupted change never leaves a marker that matches the new record.
GUARD_MARKER=/etc/wrapt/threads-remote.guard
DAEMON_FILE=/etc/docker/daemon.json
DAEMON_MERGE_RULE='an existing top-level "runtimes" object in daemon.json (for example a Sysbox registration) is kept and merged into this document with python3'
OCTET='(0|[1-9][0-9]{0,2})'

# Dotted IPv4 to a 32-bit integer; the caller has already checked the shape.
ip_to_int() {
    local a b c d
    IFS=. read -r a b c d <<< "$1"
    echo $(( (a << 24) | (b << 16) | (c << 8) | d ))
}

validate_forward_ip() {
    local ip=$1 octet
    [[ $ip =~ ^$OCTET(\.$OCTET){3}$ ]] || die 'forward address must be a dotted IPv4 address'
    IFS=. read -r -a OCTETS <<< "$ip"
    for octet in "${OCTETS[@]}"; do
        (( octet <= 255 )) || die 'forward address must be a dotted IPv4 address'
    done
    if (( OCTETS[0] == 10 )); then
        (( OCTETS[1] != 210 )) || die "forward address must be outside Docker pool $POOL"
    elif (( OCTETS[0] == 172 && OCTETS[1] >= 16 && OCTETS[1] <= 31 )) || (( OCTETS[0] == 192 && OCTETS[1] == 168 )); then
        :
    else
        die 'forward address must be a private address in 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16'
    fi
}

# Sets NORMALIZED (leading zeros stripped, duplicates rejected).
validate_ports() {
    local ports=$1 port seen
    NORMALIZED=()
    [ -n "$ports" ] || return 0
    [[ $ports =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'ports must be comma-separated TCP ports from 1 to 65535, or empty'
    IFS=, read -r -a VALUES <<< "$ports"
    for port in "${VALUES[@]}"; do
        (( 10#$port >= 1 && 10#$port <= 65535 )) || die 'ports must be from 1 to 65535'
        port=$((10#$port))
        for seen in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do
            [ "$seen" != "$port" ] || die "duplicate port $port"
        done
        NORMALIZED+=("$port")
    done
}

join_ports() {
    local out='' port
    for port in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do out+="${out:+,}$port"; done
    printf '%s' "$out"
}

# Pure function over `ip -o -4 addr show` (ADDR_FILE) and `ip -4 route show table all` (ROUTE_FILE).
check_address() {
    local fwd=$1 addr_file=$2 route_file=$3 line dev cidr ip prefix target mask net i first fwd_int
    local -a f
    fwd_int=$(ip_to_int "$fwd")
    while IFS= read -r line || [ -n "$line" ]; do
        [ -n "$line" ] || continue
        read -r -a f <<< "$line"
        dev=${f[1]-}
        dev=${dev%%@*}
        cidr=''
        for ((i=0; i<${#f[@]}; i++)); do
            if [ "${f[i]}" = inet ]; then cidr=${f[i+1]-}; break; fi
        done
        [ -n "$cidr" ] || continue
        ip=${cidr%%/*}
        prefix=${cidr#*/}
        [ "$ip" = "$fwd" ] || continue
        if [ "$dev" != "$FWD_IF" ]; then
            die "forward address $fwd is already assigned to interface $dev; choose another with WRAPT_THREADS_REMOTE_FORWARD_IP"
        fi
        [ "$prefix" = 32 ] || die "$FWD_IF carries $fwd/$prefix, expected $fwd/32; remove it with: ip addr del $fwd/$prefix dev $FWD_IF"
    done < "$addr_file"
    while IFS= read -r line || [ -n "$line" ]; do
        [ -n "$line" ] || continue
        read -r -a f <<< "$line"
        first=${f[0]}
        case $first in
            default) continue ;;
            unicast|local|broadcast|multicast|anycast|unreachable|prohibit|blackhole|throw)
                f=("${f[@]:1}")
                first=${f[0]-}
                ;;
        esac
        [[ ${first-} =~ ^$OCTET(\.$OCTET){3}(/[0-9]{1,2})?$ ]] || continue
        target=${first%%/*}
        prefix=32
        case $first in */*) prefix=${first#*/} ;; esac
        (( prefix <= 32 )) || continue
        (( prefix > 0 )) || continue
        dev=''
        for ((i=0; i<${#f[@]}; i++)); do
            if [ "${f[i]}" = dev ]; then dev=${f[i+1]-}; break; fi
        done
        [ "$dev" != "$FWD_IF" ] || continue
        mask=$(( (0xFFFFFFFF << (32 - prefix)) & 0xFFFFFFFF ))
        net=$(( $(ip_to_int "$target") & mask ))
        if (( (fwd_int & mask) == net )); then
            die "a route for $first${dev:+ on $dev} already covers forward address $fwd; choose another with WRAPT_THREADS_REMOTE_FORWARD_IP"
        fi
    done < "$route_file"
}

# Prints the daemon.json to install: DAEMON_JSON, plus the top-level "runtimes" object of the
# existing file EXISTING when it has one (a Sysbox registration must survive). The output is a
# function of both, so a repeat run renders the same bytes and Docker is not restarted.
render_daemon_json() {
    local existing=$1
    if [ -f "$existing" ] && grep -q '"runtimes"' "$existing"; then
        command -v python3 >/dev/null 2>&1 || die 'python3 is required to keep the runtimes of /etc/docker/daemon.json'
        python3 -c '
import json, sys
doc = json.loads(sys.argv[1])
try:
    with open(sys.argv[2]) as f:
        old = json.load(f)
except ValueError:
    old = {}
runtimes = old.get("runtimes") if isinstance(old, dict) else None
if isinstance(runtimes, dict) and runtimes:
    doc["runtimes"] = runtimes
print(json.dumps(doc))
' "$DAEMON_JSON" "$existing"
    else
        printf '%s\n' "$DAEMON_JSON"
    fi
}

render_docker_plan() {
    cat <<EOF
Docker Engine from https://download.docker.com/linux/ubuntu (noble stable), only the packages that are missing or older:
  apt key check: gpg --show-keys --with-colons /etc/apt/keyrings/docker.asc | grep -q '^fpr:::::::::$DOCKER_KEY_FPR:'
  deb [arch=\$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable
  apt-get install -y "docker-ce=$DOCKER_V" "docker-ce-cli=$DOCKER_V" "containerd.io=$CONTAINERD_V" "docker-buildx-plugin=$BUILDX_V"
EOF
}

render_forward_unit() {
    cat <<EOF
[Unit]
Description=Wrapt threads forward address $1
DefaultDependencies=no
After=network-pre.target
Before=ssh.service ssh.socket docker.service shutdown.target
Conflicts=shutdown.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'ip link show $FWD_IF >/dev/null 2>&1 || ip link add $FWD_IF type dummy'
ExecStart=/usr/sbin/ip addr replace $1/32 dev $FWD_IF
ExecStart=/usr/sbin/ip link set $FWD_IF up

[Install]
WantedBy=multi-user.target
EOF
}

render_sshd_dropin() {
    local fwd=$1 line='' port
    for port in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do line+="${line:+ }$fwd:$port"; done
    cat <<EOF
# Managed by dev/threads-remote.sh provision. Do not edit by hand.
GatewayPorts clientspecified
PermitListen ${line:-none}
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
AllowAgentForwarding no
X11Forwarding no
ClientAliveInterval 15
ClientAliveCountMax 3
EOF
}

render_record() {
    printf 'FORWARD_IP=%s\nPORTS=%s\n' "$1" "$(join_ports)"
}

render_print() {
    local fwd=$1 port
    echo '### docker'
    render_docker_plan
    echo
    echo '### daemon.json (/etc/docker/daemon.json)'
    echo "$DAEMON_JSON"
    echo "merge rule: $DAEMON_MERGE_RULE"
    echo
    echo '### forward address unit (/etc/systemd/system/wrapt-forward-address.service)'
    render_forward_unit "$fwd"
    echo
    echo "### sshd drop-in ($SSHD_DROPIN)"
    render_sshd_dropin "$fwd"
    echo
    echo '### ufw commands (fresh host)'
    echo "ufw allow <each port from sshd -T>/tcp comment 'harness-threads ssh'"
    echo 'ufw default deny incoming'
    echo 'ufw default allow outgoing'
    for port in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do
        echo "ufw allow proto tcp from $POOL to $fwd port $port comment harness-threads"
    done
    echo 'ufw --force enable'
    echo
    echo "### record ($RECORD)"
    render_record "$fwd"
}

# ---- real provisioning ----

OLD_IP=''
OLD_PORTS=''
read_record() {
    local line value
    [ -f "$RECORD" ] || return 0
    while IFS= read -r line || [ -n "$line" ]; do
        value=${line#*=}
        case $line in
            FORWARD_IP=*) if [[ $value =~ ^$OCTET(\.$OCTET){3}$ ]]; then OLD_IP=$value; fi ;;
            PORTS=*) if [[ $value =~ ^([0-9]{1,5}(,[0-9]{1,5})*)?$ ]]; then OLD_PORTS=$value; fi ;;
        esac
    done < "$RECORD"
    return 0
}

preflight() {
    local id version arch
    [ "$EUID" -eq 0 ] || die 'provision must run as root on the threads host (ssh <alias> sudo -n bash -s)'
    [ -r /etc/os-release ] || die '/etc/os-release is missing'
    # shellcheck disable=SC1091
    id=$(. /etc/os-release && echo "${ID-}")
    # shellcheck disable=SC1091
    version=$(. /etc/os-release && echo "${VERSION_ID-}")
    if [ "$id" != ubuntu ] || [ "$version" != 24.04 ]; then
        die "the threads host must run Ubuntu 24.04, found ${id:-unknown} ${version:-unknown}"
    fi
    [ -d /run/systemd/system ] || die 'systemd must be the init system'
    arch=$(dpkg --print-architecture)
    case $arch in amd64|arm64) ;; *) die "unsupported architecture $arch (amd64 or arm64)" ;; esac
}

# Docker's unit allows three starts in a minute, and on a computer that has just come up its own start
# and those of the package have used them. The socket restarts too: one that is left from Ubuntu's
# Docker counts as running and no longer works. A person who has to help needs Docker's own reason,
# which systemctl does not print.
restart_docker() {
    systemctl reset-failed docker.service docker.socket || true
    if ! systemctl restart docker.socket docker.service; then
        journalctl -u docker.service --no-pager -n 20 -o cat >&2 || true
        die 'Docker does not start; the lines above are from its log'
    fi
}

# Of these packages (name=version), the ones that are missing or older here. Never one that is newer: this
# computer may have a newer Docker of its own, and an older one would stop it or what runs in it.
missing_or_older() {
    local package have
    for package in "$@"; do
        have=$(dpkg-query -W -f='${db:Status-Status} ${Version}' "${package%%=*}" 2>/dev/null) || have=''
        if [ "${have%% *}" = installed ] && dpkg --compare-versions "${have#* }" ge "${package#*=}"; then continue; fi
        echo "$package"
    done
}

install_docker() {
    local wanted
    DOCKER_CHANGED=false
    wanted=$(missing_or_older "docker-ce=$DOCKER_V" "docker-ce-cli=$DOCKER_V" "containerd.io=$CONTAINERD_V" "docker-buildx-plugin=$BUILDX_V")
    if [ -n "$wanted" ]; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update
        apt-get install -y ca-certificates curl gnupg
        install -m 0755 -d /etc/apt/keyrings
        curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
        # Trust only Docker's expected signing key, scoped to this apt repository.
        gpg --show-keys --with-colons /etc/apt/keyrings/docker.asc | grep -q "^fpr:::::::::$DOCKER_KEY_FPR:" \
            || die 'Docker apt signing key fingerprint mismatch'
        echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" > /etc/apt/sources.list.d/docker.list
        apt-get update
        # shellcheck disable=SC2086 # one word for each package
        apt-get install -y $wanted
        DOCKER_CHANGED=true
    fi
    mkdir -p /etc/docker
    render_daemon_json "$DAEMON_FILE" > "$DAEMON_FILE.new"
    if cmp -s "$DAEMON_FILE.new" "$DAEMON_FILE"; then
        rm -f "$DAEMON_FILE.new"
    else
        mv "$DAEMON_FILE.new" "$DAEMON_FILE"
        DOCKER_CHANGED=true
    fi
    # The daemon must never listen on TCP; a drop-in could add it.
    if systemctl cat docker.service | grep -Eq 'tcp://|-H[ =]*tcp'; then
        die 'docker.service (or a drop-in) configures a TCP listener; remove it'
    fi
    systemctl enable docker.service
    if [ "$DOCKER_CHANGED" = true ]; then
        # Only a changed configuration or a fresh install restarts Docker: a repeat run must not kill running threads.
        restart_docker
    else
        systemctl is-active --quiet docker.service || restart_docker
    fi
}

install_forward_unit() {
    local fwd=$1 unit=/etc/systemd/system/wrapt-forward-address.service
    render_forward_unit "$fwd" > "$unit"
    chmod 0644 "$unit"
    systemctl daemon-reload
    systemctl enable wrapt-forward-address.service
    if [ -n "$OLD_IP" ] && [ "$OLD_IP" != "$fwd" ]; then
        ip addr del "$OLD_IP/32" dev "$FWD_IF" 2>/dev/null || true
    fi
    systemctl restart wrapt-forward-address.service
}

SSHD_BACKUP=''
restore_sshd_dropin() {
    if [ -n "$SSHD_BACKUP" ]; then mv "$SSHD_BACKUP" "$SSHD_DROPIN"; else rm -f "$SSHD_DROPIN"; fi
}

install_sshd_dropin() {
    local fwd=$1 new="$SSHD_DROPIN.new" shown
    install -d -m 0755 /etc/ssh/sshd_config.d
    render_sshd_dropin "$fwd" > "$new"
    chmod 0644 "$new"
    SSHD_BACKUP=''
    if [ -e "$SSHD_DROPIN" ]; then
        SSHD_BACKUP=$(mktemp)
        cp -p "$SSHD_DROPIN" "$SSHD_BACKUP"
    fi
    mv "$new" "$SSHD_DROPIN"
    if ! sshd -t; then
        restore_sshd_dropin
        die 'sshd -t rejected the new drop-in; the previous configuration was restored'
    fi
    shown=$(sshd -T | tr '[:upper:]' '[:lower:]')
    if ! grep -Fxq 'gatewayports clientspecified' <<< "$shown"; then
        restore_sshd_dropin
        die 'sshd does not apply the drop-in (is there an Include for sshd_config.d?); the previous configuration was restored'
    fi
    if [ -n "$SSHD_BACKUP" ]; then rm -f "$SSHD_BACKUP"; fi
    # Reload keeps existing sessions, including the one this script runs over. Never restart.
    if systemctl is-active --quiet ssh.service; then systemctl reload ssh.service; fi
}

ufw_run() {
    local out
    if ! out=$("$@" 2>&1); then
        echo "$out" >&2
        die "command failed: $*"
    fi
}

configure_ufw() {
    local fwd=$1 port out
    local -a old_list=()
    if ! command -v ufw >/dev/null 2>&1; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update
        apt-get install -y ufw
    fi
    # sshd's own ports, never assumed to be 22. Allowed before the default deny, so an
    # already-active ufw never refuses SSH, even for a moment.
    while IFS= read -r port; do
        [[ $port =~ ^[0-9]+$ ]] || continue
        ufw_run ufw allow "$port/tcp" comment 'harness-threads ssh'
    done < <(sshd -T | awk '$1 == "port" { print $2 }')
    ufw_run ufw default deny incoming
    ufw_run ufw default allow outgoing
    # Rules of the previous provision that are no longer wanted.
    if [ -n "$OLD_IP" ] && [ -n "$OLD_PORTS" ]; then
        IFS=, read -r -a old_list <<< "$OLD_PORTS"
        for port in "${old_list[@]}"; do
            if ! out=$(ufw delete allow proto tcp from "$POOL" to "$OLD_IP" port "$port" 2>&1); then
                [[ $out == *'Could not delete non-existent rule'* ]] || { echo "$out" >&2; die 'could not delete an earlier harness-threads rule'; }
            fi
        done
    fi
    for port in ${NORMALIZED[@]+"${NORMALIZED[@]}"}; do
        ufw_run ufw allow proto tcp from "$POOL" to "$fwd" port "$port" comment harness-threads
    done
    ufw_run ufw --force enable
}

add_docker_group() {
    if [ -n "${SUDO_USER-}" ] && [ "$SUDO_USER" != root ] && id "$SUDO_USER" >/dev/null 2>&1; then
        usermod -aG docker "$SUDO_USER"
    fi
}

write_record() {
    install -d -m 0755 /etc/wrapt
    rm -f "$GUARD_MARKER"
    render_record "$1" > "$RECORD.new"
    chmod 0644 "$RECORD.new"
    mv "$RECORD.new" "$RECORD"
}

# ---- entry ----

if [ "${1-}" = --check-address ]; then
    [ "$#" -eq 4 ] || die 'usage: provision.sh --check-address FORWARD_IP ADDR_FILE ROUTE_FILE'
    validate_forward_ip "$2"
    { [ -r "$3" ] && [ -r "$4" ]; } || die 'address and route files must be readable'
    check_address "$2" "$3" "$4"
    exit 0
fi

if [ "${1-}" = --render-daemon ]; then
    [ "$#" -eq 2 ] || die 'usage: provision.sh --render-daemon EXISTING_DAEMON_JSON'
    render_daemon_json "$2"
    exit 0
fi

PRINT=false
if [ "${1-}" = --print ]; then PRINT=true; shift; fi
[ "$#" -eq 2 ] || die 'usage: provision.sh [--print] FORWARD_IP PORTS (comma-separated TCP ports, possibly empty)'
FORWARD_IP=$1
validate_forward_ip "$FORWARD_IP"
validate_ports "$2"

if [ "$PRINT" = true ]; then render_print "$FORWARD_IP"; exit 0; fi

preflight
read_record
ADDR_FILE=$(mktemp)
ROUTE_FILE=$(mktemp)
trap 'rm -f "$ADDR_FILE" "$ROUTE_FILE"' EXIT
ip -o -4 addr show > "$ADDR_FILE"
ip -4 route show table all > "$ROUTE_FILE"
check_address "$FORWARD_IP" "$ADDR_FILE" "$ROUTE_FILE"
echo 'preflight and address check passed'
rm -f "$GUARD_MARKER"
install_docker
install_forward_unit "$FORWARD_IP"
install_sshd_dropin "$FORWARD_IP"
configure_ufw "$FORWARD_IP"
add_docker_group
write_record "$FORWARD_IP"
printf 'Provisioned threads host: forward address %s, thread TCP ports: %s\n' "$FORWARD_IP" "$(join_ports)"
