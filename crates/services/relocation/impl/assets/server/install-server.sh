#!/bin/sh
# Wrapt server installer (OV4g, plan D3). Installs Docker and the `wrapt` command-line program on
# a fresh Ubuntu 24.04 machine, then starts Wrapt there with `wrapt server up`. It is run by the
# cloud-init block Wrapt renders (DigitalOcean), by the AWS template's user data, by the own-server
# command, and by hand.
#
#   install-server.sh --domain HOST [--files-domain HOST] [--home-network]
#       (--setup-token-sha256 HEX | --setup-token-sha256-file PATH)
#       --cli-url https://URL --cli-sha256 HEX [--image REF]
#
# The setup code's hash (the only part of the code that leaves the computer that made it) is
# written to /etc/wrapt/setup-token.sha256 (mode 0600) and `wrapt` is given that file's path, never
# the hash. The hash is never printed. (The own-server command passes the hash inline, so it is in
# this script's own argument list for as long as the script runs: a recorded, accepted residual.)
#
# Tests redirect every path and command through environment variables (WRAPT_INSTALL_*).
set -eu

die() { echo "wrapt-install-server: error: $*" >&2; exit 1; }
say() { echo "wrapt-install-server: $*"; }

# ---- redirectable paths and commands (tests only; the defaults are the real ones) ----
OS_RELEASE=${WRAPT_INSTALL_OS_RELEASE:-/etc/os-release}
CONFIG_DIR=${WRAPT_INSTALL_CONFIG_DIR:-/etc/wrapt}
BIN_DIR=${WRAPT_INSTALL_BIN_DIR:-/usr/local/bin}
ID_CMD=${WRAPT_INSTALL_ID:-id}
APT_GET=${WRAPT_INSTALL_APT_GET:-apt-get}
CURL=${WRAPT_INSTALL_CURL:-curl}
SHA256SUM=${WRAPT_INSTALL_SHA256SUM:-sha256sum}
SYSTEMCTL=${WRAPT_INSTALL_SYSTEMCTL:-systemctl}
GPG=${WRAPT_INSTALL_GPG:-gpg}
DPKG=${WRAPT_INSTALL_DPKG:-dpkg}
DPKG_QUERY=${WRAPT_INSTALL_DPKG_QUERY:-dpkg-query}
PYTHON=${WRAPT_INSTALL_PYTHON:-python3}
KEYRING_DIR=${WRAPT_INSTALL_KEYRING_DIR:-/etc/apt/keyrings}
APT_SOURCES_DIR=${WRAPT_INSTALL_APT_SOURCES_DIR:-/etc/apt/sources.list.d}
DOCKER_DIR=${WRAPT_INSTALL_DOCKER_DIR:-/etc/docker}
DOCKER_DATA=${WRAPT_INSTALL_DOCKER_DATA:-/var/lib/docker}
TMPDIR_BASE=${WRAPT_INSTALL_TMPDIR:-${TMPDIR:-/tmp}}

usage() {
    cat >&2 <<'USAGE'
usage: install-server.sh --domain HOST [--files-domain HOST] [--home-network]
         (--setup-token-sha256 HEX | --setup-token-sha256-file PATH)
         --cli-url https://URL --cli-sha256 HEX [--image REF]
USAGE
}

need_value() { if [ "$#" -lt 2 ] || [ -z "$2" ]; then die "$1 needs a value"; fi; }

# ---- arguments ----
DOMAIN=''
FILES_DOMAIN=''
HOME_NETWORK=false
HASH=''
HASH_FILE=''
CLI_URL=''
CLI_SHA=''
IMAGE=''
while [ "$#" -gt 0 ]; do
    case $1 in
        --domain) need_value "$@"; DOMAIN=$2; shift 2 ;;
        --files-domain) need_value "$@"; FILES_DOMAIN=$2; shift 2 ;;
        --home-network) HOME_NETWORK=true; shift ;;
        --setup-token-sha256) need_value "$@"; HASH=$2; shift 2 ;;
        --setup-token-sha256-file) need_value "$@"; HASH_FILE=$2; shift 2 ;;
        --cli-url) need_value "$@"; CLI_URL=$2; shift 2 ;;
        --cli-sha256) need_value "$@"; CLI_SHA=$2; shift 2 ;;
        --image) need_value "$@"; IMAGE=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) usage; die "unknown argument: $1" ;;
    esac
done

# ---- validation (before anything is touched). Error messages never repeat the hash. ----
valid_host() {
    case $1 in
        '' | *[!A-Za-z0-9.-]* | .* | -* | *..* ) return 1 ;;
    esac
    return 0
}
is_hex64() {
    case $1 in
        *[!0123456789abcdef]*) return 1 ;;
    esac
    [ "${#1}" -eq 64 ]
}

[ -n "$DOMAIN" ] || die '--domain is required'
valid_host "$DOMAIN" || die '--domain must be a host name (letters, digits, dots and hyphens)'
if [ -n "$FILES_DOMAIN" ]; then
    valid_host "$FILES_DOMAIN" || die '--files-domain must be a host name (letters, digits, dots and hyphens)'
