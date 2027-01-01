#!/usr/bin/env bash
# Wrapt installer (OV4b), runner mode. Served by Wrapt at /runner/install.sh and embedded in the
# cloud-init block Wrapt renders. One self-contained file: the Docker, forward-address and host
# guard logic is copied from dev/threads-remote/provision.sh and host-guard.sh, the console relay
# from dev/console/relay.sh.
#
#   wrapt-install.sh --runner [--server URL [--pairing-token-file FILE]]
#       (--release VERSION | --sandbox-url URL --sandbox-sha256 HEX | --sandbox-binary PATH)
#       --thread-image REF@sha256:DIGEST [--without-claude] [--kind docker] [--pair-port 8097]
#       [--forward-ip 10.209.255.1] [--ports 8081,8091]
#
#       --release takes wrapt-sandbox for this machine's processor from that release of Wrapt and
#       compares it with the release's SHA256SUMS (WRAPT_INSTALL_BASE_URL: another address with the
#       same files). The thread image holds no software that only its maker may pass on: after the
#       download its own step (add-layers.sh) fetches the agents from their makers onto this machine.
#       --without-claude leaves out Claude Code and the Claude Agent SDK.
#
#   wrapt-install.sh --runner --wait-for-wrapt --pairing-token-file FILE --wrapt-key 'ssh-ed25519 ...'
#       (the same sandbox and image options)
#       For a server Wrapt created while it has no address of its own (OV4d2): no --server. Wrapt
#       dials this server on the pair port with the one-time token and its public key, both
#       provisioned here; the token is copied into the state directory (0600), Wrapt's key is
#       written beside it (0644, not a secret).
#
#   wrapt-install.sh --runner ... --home [--server-image-repository REPO] [--web-image-repository REPO]
#       Opt-in, Docker kind only: also installs the root helper that can turn this machine into
#       Wrapt's home (OV4g2): wrapt-home.path and wrapt-home.service, /var/lib/wrapt-home, the
#       spool directory the runner agent writes requests to, /etc/wrapt/home.conf with the two image
#       repositories the helper may pull from (defaults ghcr.io/wrapt-sh/wrapt and
#       ghcr.io/wrapt-sh/wrapt-web), and the Docker Compose plugin. Without --home none of it exists.
#
# No secret is ever put in argv or logged: the pairing token comes from a file or the terminal.
# WRAPT_INSTALL_TEST_ROOT=<dir> (tests only) skips the root check and prefixes every written path.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
say() { echo "wrapt-install: $*"; }

R=${WRAPT_INSTALL_TEST_ROOT:-}
CONSOLE=${WRAPT_INSTALL_CONSOLE:-$R/dev/console}

FWD_IF=harness-fwd0
POOL=10.210.0.0/16
DOCKER_V_SUFFIX='ubuntu.24.04~noble'
DOCKER_KEY_FPR=9DC858229FC7DD38854AE2D88D81803C0EBFCD88
DAEMON_JSON='{"labels": ["harness.threads-vm=true"], "default-address-pools": [{"base": "10.210.0.0/16", "size": 24}], "log-driver": "local"}'
RELAY_NAME=workplace-tunnel
RELAY_IMAGE='haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b'
PLANE_NET=harness-plane-out
PLANE_BRIDGE=harness-plane0
RUNNER_USER=wrapt-runner
STATE_DIR=/var/lib/wrapt-runner
RUN_DIR=/run/wrapt-runner
BIN=/usr/local/bin/wrapt-sandbox
HOME_DIR=/var/lib/wrapt-home
HOME_SPOOL=$STATE_DIR/home-request
HOME_CONF=/etc/wrapt/home.conf
OCTET='(0|[1-9][0-9]{0,2})'

usage() {
    cat >&2 <<'USAGE'
usage: wrapt-install.sh --runner [--server URL [--pairing-token-file FILE]]
         (--release VERSION | --sandbox-url URL --sandbox-sha256 HEX | --sandbox-binary PATH)
         --thread-image REF@sha256:DIGEST [--without-claude]
         [--kind docker|lima] [--pair-port PORT]
         [--forward-ip IP] [--ports 8081,8091]
         [--home [--server-image-repository REPO] [--web-image-repository REPO]]
       wrapt-install.sh --runner --wait-for-wrapt --pairing-token-file FILE
         --wrapt-key 'ssh-ed25519 KEY [comment]' (and the sandbox and image options)
USAGE
}

