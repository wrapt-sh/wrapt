#!/bin/sh
# Offline tests of install-server.sh: fake binaries record their argv; no network, no root, nothing
# outside a temporary directory is written.
# shellcheck disable=SC2016 # fake bodies are single-quoted on purpose
# shellcheck disable=SC2086 # BASE_ARGS is a word list on purpose
set -eu
DIR=$(cd "$(dirname "$0")" && pwd)
INSTALLER=$DIR/install-server.sh
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

fail() { echo "FAIL $*" >&2; exit 1; }
ok() { echo "ok   $*"; }
contains() { grep -Fq -- "$2" "$1" || fail "$3 (missing '$2' in $1)"; }
lacks() { if grep -Fq -- "$2" "$1"; then fail "$3 ('$2' found in $1)"; fi; }
sha_of() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }

HASH=$(printf 'c%.0s' $(seq 1 64))
BADSHA=$(printf 'b%.0s' $(seq 1 64))
# The "downloaded program": a script that records its argv and the image it was given.
CLI_BODY='#!/bin/sh
printf "%s\n" "$*" >> "$FAKE_LOGS/wrapt.log"
printf "image=%s\n" "${WRAPT_IMAGE-}" >> "$FAKE_LOGS/wrapt-env.log"'
CLI_SHA=$(printf '%s\n' "$CLI_BODY" | sha_of | cut -d' ' -f1)

FAKES=$TMP/fakes
mkdir -p "$FAKES"
fake() {
    {
        echo '#!/bin/sh'
        printf '%s\n' 'printf "%s\n" "$*" >> "$FAKE_LOGS/'"$1"'.log"'
        echo "${2:-}"
    } > "$FAKES/$1"
    chmod +x "$FAKES/$1"
}
fake apt-get
# FAKE_DOCKER_DOWN: Docker's service does not run.
fake systemctl 'case "$1" in is-active) [ -z "${FAKE_DOCKER_DOWN:-}" ] ;; esac'
fake docker '[ -z "${FAKE_DOCKER_SILENT:-}" ]'
fake gpg 'echo "fpr:::::::::${FAKE_FPR:-9DC858229FC7DD38854AE2D88D81803C0EBFCD88}:"'
# FAKE_PACKAGES: what is installed, as `name=version`. FAKE_REMOVED: one that was removed and not purged.
fake dpkg '[ "$1" = --compare-versions ] || { echo amd64; exit 0; }
[ "$3" = ge ] && [ "$(printf "%s\\n" "$2" "$4" | sort -V | tail -1)" = "$2" ]'
fake dpkg-query 'for a in "$@"; do name=$a; done
if [ "$name" = "${FAKE_REMOVED:-}" ]; then echo config-files; exit 0; fi
for p in ${FAKE_PACKAGES:-}; do if [ "$name" = "${p%%=*}" ]; then case "$*" in *Version*) echo "installed ${p#*=}" ;; *) echo installed ;; esac; exit 0; fi; done; exit 1'
fake id 'echo "${FAKE_UID:-0}"'
fake sha256sum 'if command -v shasum >/dev/null 2>&1; then exec shasum -a 256 "$@"; else exec openssl dgst -sha256 -r "$@"; fi'
fake curl 'out=""; prev=""; for a in "$@"; do if [ "$prev" = -o ]; then out=$a; fi; prev=$a; done
printf "%s\n" "$FAKE_CLI_BODY" > "$out"'