fi
if [ -n "$HASH" ] && [ -n "$HASH_FILE" ]; then
    die 'give --setup-token-sha256 or --setup-token-sha256-file, not both'
fi
if [ -z "$HASH" ] && [ -z "$HASH_FILE" ]; then
    die 'give --setup-token-sha256 or --setup-token-sha256-file'
fi
if [ -n "$HASH" ]; then
    is_hex64 "$HASH" || die '--setup-token-sha256 must be 64 lowercase hex digits'
else
    [ -f "$HASH_FILE" ] && [ -r "$HASH_FILE" ] || die "setup hash file $HASH_FILE is not readable"
    HASH=$(tr -d ' \t\r\n' < "$HASH_FILE")
    is_hex64 "$HASH" || die "the setup hash file must hold 64 lowercase hex digits"
fi
[ -n "$CLI_URL" ] || die '--cli-url is required'
case $CLI_URL in
    https://*[!A-Za-z0-9._~:/?\&=@+,%-]* | https://) die '--cli-url must be an https URL of plain characters' ;;
    https://*) ;;
    *) die '--cli-url must be an https URL' ;;
esac
[ -n "$CLI_SHA" ] || die '--cli-sha256 is required'
CLI_SHA=$(printf '%s' "$CLI_SHA" | tr 'A-F' 'a-f')
is_hex64 "$CLI_SHA" || die '--cli-sha256 must be 64 hex digits'
if [ -n "$IMAGE" ]; then
    case $IMAGE in
        *[!A-Za-z0-9._/:@-]*) die '--image must be an image reference of plain characters' ;;
    esac
fi

# ---- preconditions ----
[ "$($ID_CMD -u)" -eq 0 ] || die 'the installer must run as root (use sudo)'
[ -r "$OS_RELEASE" ] || die "$OS_RELEASE is missing"
# shellcheck disable=SC1090
OS_ID=$(. "$OS_RELEASE" && echo "${ID-}")
# shellcheck disable=SC1090
OS_VERSION=$(. "$OS_RELEASE" && echo "${VERSION_ID-}")
if [ "$OS_ID" != ubuntu ] || [ "$OS_VERSION" != 24.04 ]; then
    die "This release installs Wrapt on Ubuntu 24.04 only (found ${OS_ID:-unknown} ${OS_VERSION:-unknown})"
fi

# As in wrapt-install.sh: the packages of Ubuntu's own Docker and those of Docker cannot be mixed. apt would
# remove the running Docker and then stop halfway, with everything that runs in it.
found=''
for package in docker.io docker-compose-v2 docker-buildx podman-docker; do
    # shellcheck disable=SC2016 # the field is dpkg-query's
    [ "$("$DPKG_QUERY" -W -f='${db:Status-Status}' "$package" 2>/dev/null || true)" != installed ] || found="$found $package"
done
[ -z "$found" ] || die "the Docker of this machine comes from Ubuntu, and Wrapt's installer needs the one from Docker itself. Remove Ubuntu's with \"sudo apt-get remove$found\" and run this command again, which installs the other one. Your containers, images and volumes stay, but nothing in them runs until then."

# ---- download and verify the program first: a mismatch installs nothing ----
export DEBIAN_FRONTEND=noninteractive
if ! command -v "$CURL" >/dev/null 2>&1; then
    "$APT_GET" update
    "$APT_GET" install -y ca-certificates curl