# ---- arguments ----
RUNNER=false
SERVER=''
TOKEN_FILE=''
WAIT=false
WRAPT_KEY=''
RELEASE=''
SANDBOX_URL=''
SANDBOX_SHA=''
SANDBOX_BIN=''
IMAGE=''
WITHOUT_CLAUDE=false
KIND=docker
PAIR_PORT=8097
FORWARD_IP=10.209.255.1
PORTS=8081,8091
HOME_HELPER=false
SERVER_REPO=''
WEB_REPO=''

need_value() { if [ "$#" -lt 2 ] || [ -z "$2" ]; then die "$1 needs a value"; fi; }

for arg in "$@"; do
    case $arg in
        server|desktop|--desktop) echo "wrapt-install: the $arg mode is not available in this release" >&2; exit 2 ;;
    esac
done
while [ "$#" -gt 0 ]; do
    case $1 in
        --runner) RUNNER=true; shift ;;
        --server) need_value "$@"; SERVER=$2; shift 2 ;;
        --pairing-token-file) need_value "$@"; TOKEN_FILE=$2; shift 2 ;;
        --wait-for-wrapt) WAIT=true; shift ;;
        --wrapt-key) need_value "$@"; WRAPT_KEY=$2; shift 2 ;;
        --release) need_value "$@"; RELEASE=$2; shift 2 ;;
        --sandbox-url) need_value "$@"; SANDBOX_URL=$2; shift 2 ;;
        --sandbox-sha256) need_value "$@"; SANDBOX_SHA=$2; shift 2 ;;
        --sandbox-binary) need_value "$@"; SANDBOX_BIN=$2; shift 2 ;;
        --thread-image) need_value "$@"; IMAGE=$2; shift 2 ;;
        --without-claude) WITHOUT_CLAUDE=true; shift ;;
        --kind) need_value "$@"; KIND=$2; shift 2 ;;
        --pair-port) need_value "$@"; PAIR_PORT=$2; shift 2 ;;
        --forward-ip) need_value "$@"; FORWARD_IP=$2; shift 2 ;;
        --ports) need_value "$@"; PORTS=$2; shift 2 ;;
        --home) HOME_HELPER=true; shift ;;
        --server-image-repository) need_value "$@"; SERVER_REPO=$2; shift 2 ;;
        --web-image-repository) need_value "$@"; WEB_REPO=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage; die "unknown argument: $1" ;;
    esac
done
if [ "$RUNNER" != true ]; then
    usage
    echo 'wrapt-install: only the --runner mode is available in this release (server and desktop come later)' >&2
    exit 2
fi

# ---- validation (before anything is touched) ----
if [ "$HOME_HELPER" = true ] && [ "$KIND" != docker ]; then
    die '--home works with --kind docker only'
fi
if [ "$HOME_HELPER" != true ] && { [ -n "$SERVER_REPO" ] || [ -n "$WEB_REPO" ]; }; then
    die '--server-image-repository and --web-image-repository only work with --home'
fi
SERVER_REPO=${SERVER_REPO:-ghcr.io/wrapt-sh/wrapt}
WEB_REPO=${WEB_REPO:-ghcr.io/wrapt-sh/wrapt-web}
# A repository only: host[:port]/path, lowercase, no tag and no digest.
REPO_RE='^[a-z0-9][a-z0-9._-]*(:[0-9]{1,5})?(/[a-z0-9][a-z0-9._-]*)+$'
if [ "$HOME_HELPER" = true ]; then
    [[ $SERVER_REPO =~ $REPO_RE ]] || die '--server-image-repository must be an image repository such as ghcr.io/org/name (no tag, no digest)'
    [[ $WEB_REPO =~ $REPO_RE ]] || die '--web-image-repository must be an image repository such as ghcr.io/org/name (no tag, no digest)'
fi
case $KIND in
    docker) ;;
    host) die 'a paired machine runs threads in Docker or Lima only' ;;
    lima) die '--kind lima is not available on Linux in this release; use --kind docker' ;;
    *) die "unknown --kind $KIND (docker)" ;;