# run NAME ARGS... : fresh root; sets ROOT, LOGS, OUT, ERR, RC
run() {
    name=$1
    shift
    ROOT=$TMP/$name
    LOGS=$ROOT/logs
    mkdir -p "$LOGS" "$ROOT/etc"
    printf 'ID=ubuntu\nVERSION_ID="%s"\n' "${FAKE_OS_VERSION:-24.04}" > "$ROOT/os-release"
    [ "${FAKE_OS_ID:-ubuntu}" = ubuntu ] || printf 'ID=%s\nVERSION_ID="24.04"\n' "$FAKE_OS_ID" > "$ROOT/os-release"
    OUT=$ROOT/stdout
    ERR=$ROOT/stderr
    RC=0
    env PATH="$FAKES:$PATH" FAKE_LOGS="$LOGS" FAKE_CLI_BODY="$CLI_BODY" \
        WRAPT_INSTALL_OS_RELEASE="$ROOT/os-release" WRAPT_INSTALL_CONFIG_DIR="$ROOT/etc/wrapt" \
        WRAPT_INSTALL_BIN_DIR="$ROOT/bin" WRAPT_INSTALL_TMPDIR="$ROOT" \
        WRAPT_INSTALL_KEYRING_DIR="$ROOT/etc/keyrings" WRAPT_INSTALL_APT_SOURCES_DIR="$ROOT/etc/sources" \
        WRAPT_INSTALL_DOCKER_DIR="$ROOT/etc/docker" WRAPT_INSTALL_DOCKER_DATA="$ROOT/var/lib/docker" \
        sh "$INSTALLER" "$@" > "$OUT" 2> "$ERR" || RC=$?
}
BASE_ARGS="--cli-url https://download.example/wrapt --cli-sha256 $CLI_SHA --setup-token-sha256 $HASH"