fi
WORK=$(mktemp -d "$TMPDIR_BASE/wrapt-install.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
"$CURL" -fsSL --retry 5 --retry-connrefused "$CLI_URL" -o "$WORK/wrapt"
GOT=$("$SHA256SUM" "$WORK/wrapt" | { read -r first _; printf '%s' "$first"; })
GOT=$(printf '%s' "$GOT" | tr 'A-F' 'a-f')
[ "$GOT" = "$CLI_SHA" ] || die "the downloaded wrapt program does not match --cli-sha256 (got $GOT); nothing was installed"

# ---- Docker Engine and the compose plugin, from Docker's own apt repository ----
# Same repository, signing key and pins as the runner installer (wrapt-install.sh), so both agree.
# The self-host stack needs Docker 28 or newer, the containerd image store and Compose 2.35 or newer.
DOCKER_V_SUFFIX='ubuntu.24.04~noble'
DOCKER_KEY_FPR=9DC858229FC7DD38854AE2D88D81803C0EBFCD88
# As missing_or_older in wrapt-install.sh: a newer Docker of this machine stays.
missing_or_older() {
    for package in "$@"; do
        # shellcheck disable=SC2016 # the fields are dpkg-query's
        have=$("$DPKG_QUERY" -W -f='${db:Status-Status} ${Version}' "${package%%=*}" 2>/dev/null) || have=''
        if [ "${have%% *}" = installed ] && "$DPKG" --compare-versions "${have#* }" ge "${package#*=}"; then continue; fi
        echo "$package"
    done
}
install_docker() {
    v="5:29.10.2-1~$DOCKER_V_SUFFIX"
    c="2.4.3-1~$DOCKER_V_SUFFIX"
    "$APT_GET" update
    "$APT_GET" install -y ca-certificates curl gnupg
    mkdir -p "$KEYRING_DIR" "$APT_SOURCES_DIR"
    chmod 0755 "$KEYRING_DIR"
    "$CURL" -fsSL https://download.docker.com/linux/ubuntu/gpg -o "$KEYRING_DIR/docker.asc"
    "$GPG" --show-keys --with-colons "$KEYRING_DIR/docker.asc" | grep -q "^fpr:::::::::$DOCKER_KEY_FPR:" \
        || die 'Docker apt signing key fingerprint mismatch; nothing was installed'
    arch=$("$DPKG" --print-architecture)
    echo "deb [arch=$arch signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" \
        > "$APT_SOURCES_DIR/docker.list"
    "$APT_GET" update
    # shellcheck disable=SC2046 # one word for each package
    "$APT_GET" install -y $(missing_or_older "docker-ce=$v" "docker-ce-cli=$v" "containerd.io=$c") docker-compose-plugin
}

# As in wrapt-install.sh: a socket that is left from Ubuntu's Docker counts as running and no longer works, so it
# restarts too, and the failed starts of the package are forgotten.
restart_docker() {
    "$SYSTEMCTL" reset-failed docker.service docker.socket || true
    "$SYSTEMCTL" restart docker.socket docker.service
}

# The self-host compose file mounts the web app as an image volume, which needs the containerd
# image store. Merge {"features": {"containerd-snapshotter": true}} into daemon.json (every other
# setting stays) and restart Docker only when that changes anything.
enable_containerd_store() {
    mkdir -p "$DOCKER_DIR"
    daemon=$DOCKER_DIR/daemon.json
    if [ -s "$daemon" ]; then
        command -v "$PYTHON" >/dev/null 2>&1 || die "python3 is required to keep the settings of $daemon"
        "$PYTHON" - "$daemon" <<'PY' || return 0
import json, sys
path = sys.argv[1]
try:
    with open(path) as f:
        doc = json.load(f)
except ValueError:
    doc = {}
if not isinstance(doc, dict):
    doc = {}
features = doc.get("features")
if not isinstance(features, dict):
    features = {}
if features.get("containerd-snapshotter") is True:
    sys.exit(1)  # already on: nothing to change
features["containerd-snapshotter"] = True
doc["features"] = features
with open(path + ".new", "w") as f:
    json.dump(doc, f, indent=2)
    f.write("\n")
PY
        [ -f "$daemon.new" ] || return 0
        mv "$daemon.new" "$daemon"
    else
        printf '%s\n' '{"features": {"containerd-snapshotter": true}}' > "$daemon"
    fi
    restart_docker
}

# As in wrapt-install.sh: Ubuntu's docker.io leaves a script behind when it is removed. Purging that package
# later would run it and delete all volumes, also those of the new Docker.
keep_docker_data() {
    script=$DOCKER_DATA/nuke-graph-directory.sh
    [ -f "$script" ] || return 0
    # shellcheck disable=SC2016 # the field is dpkg-query's
    [ "$("$DPKG_QUERY" -W -f='${db:Status-Status}' docker.io 2>/dev/null || true)" = config-files ] || return 0
    docker version >/dev/null 2>&1 || return 0
    rm -f "$script"
    say "removed $script, which Ubuntu's Docker left behind: purging its old package would have run it and deleted all your volumes. If you purge that package, run \"sudo systemctl enable docker\" afterwards: the purge also stops Docker from starting with the machine"
}

install_docker
enable_containerd_store
"$SYSTEMCTL" enable docker.service
"$SYSTEMCTL" is-active --quiet docker.service || restart_docker
keep_docker_data

# ---- the program ----
mkdir -p "$BIN_DIR"
chmod 0755 "$WORK/wrapt"
mv "$WORK/wrapt" "$BIN_DIR/wrapt"

# ---- the setup code's hash: a 0600 file in a 0700 directory, never argv, never output ----
mkdir -p "$CONFIG_DIR"
chmod 0700 "$CONFIG_DIR"
HASH_DEST=$CONFIG_DIR/setup-token.sha256
( umask 077; printf '%s\n' "$HASH" > "$HASH_DEST.new" )
chmod 0600 "$HASH_DEST.new"
mv "$HASH_DEST.new" "$HASH_DEST"
HASH=''

# ---- start Wrapt ----
set -- server up --domain "$DOMAIN"
[ -z "$FILES_DOMAIN" ] || set -- "$@" --files-domain "$FILES_DOMAIN"
set -- "$@" --setup-token-sha256-file "$HASH_DEST" --runner-links
[ "$HOME_NETWORK" != true ] || set -- "$@" --home-network
if [ -n "$IMAGE" ]; then
    WRAPT_IMAGE=$IMAGE "$BIN_DIR/wrapt" "$@"
else
    "$BIN_DIR/wrapt" "$@"
fi
say 'done'