esac
[ "$PORTS" = 8081,8091 ] || die '--ports is fixed to 8081,8091'
[[ $PAIR_PORT =~ ^[0-9]{1,5}$ ]] || die '--pair-port must be a TCP port'
(( 10#$PAIR_PORT >= 1 && 10#$PAIR_PORT <= 65535 )) || die '--pair-port must be a TCP port'
PAIR_PORT=$((10#$PAIR_PORT))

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
validate_forward_ip "$FORWARD_IP"
# The core records http://10.209.255.1:8081 as the guests' core address (ADR-0092), so the
# forwards can only live there.
[ "$FORWARD_IP" = 10.209.255.1 ] || die '--forward-ip must be 10.209.255.1: paired profiles tell guests to dial it'

if [ -n "$SERVER" ]; then
    # The unit file carries the URL, and systemd expands %; keep it to plain URL characters.
    [[ $SERVER =~ ^https?://[A-Za-z0-9._~:/?\&=@+,-]+$ ]] || die '--server must be an http(s) URL of plain characters'
    server_host=${SERVER#*://}
    server_host=${server_host%%[/?#]*}
    server_host=${server_host##*@}
    case $server_host in
        \[*) server_host=${server_host%%]*}; server_host=${server_host#\[} ;;
        *) server_host=${server_host%%:*} ;;
    esac
    case $SERVER in
        https://*) ;;
        *)
            case $server_host in
                localhost|127.*|::1) ;;
                *) die "--server must be https (http is accepted only for a loopback host), got $SERVER" ;;
            esac ;;
    esac
elif [ -n "$TOKEN_FILE" ] && [ "$WAIT" != true ]; then
    die '--pairing-token-file only works with --server'
fi
if [ "$WAIT" = true ]; then
    [ -z "$SERVER" ] || die '--wait-for-wrapt and --server cannot be used together: Wrapt dials this server, it does not call Wrapt'
    [ -n "$WRAPT_KEY" ] || die '--wait-for-wrapt needs --wrapt-key (Wrapt public key, one ssh-ed25519 line)'
    # One ssh-ed25519 line of plain characters: the key goes into a file and the agent parses it.
    # The blob of an Ed25519 key is always the same 68 base64 characters, no padding.
    [[ $WRAPT_KEY =~ ^ssh-ed25519\ AAAAC3NzaC1lZDI1NTE5[A-Za-z0-9+/]{48}(\ [A-Za-z0-9._@+=,:/-]+)*$ ]] \
        || die '--wrapt-key must be exactly one ssh-ed25519 public key line (ssh-ed25519 KEY [comment], plain characters)'
    [ -n "$TOKEN_FILE" ] || die '--wait-for-wrapt needs --pairing-token-file (the one-time token Wrapt dials with)'
elif [ -n "$WRAPT_KEY" ]; then
    die '--wrapt-key only works with --wait-for-wrapt'
fi
if [ -n "$RELEASE" ]; then
    if [ -n "$SANDBOX_URL" ] || [ -n "$SANDBOX_BIN" ]; then die 'give --release or the program itself (--sandbox-url, --sandbox-binary), not both'; fi
    [[ $RELEASE =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die '--release must be a version such as 0.1.0'
elif [ -n "$SANDBOX_BIN" ]; then
    [ -z "$SANDBOX_URL" ] || die 'give --sandbox-binary or --sandbox-url, not both'
    [ -f "$SANDBOX_BIN" ] || die "--sandbox-binary $SANDBOX_BIN is not a file"
elif [ -n "$SANDBOX_URL" ]; then
    [ -n "$SANDBOX_SHA" ] || die '--sandbox-url needs --sandbox-sha256 (the SHA-256 of the binary)'
    [[ $SANDBOX_SHA =~ ^[0-9a-fA-F]{64}$ ]] || die '--sandbox-sha256 must be 64 hex digits'
    [[ $SANDBOX_URL =~ ^https?://[^[:space:]]+$ ]] || die '--sandbox-url must be an http(s) URL'
else
    die 'give --release, or --sandbox-url with --sandbox-sha256, or --sandbox-binary'
fi
[ -n "$IMAGE" ] || die '--thread-image REF@sha256:DIGEST is required'
[[ $IMAGE =~ ^[A-Za-z0-9._/:-]+@sha256:[0-9a-f]{64}$ ]] || die '--thread-image must be pinned by digest (REF@sha256:<64 hex digits>)'
if [ -n "$TOKEN_FILE" ]; then
    if [ ! -f "$TOKEN_FILE" ] || [ ! -r "$TOKEN_FILE" ]; then die "pairing token file $TOKEN_FILE is not readable"; fi
fi

# ---- preconditions ----
OS_ID=''
OS_VERSION=''
OS_CODENAME=''
ARCH=''
preflight() {
    local machine
    if [ -z "$R" ]; then [ "$(id -u)" -eq 0 ] || die 'the installer must run as root (use sudo)'; fi
    [ -r "$R/etc/os-release" ] || die '/etc/os-release is missing'
    # shellcheck disable=SC1091,SC1090
    OS_ID=$(. "$R/etc/os-release" && echo "${ID-}")
    # shellcheck disable=SC1091,SC1090
    OS_VERSION=$(. "$R/etc/os-release" && echo "${VERSION_ID-}")
    # shellcheck disable=SC1091,SC1090
    OS_CODENAME=$(. "$R/etc/os-release" && echo "${VERSION_CODENAME-}")
    if [ "$OS_ID" != ubuntu ] || [ "$OS_VERSION" != 24.04 ]; then
        die "This release installs runners on Ubuntu 24.04 only (found ${OS_ID:-unknown} ${OS_VERSION:-unknown})"
    fi
    OS_CODENAME=noble
    [ -d "$R/run/systemd/system" ] || die 'systemd must be the init system'
    machine=$(uname -m)
    case $machine in
        x86_64|amd64) ARCH=amd64 ;;
        aarch64|arm64) ARCH=arm64 ;;
        *) die "unsupported architecture $machine (amd64 or arm64)" ;;
    esac
}

# ---- Docker, as provision.sh does ----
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

# Ubuntu has a Docker of its own. Its packages and Docker's cannot be mixed: apt would remove the
# running Docker and then stop halfway, with everything that runs in it.
refuse_ubuntu_docker() {
    local package found=''
    for package in docker.io docker-compose-v2 docker-buildx podman-docker; do
        [ "$(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null || true)" != installed ] || found="$found $package"
    done
    [ -z "$found" ] || die "the Docker of this machine comes from Ubuntu, and a runner needs the one from Docker itself. Remove Ubuntu's with \"sudo apt-get remove$found\" and run this command again, which installs the other one. Your containers, images and volumes stay, but nothing in them runs until then."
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

# When Ubuntu's docker.io is removed, it leaves a script in Docker's folder, and purging the package later runs
# it: it deletes everything there, also the volumes of the Docker that is in use by then, such as Wrapt's database.
# Without the script the purge still works and deletes nothing. While that package is installed, or when the new
# Docker does not answer, the script stays.
keep_docker_data() {
    local script=/var/lib/docker/nuke-graph-directory.sh
    [ -f "$R$script" ] || return 0
    [ "$(dpkg-query -W -f='${db:Status-Status}' docker.io 2>/dev/null || true)" = config-files ] || return 0
    docker version >/dev/null 2>&1 || return 0
    rm -f "$R$script"
    say "removed $script, which Ubuntu's Docker left behind: purging its old package would have run it and deleted all your volumes. If you purge that package, run \"sudo systemctl enable docker\" afterwards: the purge also stops Docker from starting with the machine"
}

install_docker() {
    local wanted changed=false v c b url distro
    # Also when Docker's own packages are current: its Compose, which --home installs, meets Ubuntu's.
    refuse_ubuntu_docker
    v="5:29.10.2-1~$DOCKER_V_SUFFIX"
    c="2.4.3-1~$DOCKER_V_SUFFIX"
    b="0.39.1-1~$DOCKER_V_SUFFIX"
    distro=ubuntu
    wanted=$(missing_or_older "docker-ce=$v" "docker-ce-cli=$v" "containerd.io=$c" "docker-buildx-plugin=$b")
    if [ -n "$wanted" ]; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update
        apt-get install -y ca-certificates curl gnupg
        install -d -m 0755 "$R/etc/apt/keyrings"
        url=https://download.docker.com/linux/$distro/gpg
        curl -fsSL "$url" -o "$R/etc/apt/keyrings/docker.asc"
        gpg --show-keys --with-colons "$R/etc/apt/keyrings/docker.asc" | grep -q "^fpr:::::::::$DOCKER_KEY_FPR:" \
            || die 'Docker apt signing key fingerprint mismatch'
        mkdir -p "$R/etc/apt/sources.list.d"
        echo "deb [arch=$ARCH signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/$distro $OS_CODENAME stable" > "$R/etc/apt/sources.list.d/docker.list"
        apt-get update
        # shellcheck disable=SC2086 # one word for each package
        apt-get install -y $wanted
        changed=true
    fi
    mkdir -p "$R/etc/docker"
    render_daemon_json "$R/etc/docker/daemon.json" > "$R/etc/docker/daemon.json.new"
    if cmp -s "$R/etc/docker/daemon.json.new" "$R/etc/docker/daemon.json" 2>/dev/null; then
        rm -f "$R/etc/docker/daemon.json.new"
    else
        mv "$R/etc/docker/daemon.json.new" "$R/etc/docker/daemon.json"
        changed=true
    fi
    if systemctl cat docker.service | grep -Eq 'tcp://|-H[ =]*tcp'; then
        die 'docker.service (or a drop-in) configures a TCP listener; remove it'
    fi
    systemctl enable docker.service
    if [ "$changed" = true ]; then
        # Only a changed configuration or a fresh install restarts Docker: a repeat run must not kill running threads.
        restart_docker
    else
        systemctl is-active --quiet docker.service || restart_docker
    fi
    keep_docker_data
}

# DAEMON_JSON merged over every top-level key of an existing file (a Sysbox "runtimes", a mirror,
# a log driver): the installer's own keys take the installer's values, nothing else is dropped.
render_daemon_json() {
    local existing=$1
    if [ -s "$existing" ]; then
        command -v python3 >/dev/null 2>&1 || die 'python3 is required to keep the settings of /etc/docker/daemon.json'
        python3 -c '
import json, sys
doc = json.loads(sys.argv[1])
try:
    with open(sys.argv[2]) as f:
        old = json.load(f)
except ValueError:
    old = {}
if not isinstance(old, dict):
    old = {}
old.update(doc)
print(json.dumps(old))
' "$DAEMON_JSON" "$existing"
    else
        printf '%s\n' "$DAEMON_JSON"
    fi
}

# ---- forward address and host guard, as provision.sh and host-guard.sh do ----
install_forward_unit() {
    local unit=$R/etc/systemd/system/wrapt-forward-address.service
    mkdir -p "$R/etc/systemd/system"
    cat > "$unit" <<UNIT
[Unit]
Description=Wrapt threads forward address $FORWARD_IP
DefaultDependencies=no
After=network-pre.target
Before=docker.service shutdown.target
Conflicts=shutdown.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'ip link show $FWD_IF >/dev/null 2>&1 || ip link add $FWD_IF type dummy'
ExecStart=/usr/sbin/ip addr replace $FORWARD_IP/32 dev $FWD_IF
ExecStart=/usr/sbin/ip link set $FWD_IF up

[Install]
WantedBy=multi-user.target
UNIT
    chmod 0644 "$unit"
    systemctl daemon-reload
    systemctl enable wrapt-forward-address.service
    systemctl restart wrapt-forward-address.service
}

render_guard() {
    cat <<NFT
table inet wrapt_host_guard
delete table inet wrapt_host_guard
table inet wrapt_host_guard {
  set forward_tcp_ports { type inet_service; elements = { 8081, 8091 } }
  chain from_threads {
    ct state established,related accept
    ip daddr $FORWARD_IP tcp dport @forward_tcp_ports accept
    counter drop
  }
  chain threads_out {
    meta nfproto ipv6 counter drop
    ip daddr $POOL accept
    ip daddr { 169.254.0.0/16, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10, 127.0.0.0/8 } counter drop
    tcp dport 53 accept
    udp dport 53 accept
  }
  chain input {
    type filter hook input priority filter; policy accept;
    iifname "hth-*" jump from_threads
    iifname "$PLANE_BRIDGE" jump from_threads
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
    iifname "$PLANE_BRIDGE" jump threads_out
  }
}
NFT
}

install_guard() {
    local file=$R/etc/wrapt/host-guard.nft unit=$R/etc/systemd/system/wrapt-host-guard.service
    install -d -m 0755 "$R/etc/wrapt"
    render_guard > "$file"
    chmod 0644 "$file"
    nft -c -f /etc/wrapt/host-guard.nft
    cat > "$unit" <<'UNIT'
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
    chmod 0644 "$unit"
    systemctl daemon-reload
    systemctl enable wrapt-host-guard.service
    systemctl restart wrapt-host-guard.service
}

# The runner port, inbound, when ufw is in use. /etc/wrapt/threads-remote.conf and its guard marker
# (a host provisioned by dev/threads-remote/provision.sh) are never touched: nothing here writes them.
open_runner_port() {
    command -v ufw >/dev/null 2>&1 || return 0
    if ufw status | grep -q '^Status: active'; then
        ufw allow "$PAIR_PORT/tcp" comment wrapt-runner
    fi
}

# ---- user, directories, binary ----
create_user() {
    if ! id -u "$RUNNER_USER" >/dev/null 2>&1; then
        useradd --system --home-dir "$STATE_DIR" --no-create-home --shell /usr/sbin/nologin --groups docker "$RUNNER_USER"
    else
        usermod -aG docker "$RUNNER_USER"
    fi
    install -d -m 0700 -o "$RUNNER_USER" -g "$RUNNER_USER" "$R$STATE_DIR"
    mkdir -p "$R/etc/tmpfiles.d"
    printf 'd %s 0700 %s %s -\n' "$RUN_DIR" "$RUNNER_USER" "$RUNNER_USER" > "$R/etc/tmpfiles.d/wrapt-runner.conf"
    chmod 0644 "$R/etc/tmpfiles.d/wrapt-runner.conf"
    systemd-tmpfiles --create /etc/tmpfiles.d/wrapt-runner.conf
    install -d -m 0700 -o "$RUNNER_USER" -g "$RUNNER_USER" "$R$RUN_DIR"
}

# Downloaded and verified first, before the system is touched; installed later.
BINARY_SRC=''
fetch_binary() {
    local tmp got
    if [ -n "$SANDBOX_BIN" ]; then BINARY_SRC=$SANDBOX_BIN; return 0; fi
    command -v curl >/dev/null 2>&1 || die 'curl is required to download wrapt-sandbox'
    if [ -n "$RELEASE" ]; then fetch_release; return 0; fi
    tmp=$(mktemp)
    TMPFILES+=("$tmp")
    curl -fsSL "$SANDBOX_URL" -o "$tmp"
    got=$(sha256sum "$tmp")
    got=$(printf '%s' "${got%% *}" | tr 'A-F' 'a-f')
    [ "$got" = "$(printf '%s' "$SANDBOX_SHA" | tr 'A-F' 'a-f')" ] || die "the downloaded wrapt-sandbox does not match --sandbox-sha256 (got $got); nothing was installed"
    BINARY_SRC=$tmp
}

# The archive of this processor from the release, compared with the release's list of checksums.
fetch_release() {
    local base name target dir want got
    case $ARCH in
        amd64) target=x86_64-unknown-linux-gnu ;;
        arm64) target=aarch64-unknown-linux-gnu ;;
    esac
    name=wrapt-sandbox-$RELEASE-$target
    base=${WRAPT_INSTALL_BASE_URL:-https://github.com/wrapt-sh/wrapt/releases/download/v$RELEASE}
    dir=$(mktemp -d)
    TMPFILES+=("$dir")
    curl -fsSL --retry 2 "$base/SHA256SUMS" -o "$dir/SHA256SUMS" || die "could not download $base/SHA256SUMS; nothing was installed"
    want=$(awk -v n="$name.tar.gz" '{ sub(/^\*/, "", $2) } $2 == n { print $1; exit }' "$dir/SHA256SUMS")
    [ -n "$want" ] || die "Wrapt $RELEASE has no wrapt-sandbox for this computer ($target); nothing was installed"
    curl -fsSL --retry 2 "$base/$name.tar.gz" -o "$dir/$name.tar.gz" || die "could not download $base/$name.tar.gz; nothing was installed"
    got=$(sha256sum "$dir/$name.tar.gz")
    [ "${got%% *}" = "$want" ] || die "the downloaded $name.tar.gz does not match the checksum of the release; nothing was installed"
    tar -xzf "$dir/$name.tar.gz" -C "$dir" "$name/wrapt-sandbox"
    BINARY_SRC=$dir/$name/wrapt-sandbox
}

install_binary() {
    mkdir -p "$R/usr/local/bin"
    install -m 0755 "$BINARY_SRC" "$R$BIN"
}

# ---- the root helper, only with --home (OV4g2 D4) ----
# The helper is the one root program of the feature: it runs the requests the runner agent leaves in
# the spool. Nothing here touches the runner's unit, state files, daemon.json, images or volumes.
install_home_helper() {
    local svc=$R/etc/systemd/system/wrapt-home.service path=$R/etc/systemd/system/wrapt-home.path conf=$R$HOME_CONF
    [ "$HOME_HELPER" = true ] || return 0
    if [ -z "$(dpkg-query -W -f='${Version}' docker-compose-plugin 2>/dev/null || true)" ]; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get install -y docker-compose-plugin
    fi
    install -d -m 0755 -o root -g root "$R$HOME_DIR"
    install -d -m 0700 -o "$RUNNER_USER" -g "$RUNNER_USER" "$R$HOME_SPOOL"
    install -d -m 0755 "$R/etc/wrapt"
    printf 'server_image_repository=%s\nweb_image_repository=%s\n' "$SERVER_REPO" "$WEB_REPO" > "$conf.new"
    chmod 0644 "$conf.new"
    mv "$conf.new" "$conf"
    chown root:root "$conf"
    mkdir -p "$R/etc/systemd/system"
    cat > "$svc" <<UNIT
[Unit]
Description=Wrapt home helper (installs Wrapt on this machine when the runner is asked to)
After=docker.service
Requires=docker.service

[Service]
Type=oneshot
TimeoutStartSec=30min
ExecStart=$BIN home helper --state-dir $STATE_DIR --spool $HOME_SPOOL --home $HOME_DIR

[Install]
WantedBy=multi-user.target
UNIT
    cat > "$path" <<UNIT
[Unit]
Description=Wrapt home helper requests

[Path]
DirectoryNotEmpty=$HOME_SPOOL
Unit=wrapt-home.service

[Install]
WantedBy=multi-user.target
UNIT
    chmod 0644 "$svc" "$path"
    chown root:root "$svc"
    chown root:root "$path"
    systemctl daemon-reload
    systemctl enable wrapt-home.service
    systemctl enable --now wrapt-home.path
}

# ---- the agents ----
# The image brings the step that adds them, because only their makers may pass some of them on. It
# runs here, on the host, and builds on the downloaded image. Whatever goes wrong, the downloaded
# image stays in use: threads run, with fewer agents.
AGENTS_NOTE=''
add_agents() {
    local step args=(--from "$IMAGE" --tag wrapt-thread:stable)
    [ "$WITHOUT_CLAUDE" != true ] || args+=(--without-claude)
    step=$(mktemp)
    TMPFILES+=("$step")
    if ! docker run --rm --network none --entrypoint cat "$IMAGE" /usr/local/lib/wrapt/add-layers.sh > "$step" 2>/dev/null; then
        AGENTS_NOTE='This image has no step that adds agents. Threads use what is in it.'
    elif ! bash "$step" "${args[@]}"; then
        AGENTS_NOTE='The other agents could not be added (the reason is above). Only Codex works on this runner until then. To try again, run the same command again.'
    fi
}

# ---- thread image and console relay, as relay.sh does ----
start_plane() {
    local config networks network alias="tunnel.${WRAPT_THREADS_VM_DOMAIN:-sb.wrapt.example}"
    docker pull "$IMAGE"
    # The Docker provider resolves {image_repository}:{channel}; canary stays unset.
    docker tag "$IMAGE" wrapt-thread:stable
    add_agents
    docker network inspect "$PLANE_NET" >/dev/null 2>&1 || docker network create \
        --label harness.managed=true --label harness.kind=plane \
        --opt "com.docker.network.bridge.name=$PLANE_BRIDGE" "$PLANE_NET"
    config=$(cat <<HAPROXY
global
    log stdout format raw local0
defaults
    mode tcp
    timeout connect 10s
    timeout client 1h
    timeout server 1h
frontend tunnel
    bind :443
    default_backend gateway
backend gateway
    server core $FORWARD_IP:8091
HAPROXY
    )
    # A thread at work reaches the relay in the thread's own network, where the control plane put it.
    # The new relay takes that place too, or these threads lose their terminal until they start again.
    networks=$(docker inspect --format '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}' \
        "$RELAY_NAME" 2>/dev/null) || networks=''
    docker rm --force --volumes "$RELAY_NAME" >/dev/null 2>&1 || true
    # The config goes in as one argument: no interpolation into shell code, no mount.
    # shellcheck disable=SC2016 # $1 belongs to the container's shell.
    docker run --detach --name "$RELAY_NAME" --restart unless-stopped \
        --label harness.managed=true --label harness.kind=plane \
        --network "name=$PLANE_NET,gw-priority=10" \
        --network-alias "$alias" \
        --sysctl net.ipv4.ip_unprivileged_port_start=443 \
        --entrypoint /bin/sh "$RELAY_IMAGE" \
        -ec 'printf "%s\n" "$1" > /tmp/haproxy.cfg; exec haproxy -W -db -f /tmp/haproxy.cfg' sh "$config"
    for network in $networks; do
        [ "$network" != "$PLANE_NET" ] || continue
        # A thread that ended meanwhile took its network along.
        docker network connect --alias "$alias" --gw-priority -1 "$network" "$RELAY_NAME" \
            || say "the terminal of a running thread comes back at its next start ($network)"
    done
}

# ---- pairing token: from a file or the terminal, never argv ----
stage_token() {
    local dest=$R$STATE_DIR/pairing-token tmp
    if [ -n "$TOKEN_FILE" ]; then
        if [ "$TOKEN_FILE" != "$dest" ]; then
            ( umask 077; cp "$TOKEN_FILE" "$dest.new" )
            chmod 0600 "$dest.new"
            mv "$dest.new" "$dest"
            if command -v shred >/dev/null 2>&1; then shred -u "$TOKEN_FILE" || rm -f "$TOKEN_FILE"; else rm -f "$TOKEN_FILE"; fi
        fi
    elif [ -n "$SERVER" ] && [ ! -e "$dest" ]; then
        if { : </dev/tty; } 2>/dev/null; then
            local token
            printf 'Pairing token (input is hidden): ' >/dev/tty
            IFS= read -rs token </dev/tty
            printf '\n' >/dev/tty
            [ -n "$token" ] || die 'the pairing token is empty'
            ( umask 077; printf '%s\n' "$token" > "$dest" )
            unset token
        else
            die '--server needs a pairing token: pass --pairing-token-file FILE (no terminal to ask on)'
        fi
    fi
    if [ -e "$dest" ]; then
        chmod 0600 "$dest"
        chown "$RUNNER_USER:$RUNNER_USER" "$dest"
    fi
}

# Wrapt's public link key, beside the token: the only key a token join may name (not a secret).
stage_wrapt_key() {
    local dest=$R$STATE_DIR/wrapt-key
    [ "$WAIT" = true ] || return 0
    ( umask 022; printf '%s\n' "$WRAPT_KEY" > "$dest.new" )
    chmod 0644 "$dest.new"
    mv "$dest.new" "$dest"
    chown "$RUNNER_USER:$RUNNER_USER" "$dest"
}

install_service() {
    local unit=$R/etc/systemd/system/wrapt-runner.service exec_start
    exec_start="$BIN runner run --state-dir $STATE_DIR --runtime-dir $RUN_DIR --docker-host unix:///var/run/docker.sock --kind docker --pair-listen 0.0.0.0:$PAIR_PORT --forward-ip $FORWARD_IP --plane $RELAY_NAME"
    [ -z "$SERVER" ] || exec_start+=" --server $SERVER"
    [ "$WAIT" != true ] || exec_start+=" --wait-for-wrapt"
    mkdir -p "$R/etc/systemd/system"
    cat > "$unit" <<UNIT
[Unit]
Description=Wrapt runner
After=network-online.target docker.service wrapt-forward-address.service wrapt-host-guard.service
Wants=network-online.target
Requires=docker.service

[Service]
User=$RUNNER_USER
Group=$RUNNER_USER
SupplementaryGroups=docker
ExecStart=$exec_start
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=$STATE_DIR $RUN_DIR

[Install]
WantedBy=multi-user.target
UNIT
    chmod 0644 "$unit"
    systemctl daemon-reload
    systemctl enable --now wrapt-runner.service
}

show_status() {
    local tries=0 out
    while [ ! -e "$R$STATE_DIR/machine_key.pub" ] && [ "$tries" -lt 60 ]; do
        tries=$((tries + 1))
        sleep 1
    done
    [ -e "$R$STATE_DIR/machine_key.pub" ] || die "the runner did not create its key in 60 seconds; see: journalctl -u wrapt-runner"
    out=$(runuser -u "$RUNNER_USER" -- "$BIN" runner status --state-dir "$STATE_DIR" --runtime-dir "$RUN_DIR") \
        || die 'wrapt-sandbox runner status failed'
    if [ -t 1 ]; then
        printf '%s\n' "$out"
    else
        # Not a terminal (cloud-init): only the fingerprint goes to the console, never a code.
        if [ -w "$CONSOLE" ]; then
            printf '%s\n' "$out" | grep -i 'fingerprint' > "$CONSOLE" || true
        fi
        say 'the machine key fingerprint is on the console; run "sudo wrapt-sandbox runner status" for the code'
    fi
    if [ "$WAIT" = true ]; then
        # The line for whoever reads the console; it carries no secret.
        if [ ! -t 1 ] && [ -w "$CONSOLE" ]; then
            printf 'Wrapt connects to this server on port %s\n' "$PAIR_PORT" >> "$CONSOLE"
        fi
        say "Wrapt connects to this server on port $PAIR_PORT; compare the fingerprint above with the one Wrapt shows"
    elif [ -z "$SERVER" ] && grep -qi '^pairing code:' <<<"$out"; then
        echo "In Wrapt: Admin → Runners → Add a machine, then type this machine's address and the code above."
    fi
}

# ---- main ----
TMPFILES=()
cleanup() { [ "${#TMPFILES[@]}" -eq 0 ] || rm -rf "${TMPFILES[@]}"; }
trap cleanup EXIT

preflight
fetch_binary
install_docker
install_forward_unit
install_guard
open_runner_port
create_user
install_binary
install_home_helper
start_plane
stage_token
stage_wrapt_key
install_service
show_status
[ -z "$AGENTS_NOTE" ] || say "$AGENTS_NOTE"
say 'done'