# 1. a domain: the right flags, the hash only in the 0600 file
run domain --domain wrapt.example.com $BASE_ARGS
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "domain run failed ($RC)"; }
contains "$LOGS/wrapt.log" "server up --domain wrapt.example.com --setup-token-sha256-file $ROOT/etc/wrapt/setup-token.sha256 --runner-links" "domain flags"
lacks "$LOGS/wrapt.log" --files-domain "no files domain unless given"
lacks "$LOGS/wrapt.log" --home-network "no home network unless given"
contains "$LOGS/apt-get.log" "install -y docker-ce=5:29.10.2-1~ubuntu.24.04~noble docker-ce-cli=5:29.10.2-1~ubuntu.24.04~noble containerd.io=2.4.3-1~ubuntu.24.04~noble docker-compose-plugin" "Docker packages"
lacks "$LOGS/apt-get.log" docker.io "no distribution docker.io"
contains "$ROOT/etc/sources/docker.list" "deb [arch=amd64 signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" "Docker repository line"
contains "$ROOT/etc/docker/daemon.json" '"containerd-snapshotter": true' "containerd image store on"
contains "$LOGS/systemctl.log" "restart docker.socket docker.service" "docker restarted for the new setting"
for f in "$OUT" "$ERR" "$LOGS"/*.log; do lacks "$f" "$HASH" "the hash must not leak"; done
[ -x "$ROOT/bin/wrapt" ] || fail "wrapt not installed"
contains "$ROOT/etc/wrapt/setup-token.sha256" "$HASH" "hash file content"
mode=$(stat -c '%a' "$ROOT/etc/wrapt/setup-token.sha256" 2>/dev/null || stat -f '%Lp' "$ROOT/etc/wrapt/setup-token.sha256")
[ "$mode" = 600 ] || fail "hash file mode is $mode"
mode=$(stat -c '%a' "$ROOT/etc/wrapt" 2>/dev/null || stat -f '%Lp' "$ROOT/etc/wrapt")
[ "$mode" = 700 ] || fail "config dir mode is $mode"
contains "$LOGS/wrapt-env.log" "image=" "image env recorded"
lacks "$LOGS/wrapt-env.log" "image=ghcr" "no image unless given"
ok "domain"

# 2. home network, files domain and image
run full --domain 192.168.1.20 --files-domain files.lan.example --home-network --image registry.example/wrapt $BASE_ARGS
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "full run failed ($RC)"; }
contains "$LOGS/wrapt.log" "server up --domain 192.168.1.20 --files-domain files.lan.example --setup-token-sha256-file $ROOT/etc/wrapt/setup-token.sha256 --runner-links --home-network" "full flags"
contains "$LOGS/wrapt-env.log" "image=registry.example/wrapt" "image passed in the environment"
lacks "$LOGS/wrapt.log" registry.example "image not in argv"
ok "home network, files domain, image"

# 2b. an existing daemon.json keeps its other keys; one that has the feature on is not restarted
ROOT=$TMP/keep3; mkdir -p "$ROOT/logs" "$ROOT/etc/docker" "$ROOT/etc/wrapt"
printf 'ID=ubuntu\nVERSION_ID="24.04"\n' > "$ROOT/os-release"
printf '{"log-driver": "local", "features": {"buildkit": true}}\n' > "$ROOT/etc/docker/daemon.json"
env PATH="$FAKES:$PATH" FAKE_LOGS="$ROOT/logs" FAKE_CLI_BODY="$CLI_BODY" WRAPT_INSTALL_OS_RELEASE="$ROOT/os-release" \
    WRAPT_INSTALL_CONFIG_DIR="$ROOT/etc/wrapt" WRAPT_INSTALL_BIN_DIR="$ROOT/bin" WRAPT_INSTALL_TMPDIR="$ROOT" \
    WRAPT_INSTALL_KEYRING_DIR="$ROOT/etc/keyrings" WRAPT_INSTALL_APT_SOURCES_DIR="$ROOT/etc/sources" \
    WRAPT_INSTALL_DOCKER_DIR="$ROOT/etc/docker" sh "$INSTALLER" --domain wrapt.example.com $BASE_ARGS > /dev/null 2>&1 \
    || fail "merge run failed"
contains "$ROOT/etc/docker/daemon.json" '"log-driver": "local"' "other daemon.json keys kept"
contains "$ROOT/etc/docker/daemon.json" '"buildkit": true' "other features kept"
contains "$ROOT/etc/docker/daemon.json" '"containerd-snapshotter": true' "feature merged"
ok "daemon.json merged"
cp "$ROOT/etc/docker/daemon.json" "$ROOT/daemon.before"
: > "$ROOT/logs/systemctl.log"
env PATH="$FAKES:$PATH" FAKE_LOGS="$ROOT/logs" FAKE_CLI_BODY="$CLI_BODY" WRAPT_INSTALL_OS_RELEASE="$ROOT/os-release" \
    WRAPT_INSTALL_CONFIG_DIR="$ROOT/etc/wrapt" WRAPT_INSTALL_BIN_DIR="$ROOT/bin" WRAPT_INSTALL_TMPDIR="$ROOT" \
    WRAPT_INSTALL_KEYRING_DIR="$ROOT/etc/keyrings" WRAPT_INSTALL_APT_SOURCES_DIR="$ROOT/etc/sources" \
    WRAPT_INSTALL_DOCKER_DIR="$ROOT/etc/docker" sh "$INSTALLER" --domain wrapt.example.com $BASE_ARGS > /dev/null 2>&1 \
    || fail "second run failed"
cmp -s "$ROOT/etc/docker/daemon.json" "$ROOT/daemon.before" || fail "a repeat run changed daemon.json"
lacks "$ROOT/logs/systemctl.log" "restart docker" "no restart when the store is already on"
ok "repeat run keeps daemon.json and does not restart Docker"
env PATH="$FAKES:$PATH" FAKE_DOCKER_DOWN=1 FAKE_LOGS="$ROOT/logs" FAKE_CLI_BODY="$CLI_BODY" WRAPT_INSTALL_OS_RELEASE="$ROOT/os-release" \
    WRAPT_INSTALL_CONFIG_DIR="$ROOT/etc/wrapt" WRAPT_INSTALL_BIN_DIR="$ROOT/bin" WRAPT_INSTALL_TMPDIR="$ROOT" \
    WRAPT_INSTALL_KEYRING_DIR="$ROOT/etc/keyrings" WRAPT_INSTALL_APT_SOURCES_DIR="$ROOT/etc/sources" \
    WRAPT_INSTALL_DOCKER_DIR="$ROOT/etc/docker" sh "$INSTALLER" --domain wrapt.example.com $BASE_ARGS > /dev/null 2>&1 \
    || fail "run with a stopped Docker failed"
contains "$ROOT/logs/systemctl.log" "restart docker.socket docker.service" "a Docker that does not run is started, with its socket"
ok "a Docker that does not run is started, with its socket"

# an older Docker is updated, a newer one stays
FAKE_PACKAGES='docker-ce=5:29.8.2-1~ubuntu.24.04~noble docker-ce-cli=5:29.8.2-1~ubuntu.24.04~noble containerd.io=99.1.0-1~ubuntu.24.04~noble'; export FAKE_PACKAGES
run older --domain wrapt.example.com $BASE_ARGS
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "run beside an older Docker failed ($RC)"; }
contains "$LOGS/apt-get.log" "install -y docker-ce=5:29.10.2-1~ubuntu.24.04~noble docker-ce-cli=5:29.10.2-1~ubuntu.24.04~noble docker-compose-plugin" "an older Docker is updated, a newer containerd stays"
FAKE_PACKAGES='docker-ce=5:99.1.0-1~ubuntu.24.04~noble docker-ce-cli=5:99.1.0-1~ubuntu.24.04~noble containerd.io=99.1.0-1~ubuntu.24.04~noble'
run newer --domain wrapt.example.com $BASE_ARGS
unset FAKE_PACKAGES
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "run beside a newer Docker failed ($RC)"; }
contains "$LOGS/apt-get.log" "install -y docker-compose-plugin" "only Compose is installed beside a newer Docker"
lacks "$LOGS/apt-get.log" "docker-ce=" "a newer Docker stays"
ok "an older Docker is updated, a newer one stays"

# Ubuntu's docker.io leaves a script that deletes all data of Docker when the package is purged
ubuntu_left() {
    mkdir -p "$TMP/$1/var/lib/docker/volumes/postgres-data"
    echo 'written before the change' > "$TMP/$1/var/lib/docker/volumes/postgres-data/row"
    printf '#!/bin/sh\nrm -rf "$1"/*\n' > "$TMP/$1/var/lib/docker/nuke-graph-directory.sh"
    chmod +x "$TMP/$1/var/lib/docker/nuke-graph-directory.sh"
}
# The last lines of that package's own postrm, and whether the volume is there afterwards.
purge_keeps_data() {
    if [ -x "$ROOT/var/lib/docker/nuke-graph-directory.sh" ]; then "$ROOT/var/lib/docker/nuke-graph-directory.sh" "$ROOT/var/lib/docker"; fi
    [ -f "$ROOT/var/lib/docker/volumes/postgres-data/row" ]
}
FAKE_REMOVED=docker.io; export FAKE_REMOVED
ubuntu_left removed
run removed --domain wrapt.example.com $BASE_ARGS
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "run over Ubuntu's Docker failed ($RC)"; }
contains "$OUT" "nuke-graph-directory.sh" "the person is told"
contains "$OUT" "sudo systemctl enable docker" "and what the purge switches off"
purge_keeps_data || fail "purging Ubuntu's docker.io deleted the volumes"
FAKE_DOCKER_SILENT=1; export FAKE_DOCKER_SILENT
ubuntu_left silent
run silent --domain wrapt.example.com $BASE_ARGS
unset FAKE_DOCKER_SILENT FAKE_REMOVED
if purge_keeps_data; then fail "the script is taken away although the new Docker does not answer"; fi
ok "purging Ubuntu's old docker.io no longer deletes the data of the new Docker"

# over Ubuntu's own Docker apt would remove the running one and then stop halfway
FAKE_PACKAGES='docker.io=29.1.3-0ubuntu3 docker-compose-v2=2.40.3-0ubuntu1'; export FAKE_PACKAGES
ubuntu_left there
run there --domain wrapt.example.com $BASE_ARGS
unset FAKE_PACKAGES
[ "$RC" -ne 0 ] || fail "Ubuntu's Docker must be refused"
contains "$ERR" 'sudo apt-get remove docker.io docker-compose-v2' "the refusal says what to do"
for f in apt-get curl systemctl; do [ ! -e "$LOGS/$f.log" ] || fail "$f ran before the refusal"; done
[ -f "$ROOT/var/lib/docker/nuke-graph-directory.sh" ] || fail "the script of an installed docker.io is that package's own business"
ok "refuses beside Ubuntu's own Docker, before it touches anything"

# a wrong Docker signing key stops the install
FAKE_FPR=0000 ; export FAKE_FPR
run badkey --domain wrapt.example.com $BASE_ARGS
unset FAKE_FPR
[ "$RC" -ne 0 ] || fail "wrong Docker key must fail"
[ ! -e "$ROOT/bin/wrapt" ] || fail "wrong key installed wrapt"
ok "Docker key fingerprint checked"

# 3. a checksum mismatch installs nothing and runs no wrapt
run mismatch --domain wrapt.example.com --cli-url https://download.example/wrapt --cli-sha256 "$BADSHA" --setup-token-sha256 "$HASH"
[ "$RC" -ne 0 ] || fail "mismatch must fail"
[ ! -e "$ROOT/bin/wrapt" ] || fail "mismatch installed wrapt"
[ ! -e "$LOGS/wrapt.log" ] || fail "mismatch ran wrapt"
[ ! -e "$LOGS/apt-get.log" ] || fail "mismatch touched the system"
[ ! -e "$ROOT/etc/wrapt/setup-token.sha256" ] || fail "mismatch wrote the hash"
contains "$ERR" "does not match" "mismatch message"
for f in "$OUT" "$ERR"; do lacks "$f" "$HASH" "the hash must not leak on failure"; done
ok "checksum mismatch"

# 4. the hash from a file
mkdir -p "$TMP/in"
printf '%s\n' "$HASH" > "$TMP/in/hash"
run fromfile --domain wrapt.example.com --cli-url https://download.example/wrapt --cli-sha256 "$CLI_SHA" --setup-token-sha256-file "$TMP/in/hash"
[ "$RC" -eq 0 ] || { cat "$ERR" >&2; fail "file run failed ($RC)"; }
contains "$ROOT/etc/wrapt/setup-token.sha256" "$HASH" "hash copied"
for f in "$OUT" "$ERR" "$LOGS"/*.log; do lacks "$f" "$HASH" "the hash must not leak (file)"; done
ok "hash from a file"

# 5. refusals
FAKE_UID=1000; export FAKE_UID
run nonroot --domain wrapt.example.com $BASE_ARGS
[ "$RC" -ne 0 ] || fail "non-root must fail"
contains "$ERR" "must run as root" "non-root message"
[ ! -e "$LOGS/apt-get.log" ] || fail "non-root touched the system"
FAKE_UID=0; FAKE_OS_VERSION=22.04; export FAKE_OS_VERSION
run oldubuntu --domain wrapt.example.com $BASE_ARGS
[ "$RC" -ne 0 ] || fail "Ubuntu 22.04 must fail"
contains "$ERR" "Ubuntu 24.04 only" "os message"
FAKE_OS_VERSION=24.04; FAKE_OS_ID=debian; export FAKE_OS_ID
run debian --domain wrapt.example.com $BASE_ARGS
[ "$RC" -ne 0 ] || fail "Debian must fail"
ok "non-root and non-Ubuntu refused"

# 6. malformed input
FAKE_OS_ID=ubuntu; export FAKE_OS_ID
run badhash --domain wrapt.example.com --cli-url https://download.example/wrapt --cli-sha256 "$CLI_SHA" --setup-token-sha256 NOTAHASH
[ "$RC" -ne 0 ] || fail "bad hash must fail"
lacks "$ERR" NOTAHASH "bad hash not echoed"
UPPER=$(printf 'C%.0s' $(seq 1 64))
run upperhash --domain wrapt.example.com --cli-url https://download.example/wrapt --cli-sha256 "$CLI_SHA" --setup-token-sha256 "$UPPER"
[ "$RC" -ne 0 ] || fail "uppercase hash must fail"
for host in 'bad host' 'a/b.example' 'x;y.example' '-a.example' 'a..b'; do
    run badhost --domain "$host" $BASE_ARGS
    [ "$RC" -ne 0 ] || fail "host '$host' must fail"
    [ ! -e "$LOGS/apt-get.log" ] || fail "bad host touched the system"
done
run badfiles --domain wrapt.example.com --files-domain 'a b' $BASE_ARGS
[ "$RC" -ne 0 ] || fail "bad files host must fail"
run both --domain wrapt.example.com --setup-token-sha256-file "$TMP/in/hash" $BASE_ARGS
[ "$RC" -ne 0 ] || fail "both hash options must fail"
run none --domain wrapt.example.com --cli-url https://download.example/wrapt --cli-sha256 "$CLI_SHA"
[ "$RC" -ne 0 ] || fail "no hash must fail"
run http --domain wrapt.example.com --cli-url http://download.example/wrapt --cli-sha256 "$CLI_SHA" --setup-token-sha256 "$HASH"
[ "$RC" -ne 0 ] || fail "http cli url must fail"
ok "malformed input refused"
echo "all install-server tests passed"
