#!/usr/bin/env bash
# Offline tests of wrapt-install.sh --runner: fake binaries on PATH record their argv; no network,
# no root, nothing outside a temporary directory is written.
# shellcheck disable=SC2016 # fake bodies are single-quoted on purpose
set -euo pipefail
DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
INSTALLER=$DIR/wrapt-install.sh
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
PASSED=0

fail() { echo "FAIL $*" >&2; exit 1; }
ok() { echo "ok   $*"; PASSED=$((PASSED + 1)); }
contains() { grep -Fq -- "$2" "$1" || fail "$3 (missing '$2' in $1)"; }
lacks() { if grep -Fq -- "$2" "$1"; then fail "$3 ('$2' found in $1)"; fi; }

TOKEN='TOKEN-SECRET-abc123xyz'
DIGEST=$(printf 'a%.0s' $(seq 64))
IMAGE="registry.example/wrapt/thread@sha256:$DIGEST"
SANDBOX_CONTENT='SANDBOXBIN'
sha_of() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }
SANDBOX_SHA=$(printf '%s\n' "$SANDBOX_CONTENT" | sha_of | cut -d' ' -f1)
BADSHA=$(printf 'b%.0s' $(seq 64))

# --- fake binaries ---
FAKES=$TMP/fakes
mkdir -p "$FAKES"
fake() {
    local name=$1 body=${2:-}
    {
        echo '#!/usr/bin/env bash'
        printf '%s\n' 'printf "%s\n" "$*" >> "$FAKE_LOGS/'"$name"'.log"'
        echo "$body"
    } > "$FAKES/$name"
    chmod +x "$FAKES/$name"
}
fake apt-get
# FAKE_LAYERS: what the image's own step to add the agents does (`ok`, `fail`); empty: it has none.
fake docker 'case "$1 $2" in "network inspect") exit 1 ;; esac
[ "$1" != inspect ] || { printf "%s\n" ${FAKE_RELAY_NETWORKS:-}; exit 0; }
case "$*" in *"--entrypoint cat"*)
  [ -n "${FAKE_LAYERS:-}" ] || { echo "cat: no such file" >&2; exit 1; }
  echo "printf \"%s\\n\" \"\$*\" >> \"\$FAKE_LOGS/add-layers.log\""
  echo "echo \"Claude Code, from Anthropic\""
  if [ "$FAKE_LAYERS" = fail ]; then echo "exit 1"; fi ;;
esac
[ "$1" != version ] || [ -z "${FAKE_DOCKER_SILENT:-}" ]'
fake nft
fake useradd
fake usermod
fake chown
fake shred 'rm -f "${@: -1}"'
fake systemd-tmpfiles
fake ufw 'if [ "$1" = status ]; then if [ "${FAKE_UFW:-}" = active ]; then echo "Status: active"; else echo "Status: inactive"; fi; fi'
fake id 'exit 1'
# FAKE_PACKAGES: what is installed, as `name` or `name=version`. FAKE_REMOVED: one that was removed and not purged.
fake dpkg-query 'if [ -n "${FAKE_REMOVED:-}" ] && [ "${@: -1}" = "$FAKE_REMOVED" ]; then echo config-files; exit 0; fi
for p in ${FAKE_PACKAGES:-}; do
  if [ "${@: -1}" = "${p%%=*}" ]; then case "$*" in *Version*) echo "installed ${p#*=}" ;; *) echo installed ;; esac; exit 0; fi
done; exit 1'
fake dpkg '[ "$1 $3" = "--compare-versions ge" ] && [ "$(printf "%s\n" "$2" "$4" | sort -V | tail -1)" = "$2" ]'
fake gpg 'echo "fpr:::::::::9DC858229FC7DD38854AE2D88D81803C0EBFCD88:"'
fake uname 'echo "${FAKE_MACHINE:-x86_64}"'
fake sha256sum 'if command -v shasum >/dev/null 2>&1; then exec shasum -a 256 "$@"; else exec openssl dgst -sha256 -r "$@"; fi'
fake curl 'out=""; prev=""; for a in "$@"; do if [ "$prev" = -o ]; then out=$a; fi; prev=$a; done
for a in "$@"; do case $a in "${FAKE_RELEASES:-none}"/*) exec cp "$FAKE_RELEASE_FILES/${a#"$FAKE_RELEASES"/}" "$out" ;; */releases/download/*) exit 22 ;; esac; done
case "$*" in *sandbox*) printf "%s\n" SANDBOXBIN > "$out" ;; *) echo key > "$out" ;; esac'
fake systemctl 'case "$*" in
  "enable --now wrapt-runner.service") touch "$WRAPT_INSTALL_TEST_ROOT/var/lib/wrapt-runner/machine_key.pub" ;;
  "restart docker.socket docker.service") if [ -n "${FAKE_DOCKER_BROKEN:-}" ]; then echo "Job for docker.service failed." >&2; exit 1; fi ;;
esac'
fake journalctl 'echo "dockerd: a fictional reason"'
# install: drop -o/-g (needs root), keep the rest
cat > "$FAKES/install" <<'INSTALL'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_LOGS/install.log"
args=()
while [ "$#" -gt 0 ]; do
    case $1 in -o|-g) shift 2 ;; *) args+=("$1"); shift ;; esac
done
# Paths are prefixed by the installer already; a bare absolute path is a test bug.
exec /usr/bin/install "${args[@]}"
INSTALL
chmod +x "$FAKES/install"
fake runuser 'cat "$FAKE_STATUS"'
fake wrapt-sandbox

mkdir -p "$TMP/data"
cat > "$TMP/data/status.txt" <<'STATUS'
Pairing code: ABCDE-FGHJK
Fingerprint: SHA256:aaaa bbbb cccc dddd
STATUS
printf 'state: paired\nFingerprint: SHA256:aaaa bbbb cccc dddd\n' > "$TMP/data/paired.txt"

# The files of a release, as `cargo xtask dist` lays them out: one archive for each processor, each
# with one folder, and one list of checksums.
RELEASES=https://github.com/wrapt-sh/wrapt/releases/download/v9.8.7-rc.1
RELEASE_FILES=$TMP/release
make_release() {
    local target name
    rm -rf "$RELEASE_FILES"
    mkdir -p "$RELEASE_FILES"
    : > "$RELEASE_FILES/SHA256SUMS"
    for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
        name=wrapt-sandbox-9.8.7-rc.1-$target
        mkdir -p "$TMP/pack/$name"
        echo "program for $target" > "$TMP/pack/$name/wrapt-sandbox"
        echo licence > "$TMP/pack/$name/LICENSE"
        tar -czf "$RELEASE_FILES/$name.tar.gz" -C "$TMP/pack" "$name"
        printf '%s  %s\n' "$(sha_of < "$RELEASE_FILES/$name.tar.gz" | cut -d' ' -f1)" "$name.tar.gz" >> "$RELEASE_FILES/SHA256SUMS"
    done
}
make_release

# run_installer NAME ARGS... : fresh root; sets ROOT, LOGS, OUT, RC
run_installer() {
    local name=$1
    shift
    ROOT=$TMP/$name/root
    LOGS=$TMP/$name/logs
    mkdir -p "$ROOT/etc" "$ROOT/run/systemd/system" "$ROOT/var/lib/wrapt-runner" "$ROOT/usr/local/bin" "$ROOT/dev" "$LOGS"
    printf 'ID=ubuntu\nVERSION_ID="24.04"\nVERSION_CODENAME=noble\n' > "$ROOT/etc/os-release"
    : > "$ROOT/dev/console"
    if [ -n "${PRE_HOOK:-}" ]; then "$PRE_HOOK"; fi
    printf '%s\n' "$TOKEN" > "$TMP/$name/token"
    chmod 0600 "$TMP/$name/token"
    OUT=$TMP/$name/out
    set +e
    ( cd "$TMP/$name" && env -i FAKE_REMOVED="${FAKE_REMOVED:-}" FAKE_DOCKER_SILENT="${FAKE_DOCKER_SILENT:-}" HOME="$TMP/$name" PATH="$FAKES:/usr/bin:/bin:/usr/sbin:/sbin" \
        FAKE_LOGS="$LOGS" FAKE_STATUS="$TMP/data/status.txt" FAKE_UFW="${FAKE_UFW:-}" WRAPT_INSTALL_TEST_ROOT="$ROOT" \
        FAKE_LAYERS="${FAKE_LAYERS:-}" FAKE_DOCKER_BROKEN="${FAKE_DOCKER_BROKEN:-}" FAKE_PACKAGES="${FAKE_PACKAGES:-}" FAKE_MACHINE="${FAKE_MACHINE:-}" FAKE_RELEASES="${FAKE_RELEASES:-$RELEASES}" FAKE_RELEASE_FILES="$RELEASE_FILES" FAKE_RELAY_NETWORKS="${FAKE_RELAY_NETWORKS:-}" \
        ${BASE_URL:+WRAPT_INSTALL_BASE_URL="$BASE_URL"} \
        bash "$INSTALLER" "$@" ) > "$OUT" 2>&1 < /dev/null
    RC=$?
    set -e
}
expect_refused() {
    local description=$1 expected=$2
    shift 2
    run_installer "r$PASSED" "$@"
    [ "$RC" -ne 0 ] || fail "$description: unexpectedly succeeded"
    contains "$OUT" "$expected" "$description"
    [ ! -s "$LOGS/apt-get.log" ] || fail "$description: touched the system before refusing"
    ok "$description"
}

BASE=(--runner --sandbox-url https://dl.example/wrapt-sandbox --sandbox-sha256 "$SANDBOX_SHA" --thread-image "$IMAGE")

bash -n "$INSTALLER" || fail 'bash -n'
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck -x "$INSTALLER" "$DIR/test-wrapt-install.sh"
    ok 'shellcheck'
else
    echo 'skip shellcheck (not installed)'
fi

# --- refusals ---
expect_refused 'refuses a missing --sandbox-sha256' '--sandbox-sha256' \
    --runner --sandbox-url https://dl.example/wrapt-sandbox --thread-image "$IMAGE"
expect_refused 'refuses a checksum mismatch' 'does not match' \
    --runner --sandbox-url https://dl.example/wrapt-sandbox --sandbox-sha256 "$BADSHA" --thread-image "$IMAGE"
[ ! -e "$ROOT/usr/local/bin/wrapt-sandbox" ] || fail 'a mismatching binary was installed'
expect_refused 'refuses --thread-image without a digest' 'pinned by digest' \
    --runner --sandbox-url https://dl.example/wrapt-sandbox --sandbox-sha256 "$SANDBOX_SHA" --thread-image registry.example/wrapt/thread:latest
expect_refused 'refuses a missing --thread-image' '--thread-image' \
    --runner --sandbox-url https://dl.example/wrapt-sandbox --sandbox-sha256 "$SANDBOX_SHA"
expect_refused 'refuses --kind host' 'Docker or Lima only' "${BASE[@]}" --kind host
expect_refused 'refuses --kind lima on Linux' 'not available on Linux' "${BASE[@]}" --kind lima
expect_refused 'refuses an http non-loopback --server' 'must be https' "${BASE[@]}" --server http://wrapt.example --pairing-token-file /nonexistent
expect_refused 'refuses other ports' 'fixed to 8081,8091' "${BASE[@]}" --ports 8081
expect_refused 'refuses a public forward address' 'private address' "${BASE[@]}" --forward-ip 8.8.8.8
FAKE_PACKAGES='docker.io docker-compose-v2' expect_refused "refuses beside Ubuntu's own Docker, and says what to do" 'sudo apt-get remove docker.io docker-compose-v2' "${BASE[@]}"
expect_refused 'refuses a private forward address other than the fixed one' '10.209.255.1' "${BASE[@]}" --forward-ip 10.1.2.3
expect_refused 'refuses a token file without --server' 'only works with --server' "${BASE[@]}" --pairing-token-file /nonexistent

# an unsupported OS
run_installer os "${BASE[@]}"
printf 'ID=fedora\nVERSION_ID=41\n' > "$ROOT/etc/os-release"
(cd "$TMP/os" && env -i PATH="$FAKES:/usr/bin:/bin" FAKE_LOGS="$LOGS" WRAPT_INSTALL_TEST_ROOT="$ROOT" bash "$INSTALLER" "${BASE[@]}") > "$OUT" 2>&1 < /dev/null && fail 'fedora accepted'
contains "$OUT" 'Ubuntu 24.04 only' 'refuses an unsupported OS'
ok 'refuses an unsupported OS'

# Debian 12 is refused before anything is touched
rm -f "$LOGS"/*.log
printf 'ID=debian\nVERSION_ID=12\n' > "$ROOT/etc/os-release"
(cd "$TMP/os" && env -i PATH="$FAKES:/usr/bin:/bin" FAKE_LOGS="$LOGS" WRAPT_INSTALL_TEST_ROOT="$ROOT" bash "$INSTALLER" "${BASE[@]}") > "$OUT" 2>&1 < /dev/null && fail 'debian accepted'
contains "$OUT" 'Ubuntu 24.04 only' 'refuses Debian 12'
[ ! -s "$LOGS/apt-get.log" ] || fail 'debian: touched the system'
ok 'refuses Debian 12 before touching anything'

# server and desktop modes
for mode in server desktop --desktop; do
    run_installer "mode-${mode#--}" "$mode"
    [ "$RC" -eq 2 ] || fail "$mode mode should exit 2, got $RC"
    contains "$OUT" 'not available in this release' "$mode message"
done
run_installer mode-none
[ "$RC" -eq 2 ] || fail 'no mode should exit 2'
ok 'server and desktop modes exit 2'

# --- a full run with a pairing token file (cloud-init shape) ---
run_installer full "${BASE[@]}" --server https://wrapt.example --pairing-token-file "$TMP/full/token"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "full run failed with $RC"; }
ok 'full run succeeds'

UNIT=$ROOT/etc/systemd/system/wrapt-runner.service
EXPECT='ExecStart=/usr/local/bin/wrapt-sandbox runner run --state-dir /var/lib/wrapt-runner --runtime-dir /run/wrapt-runner --docker-host unix:///var/run/docker.sock --kind docker --pair-listen 0.0.0.0:8097 --forward-ip 10.209.255.1 --plane workplace-tunnel --server https://wrapt.example'
contains "$UNIT" "$EXPECT" 'unit ExecStart'
contains "$UNIT" 'User=wrapt-runner' 'unit user'
contains "$UNIT" 'NoNewPrivileges=true' 'unit hardening'
contains "$UNIT" 'ProtectSystem=strict' 'unit hardening'
contains "$UNIT" 'ReadWritePaths=/var/lib/wrapt-runner /run/wrapt-runner' 'unit paths'
contains "$UNIT" 'Restart=on-failure' 'unit restart'
ok 'writes the unit with the exact ExecStart'

contains "$ROOT/etc/docker/daemon.json" 'harness.threads-vm=true' 'daemon label'
contains "$ROOT/etc/docker/daemon.json" '10.210.0.0/16' 'daemon pool'
ok 'writes the daemon label and address pool'

reset_line=$(grep -n 'reset-failed docker.service docker.socket' "$LOGS/systemctl.log" | head -1 | cut -d: -f1 || true)
# The socket too: after Ubuntu's Docker was removed, systemd holds one that no longer works.
restart_line=$(grep -n 'restart docker.socket docker.service' "$LOGS/systemctl.log" | cut -d: -f1 || true)
[ -n "$restart_line" ] || fail "Docker's socket is not restarted with it"
if [ -z "$reset_line" ] || [ "$reset_line" -ge "$restart_line" ]; then fail 'the starts before ours count against us'; fi
ok 'Docker may be started although the package has just started it'

contains "$ROOT/etc/wrapt/host-guard.nft" 'elements = { 8081, 8091 }' 'guard ports'
contains "$ROOT/etc/wrapt/host-guard.nft" 'ip daddr 10.209.255.1 tcp dport @forward_tcp_ports accept' 'guard forward'
contains "$ROOT/etc/wrapt/host-guard.nft" '169.254.0.0/16' 'guard metadata'
contains "$LOGS/nft.log" '-c -f /etc/wrapt/host-guard.nft' 'guard checked'
contains "$LOGS/systemctl.log" 'enable wrapt-host-guard.service' 'guard enabled'
contains "$ROOT/etc/systemd/system/wrapt-forward-address.service" 'ip addr replace 10.209.255.1/32 dev harness-fwd0' 'forward address'
ok 'applies the host guard for ports 8081,8091 and the forward address'

contains "$LOGS/docker.log" "pull $IMAGE" 'image pulled by digest'
contains "$LOGS/docker.log" 'run --detach --name workplace-tunnel --restart unless-stopped' 'relay started'
contains "$LOGS/docker.log" "server core 10.209.255.1:8091" 'relay target'
contains "$LOGS/docker.log" 'tag '"$IMAGE"' wrapt-thread:stable' 'image tagged as the stable reference'
ok 'pulls the image by digest and starts the console relay'
lacks "$LOGS/docker.log" 'network connect' 'the first relay has no place to take'

[ "$(cat "$ROOT/usr/local/bin/wrapt-sandbox")" = "$SANDBOX_CONTENT" ] || fail 'binary content'
contains "$LOGS/install.log" '-m 0755' 'binary mode'
ok 'installs the verified binary'

DEST=$ROOT/var/lib/wrapt-runner/pairing-token
[ "$(cat "$DEST")" = "$TOKEN" ] || fail 'token not copied'
MODE=$(find "$DEST" -maxdepth 0 -perm 600 -print)
[ -n "$MODE" ] || fail 'token mode is not 0600'
[ ! -e "$TMP/full/token" ] || fail 'the original token file was not removed'
contains "$LOGS/chown.log" "wrapt-runner:wrapt-runner $DEST" 'token owner'
ok 'moves the token into the state dir with mode 0600 and removes the original'

contains "$LOGS/runuser.log" '-u wrapt-runner -- /usr/local/bin/wrapt-sandbox runner status --state-dir /var/lib/wrapt-runner --runtime-dir /run/wrapt-runner' 'status as the runner user'
contains "$ROOT/dev/console" 'Fingerprint: SHA256:aaaa' 'console fingerprint'
lacks "$ROOT/dev/console" 'ABCDE-FGHJK' 'the code must not reach the console'
lacks "$OUT" 'ABCDE-FGHJK' 'the code must not reach the output when not on a terminal'
ok 'prints only the fingerprint to the console off a terminal'

for log in "$LOGS"/*.log; do lacks "$log" "$TOKEN" "token in $(basename "$log")"; done
lacks "$OUT" "$TOKEN" 'token in the output'
lacks "$UNIT" "$TOKEN" 'token in the unit'
ok 'the token is in no recorded argv, log, unit or output'

# --- once more, with threads at work: the new relay is where the former one was ---
FAKE_RELAY_NETWORKS='harness-plane-out harness-m-th-1 harness-m-th-2' run_installer relay "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "the second installation failed with $RC"; }
for thread in harness-m-th-1 harness-m-th-2; do
    contains "$LOGS/docker.log" "network connect --alias tunnel.sb.wrapt.example --gw-priority -1 $thread workplace-tunnel" "the relay in the network $thread"
done
lacks "$LOGS/docker.log" '-1 harness-plane-out' 'the relay starts in its own network'
[ "$(grep -n 'rm --force --volumes workplace-tunnel' "$LOGS/docker.log" | cut -d: -f1)" -gt "$(grep -n '^inspect .*workplace-tunnel' "$LOGS/docker.log" | head -1 | cut -d: -f1)" ] || fail 'asks the former relay after it is gone'
ok 'threads at work keep their terminal when the installer runs again'

# --- without --server: the admin is told what to do ---
run_installer code "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "code flow failed with $RC"; }
contains "$OUT" 'Admin → Runners → Add a machine' 'admin hint'
lacks "$ROOT/etc/systemd/system/wrapt-runner.service" '--server' 'no --server in the unit'
[ ! -e "$ROOT/var/lib/wrapt-runner/pairing-token" ] || fail 'a token appeared without --server'
ok 'code flow: no --server, no token, admin hint'

# --- idempotent re-run over the same root ---
cp "$ROOT/etc/systemd/system/wrapt-runner.service" "$TMP/unit.before"
(cd "$TMP/code" && env -i HOME="$TMP/code" PATH="$FAKES:/usr/bin:/bin:/usr/sbin:/sbin" FAKE_LOGS="$LOGS" FAKE_STATUS="$TMP/data/paired.txt" \
    WRAPT_INSTALL_TEST_ROOT="$ROOT" bash "$INSTALLER" "${BASE[@]}") > "$OUT" 2>&1 < /dev/null || { cat "$OUT" >&2; fail 're-run failed'; }
cmp -s "$TMP/unit.before" "$ROOT/etc/systemd/system/wrapt-runner.service" || fail 're-run changed the unit'
ok 'a re-run succeeds and rewrites the same unit'
lacks "$OUT" 'the code above' 'there is no code any more'
ok 'a machine that Wrapt knows already is not asked to be added again'

# --- Docker: a missing or an older one is installed, a newer one stays ---
pin() { sed -n "s/^    $1=\"\(.*\)\$DOCKER_V_SUFFIX\"\$/\1ubuntu.24.04~noble/p" "$INSTALLER"; }
V=$(pin v) C=$(pin c) B=$(pin b)
if [ -z "$V" ] || [ -z "$C" ] || [ -z "$B" ]; then fail 'the versions of Docker were not found in the installer'; fi
# docker_run NAME PACKAGES WANT: what apt has to install from Docker; empty: nothing, and Docker's source stays away.
docker_run() {
    local got
    FAKE_PACKAGES=$2 run_installer "$1" "${BASE[@]}"
    [ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "$1 failed"; }
    got=$(sed -n 's/^install -y \(.*=.*\)$/\1/p' "$LOGS/apt-get.log" 2>/dev/null || true)
    [ "$got" = "$3" ] || fail "$1: apt installs '$got', not '$3'"
    if [ -n "$3" ]; then want=1; else want=0; fi
    [ "$(find "$ROOT/etc/apt" -name docker.list 2>/dev/null | wc -l | tr -d ' ')" = "$want" ] || fail "$1: the package source"
}
docker_run docker-none '' "docker-ce=$V docker-ce-cli=$V containerd.io=$C docker-buildx-plugin=$B"
S='ubuntu.24.04~noble'
docker_run docker-ours-before "docker-ce=5:29.8.2-1~$S docker-ce-cli=5:29.8.2-1~$S containerd.io=2.4.2-3~$S docker-buildx-plugin=0.38.1-1~$S" \
    "docker-ce=$V docker-ce-cli=$V containerd.io=$C docker-buildx-plugin=$B"
contains "$LOGS/systemctl.log" 'restart docker.socket docker.service' 'the newer Docker is started'
ok 'a machine without Docker, or with an older one of ours, gets the version of the thread image'
docker_run docker-current "docker-ce=$V docker-ce-cli=$V containerd.io=$C docker-buildx-plugin=$B" ''
docker_run docker-newer "docker-ce=5:99.1.0-1~$S docker-ce-cli=5:99.1.0-1~$S containerd.io=99.1.0-1~$S docker-buildx-plugin=99.1.0-1~$S" ''
ok 'the current Docker and a newer one stay as they are'
docker_run docker-part "docker-ce=5:99.1.0-1~$S docker-ce-cli=5:99.1.0-1~$S containerd.io=$C" "docker-buildx-plugin=$B"
ok 'a newer Docker without a builder gets only the builder'

# --- what Ubuntu's docker.io leaves behind: a script that deletes all data of Docker when the package is purged ---
ubuntu_left() {
    mkdir -p "$ROOT/var/lib/docker/volumes/postgres-data"
    echo 'written before the change' > "$ROOT/var/lib/docker/volumes/postgres-data/row"
    printf '#!/bin/sh\nrm -rf "$1"/*\n' > "$ROOT/var/lib/docker/nuke-graph-directory.sh"
    chmod +x "$ROOT/var/lib/docker/nuke-graph-directory.sh"
}
# The last lines of that package's own postrm, and whether the volume is there afterwards.
purge_keeps_data() {
    if [ -x "$ROOT/var/lib/docker/nuke-graph-directory.sh" ]; then "$ROOT/var/lib/docker/nuke-graph-directory.sh" "$ROOT/var/lib/docker"; fi
    [ -f "$ROOT/var/lib/docker/volumes/postgres-data/row" ]
}
PRE_HOOK=ubuntu_left
NEWEST="docker-ce=$V docker-ce-cli=$V containerd.io=$C docker-buildx-plugin=$B"
FAKE_REMOVED=docker.io docker_run ubuntu-removed '' "$NEWEST"
contains "$OUT" "removed /var/lib/docker/nuke-graph-directory.sh" 'the person is told'
contains "$OUT" "sudo systemctl enable docker" 'and what the purge switches off'
purge_keeps_data || fail "purging Ubuntu's docker.io deleted the volumes"
FAKE_REMOVED=docker.io docker_run ubuntu-removed-before "$NEWEST" ''
purge_keeps_data || fail "purging Ubuntu's docker.io deleted the volumes of a Docker that was there before the command"
ok "purging Ubuntu's old docker.io no longer deletes the data of the new Docker"
FAKE_DOCKER_SILENT=1 FAKE_REMOVED=docker.io docker_run ubuntu-silent "$NEWEST" ''
if purge_keeps_data; then fail 'the script is taken away although the new Docker does not answer'; fi
ok 'the script stays while the new Docker does not answer'

# --- a package of Ubuntu's Docker is refused also when all of Docker's own are current ---
settings_there() { ubuntu_left; mkdir -p "$ROOT/etc/docker"; echo '{"log-driver": "journald"}' > "$ROOT/etc/docker/daemon.json"; }
PRE_HOOK=settings_there
for package in docker-compose-v2 docker.io; do
    FAKE_PACKAGES="$NEWEST $package" run_installer "beside-$package" "${BASE[@]}"
    [ "$RC" -ne 0 ] || fail "$package beside Docker's own packages is not refused"
    contains "$OUT" "sudo apt-get remove $package\"" 'the refusal names the package'
    [ "$(cat "$ROOT/etc/docker/daemon.json")" = '{"log-driver": "journald"}' ] || fail "$package: daemon.json was changed before the refusal"
    for log in apt-get systemctl docker; do [ ! -e "$LOGS/$log.log" ] || fail "$package: $log ran before the refusal"; done
done
if purge_keeps_data; then fail "the script of an installed docker.io is that package's own business"; fi
ok "refuses a package of Ubuntu's Docker beside the current ones of Docker, before it changes anything"
PRE_HOOK=''

# --- loopback http is allowed ---
run_installer loop "${BASE[@]}" --server http://127.0.0.1:8080 --pairing-token-file "$TMP/loop/token"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'loopback http refused'; }
ok 'accepts http for a loopback --server'

# --- a local binary instead of a download ---
printf 'LOCALBIN\n' > "$TMP/localbin"
run_installer local --runner --sandbox-binary "$TMP/localbin" --thread-image "$IMAGE"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail '--sandbox-binary failed'; }
[ "$(cat "$ROOT/usr/local/bin/wrapt-sandbox")" = LOCALBIN ] || fail 'local binary content'
ok 'installs a --sandbox-binary'

# --- the program from a release: --release VERSION ---
RELEASE=(--runner --release 9.8.7-rc.1 --thread-image "$IMAGE")
for machine in x86_64 aarch64; do
    FAKE_MACHINE=$machine run_installer "release-$machine" "${RELEASE[@]}"
    [ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "--release on $machine failed"; }
    [ "$(cat "$ROOT/usr/local/bin/wrapt-sandbox")" = "program for $machine-unknown-linux-gnu" ] || fail "--release on $machine installed another program"
done
ok '--release installs the program of this processor'

BASE_URL=https://mirror.example/files FAKE_RELEASES=https://mirror.example/files run_installer release-mirror "${RELEASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail '--release from another address failed'; }
ok '--release reads WRAPT_INSTALL_BASE_URL'

expect_refused 'refuses --release with --sandbox-url' 'not both' "${BASE[@]}" --release 9.8.7-rc.1
expect_refused 'refuses --release with --sandbox-binary' 'not both' "${RELEASE[@]}" --sandbox-binary "$TMP/localbin"
for bad in latest v1.2.3 1.2 '1.2.3/../x' '1.2.3 4'; do
    expect_refused "refuses the release '$bad'" '--release must be a version' --runner --release "$bad" --thread-image "$IMAGE"
done
expect_refused 'a release that is not there says so' 'could not download' --runner --release 1.2.3 --thread-image "$IMAGE"
echo changed >> "$RELEASE_FILES/wrapt-sandbox-9.8.7-rc.1-x86_64-unknown-linux-gnu.tar.gz"
expect_refused 'refuses an archive with another checksum' 'does not match' "${RELEASE[@]}"
[ ! -e "$ROOT/usr/local/bin/wrapt-sandbox" ] || fail 'a program with another checksum was installed'
grep -v x86_64 "$RELEASE_FILES/SHA256SUMS" > "$TMP/sums"
mv "$TMP/sums" "$RELEASE_FILES/SHA256SUMS"
expect_refused 'a release without a program for this processor says so' 'no wrapt-sandbox for this computer' "${RELEASE[@]}"
make_release

# --- the agents: the image's own step adds them on this machine ---
FAKE_LAYERS=ok run_installer layers "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'the run with the agents failed'; }
contains "$LOGS/docker.log" "run --rm --network none --entrypoint cat $IMAGE /usr/local/lib/wrapt/add-layers.sh" 'the step comes out of the downloaded image'
[ "$(cat "$LOGS/add-layers.log")" = "--from $IMAGE --tag wrapt-thread:stable" ] || fail 'the call of add-layers.sh'
contains "$OUT" 'Claude Code, from Anthropic' 'the person sees what is downloaded'
lacks "$OUT" 'Only Codex' 'nothing is missing'
ok 'adds the agents with the step of the image'
FAKE_LAYERS=ok run_installer layers-without "${BASE[@]}" --without-claude
[ "$(cat "$LOGS/add-layers.log")" = "--from $IMAGE --tag wrapt-thread:stable --without-claude" ] || fail 'the call without Claude'
ok '--without-claude reaches the step of the image'
FAKE_DOCKER_BROKEN=1 run_installer docker-broken "${BASE[@]}"
[ "$RC" -ne 0 ] || fail 'the installation went on without Docker'
contains "$OUT" 'dockerd: a fictional reason' "Docker's own words"
contains "$OUT" 'error: Docker does not start' 'what is wrong'
[ ! -e "$ROOT/etc/systemd/system/wrapt-runner.service" ] || fail 'a runner without Docker'
ok "Docker that does not start ends the installation with Docker's own last lines"
FAKE_LAYERS=fail run_installer layers-fail "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'agents that could not be added stopped the installation'; }
contains "$OUT" 'Only Codex works on this runner until then' 'the person learns what is missing'
contains "$LOGS/docker.log" "tag $IMAGE wrapt-thread:stable" 'the downloaded image stays in use'
[ -e "$ROOT/etc/systemd/system/wrapt-runner.service" ] || fail 'no runner after a failed step'
ok 'a failed step leaves the downloaded image, says so and goes on'
run_installer layers-none "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'an image without the step stopped the installation'; }
contains "$OUT" 'This image has no step that adds agents' 'an image without the step'
ok 'an image without the step is used as it is'

# --- D12: the remote host moves to the link ---
# ufw active: the runner port is allowed inbound, with the comment.
FAKE_UFW=active run_installer ufw-on "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'ufw-active run failed'; }
contains "$LOGS/ufw.log" 'allow 8097/tcp comment wrapt-runner' 'ufw allow with the default port'
ok 'ufw active: allows the runner port with the comment'
FAKE_UFW=active run_installer ufw-port "${BASE[@]}" --pair-port 9123
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'ufw-port run failed'; }
contains "$LOGS/ufw.log" 'allow 9123/tcp comment wrapt-runner' 'ufw allow with --pair-port'
contains "$ROOT/etc/systemd/system/wrapt-runner.service" '--pair-listen 0.0.0.0:9123' 'agent listens on the same port'
ok 'ufw active: allows the --pair-port the agent listens on'
# ufw inactive: no allow, no other change command.
run_installer ufw-off "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'ufw-inactive run failed'; }
lacks "$LOGS/ufw.log" 'allow' 'ufw allow ran while ufw is inactive'
ok 'ufw inactive: no ufw allow'
# ufw missing: no ufw call at all.
mv "$FAKES/ufw" "$TMP/ufw.hidden"
run_installer ufw-none "${BASE[@]}"
mv "$TMP/ufw.hidden" "$FAKES/ufw"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'ufw-missing run failed'; }
[ ! -e "$LOGS/ufw.log" ] || fail 'ufw was called although it is missing'
ok 'ufw missing: no ufw command runs'

# daemon.json: every existing top-level key stays; the installer's own keys win.
seed_daemon() {
    mkdir -p "$ROOT/etc/docker"
    cat > "$ROOT/etc/docker/daemon.json" <<'JSON'
{"log-driver": "json-file", "registry-mirrors": ["https://mirror.example"], "runtimes": {"sysbox-runc": {"path": "/usr/bin/sysbox-runc"}}, "labels": ["example=old"]}
JSON
}
PRE_HOOK=seed_daemon run_installer daemon-keep "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'daemon-keep run failed'; }
python3 -I - "$ROOT/etc/docker/daemon.json" <<'PY' || fail 'daemon.json keys'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["registry-mirrors"] == ["https://mirror.example"], d
assert d["runtimes"]["sysbox-runc"]["path"] == "/usr/bin/sysbox-runc", d
assert d["log-driver"] == "local", d
assert d["labels"] == ["harness.threads-vm=true"], d
assert d["default-address-pools"] == [{"base": "10.210.0.0/16", "size": 24}], d
PY
ok 'daemon.json: keeps every existing key, installer keys take the installer values'

# A host provisioned by dev/threads-remote/provision.sh keeps its record and guard marker.
seed_remote_host() {
    mkdir -p "$ROOT/etc/wrapt"
    printf 'REMOTE_CONF=example\nPORTS=8081,8091\n' > "$ROOT/etc/wrapt/threads-remote.conf"
    printf 'guard marker\n' > "$ROOT/etc/wrapt/threads-remote.guard"
    cp "$ROOT/etc/wrapt/threads-remote.conf" "$TMP/remote.conf.before"
    cp "$ROOT/etc/wrapt/threads-remote.guard" "$TMP/remote.guard.before"
}
PRE_HOOK=seed_remote_host run_installer remote-host "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'remote-host run failed'; }
cmp -s "$TMP/remote.conf.before" "$ROOT/etc/wrapt/threads-remote.conf" || fail 'threads-remote.conf changed'
cmp -s "$TMP/remote.guard.before" "$ROOT/etc/wrapt/threads-remote.guard" || fail 'threads-remote.guard changed'
contains "$ROOT/etc/wrapt/host-guard.nft" 'ip daddr 10.209.255.1 tcp dport @forward_tcp_ports accept' 'guard forward unchanged'
contains "$ROOT/etc/systemd/system/wrapt-forward-address.service" 'ip addr replace 10.209.255.1/32 dev harness-fwd0' 'forward address unchanged'
ok 'a provisioned remote host keeps threads-remote.conf and its guard marker byte for byte'

# --- OV4d2: --wait-for-wrapt (Wrapt dials this server; the token and Wrapt's key are provisioned) ---
WKEY_BODY="AAAAC3NzaC1lZDI1NTE5AAAAI$(printf 'A%.0s' $(seq 43))"
WKEY="ssh-ed25519 $WKEY_BODY wrapt-link"
WAIT=(--wait-for-wrapt --wrapt-key "$WKEY")

run_installer wait "${BASE[@]}" "${WAIT[@]}" --pairing-token-file "$TMP/wait/token"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "wait run failed with $RC"; }
UNIT=$ROOT/etc/systemd/system/wrapt-runner.service
EXPECT='ExecStart=/usr/local/bin/wrapt-sandbox runner run --state-dir /var/lib/wrapt-runner --runtime-dir /run/wrapt-runner --docker-host unix:///var/run/docker.sock --kind docker --pair-listen 0.0.0.0:8097 --forward-ip 10.209.255.1 --plane workplace-tunnel --wait-for-wrapt'
contains "$UNIT" "$EXPECT" 'wait unit ExecStart'
lacks "$UNIT" '--server' 'a wait unit has no --server'
lacks "$UNIT" "$WKEY_BODY" 'the key is read from its file, not from the unit'
ok 'wait mode: the unit waits for Wrapt on the pair port and has no --server'

DEST=$ROOT/var/lib/wrapt-runner/pairing-token
[ "$(cat "$DEST")" = "$TOKEN" ] || fail 'wait: token not copied'
[ -n "$(find "$DEST" -maxdepth 0 -perm 600 -print)" ] || fail 'wait: token mode is not 0600'
[ ! -e "$TMP/wait/token" ] || fail 'wait: the original token file was not removed'
KEYFILE=$ROOT/var/lib/wrapt-runner/wrapt-key
[ "$(cat "$KEYFILE")" = "$WKEY" ] || fail 'wait: the Wrapt key was not written'
[ -n "$(find "$KEYFILE" -maxdepth 0 -perm 644 -print)" ] || fail 'wait: the Wrapt key mode is not 0644'
ok 'wait mode: token copied 0600 and the source removed, Wrapt key written 0644'

contains "$ROOT/dev/console" 'Fingerprint: SHA256:aaaa' 'wait: console fingerprint'
contains "$ROOT/dev/console" 'Wrapt connects to this server on port 8097' 'wait: console line'
lacks "$ROOT/dev/console" "$TOKEN" 'wait: no token on the console'
lacks "$ROOT/dev/console" 'ABCDE-FGHJK' 'wait: no code on the console'
for log in "$LOGS"/*.log; do lacks "$log" "$TOKEN" "wait: token in $(basename "$log")"; done
lacks "$OUT" "$TOKEN" 'wait: token in the output'
lacks "$OUT" 'Add a machine' 'wait: no code instructions'
ok 'wait mode: the console line names the port; no token, no code anywhere'

FAKE_UFW=active run_installer wait-ufw "${BASE[@]}" "${WAIT[@]}" --pairing-token-file "$TMP/wait-ufw/token" --pair-port 9123
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'wait ufw run failed'; }
contains "$LOGS/ufw.log" 'allow 9123/tcp comment wrapt-runner' 'wait: ufw allow with --pair-port'
contains "$ROOT/etc/systemd/system/wrapt-runner.service" '--pair-listen 0.0.0.0:9123' 'wait: agent listens on the same port'
contains "$ROOT/dev/console" 'Wrapt connects to this server on port 9123' 'wait: console names the port'
ok 'wait mode: an active ufw allows the pair port'

# Without wait mode nothing about Wrapt's key is written.
run_installer nowait "${BASE[@]}" --server https://wrapt.example --pairing-token-file "$TMP/nowait/token"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'nowait run failed'; }
[ ! -e "$ROOT/var/lib/wrapt-runner/wrapt-key" ] || fail 'a Wrapt key appeared without --wait-for-wrapt'
lacks "$ROOT/etc/systemd/system/wrapt-runner.service" '--wait-for-wrapt' 'no wait flag without --wait-for-wrapt'
ok 'without --wait-for-wrapt the unit and the state dir are as before'

# refusals
expect_refused 'refuses --wait-for-wrapt with --server' 'cannot be used together'     "${BASE[@]}" "${WAIT[@]}" --server https://wrapt.example --pairing-token-file /nonexistent
expect_refused 'refuses --wait-for-wrapt without a token file' '--wait-for-wrapt needs --pairing-token-file'     "${BASE[@]}" "${WAIT[@]}"
expect_refused 'refuses --wait-for-wrapt with a missing token file' 'is not readable'     "${BASE[@]}" "${WAIT[@]}" --pairing-token-file /nonexistent
expect_refused 'refuses --wait-for-wrapt without --wrapt-key' '--wait-for-wrapt needs --wrapt-key'     "${BASE[@]}" --wait-for-wrapt --pairing-token-file /nonexistent
expect_refused 'refuses --wrapt-key without --wait-for-wrapt' 'only works with --wait-for-wrapt'     "${BASE[@]}" --wrapt-key "$WKEY" --server https://wrapt.example --pairing-token-file /nonexistent
for bad in \
    "ssh-rsa $WKEY_BODY" \
    "ssh-ed25519 short" \
    "ssh-ed25519 $WKEY_BODY wrapt;touch /tmp/x" \
    "ssh-ed25519 $WKEY_BODY \$(id)" \
    "ssh-ed25519 $WKEY_BODY"$'\n'"ssh-ed25519 $WKEY_BODY" \
    "command=\"x\" ssh-ed25519 $WKEY_BODY" \
    "$WKEY_BODY"; do
    expect_refused "refuses an invalid --wrapt-key ($(printf '%s' "$bad" | head -c 24 | tr -c 'A-Za-z0-9 -' '?'))" 'ssh-ed25519' \
        "${BASE[@]}" --wait-for-wrapt --wrapt-key "$bad" --pairing-token-file /nonexistent
done

# --- OV4g2 D4: --home, the opt-in root helper for promoting this machine to Wrapt's home ---
HOME_ITEMS=(
    etc/systemd/system/wrapt-home.path
    etc/systemd/system/wrapt-home.service
    etc/wrapt/home.conf
    var/lib/wrapt-home
    var/lib/wrapt-runner/home-request
)
nothing_of_the_helper() {
    local what=$1 item
    for item in "${HOME_ITEMS[@]}"; do
        [ ! -e "$ROOT/$item" ] || fail "$what: $item exists"
    done
    lacks "$LOGS/apt-get.log" docker-compose-plugin "$what: apt"
    if [ -e "$LOGS/systemctl.log" ]; then lacks "$LOGS/systemctl.log" wrapt-home "$what: systemctl"; fi
}
# Neither the plain run nor the desktop app's exact argv (apps/desktop/src-tauri/src/lima.rs, the
# Lima VM runs this installer with --kind docker) installs any of it.
run_installer home-off "${BASE[@]}"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'home-off run failed'; }
nothing_of_the_helper 'without --home'
ok 'without --home nothing of the helper is installed'
printf 'LOCALBIN\n' > "$TMP/desktop-binary"
run_installer home-desktop --runner --kind docker --sandbox-binary "$TMP/desktop-binary" --thread-image "$IMAGE"
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'desktop argv run failed'; }
nothing_of_the_helper "the desktop app's argv"
ok "the desktop app's exact argv installs nothing of the helper"

mode_is() { [ -n "$(find "$1" -maxdepth 0 -perm "$2" -print)" ] || fail "$3: mode of $1 is not $2"; }
owned_by() { contains "$LOGS/install.log" "-m $2 -o $3 -g $3 $ROOT/$1" "$1 is created $2 $3"; }

run_installer home-on "${BASE[@]}" --home
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail "home run failed with $RC"; }
HSVC=$ROOT/etc/systemd/system/wrapt-home.service
HPATH=$ROOT/etc/systemd/system/wrapt-home.path
contains "$HSVC" 'ExecStart=/usr/local/bin/wrapt-sandbox home helper --state-dir /var/lib/wrapt-runner --spool /var/lib/wrapt-runner/home-request --home /var/lib/wrapt-home' 'helper ExecStart'
contains "$HSVC" 'Type=oneshot' 'helper type'
contains "$HSVC" 'TimeoutStartSec=30min' 'helper timeout'
contains "$HSVC" 'WantedBy=multi-user.target' 'helper runs once at boot'
lacks "$HSVC" 'User=' 'the helper unit runs as root'
contains "$HPATH" 'DirectoryNotEmpty=/var/lib/wrapt-runner/home-request' 'path watches the spool'
contains "$HPATH" 'Unit=wrapt-home.service' 'path starts the helper'
contains "$HPATH" 'WantedBy=multi-user.target' 'path is enabled'
mode_is "$HSVC" 644 'helper unit'
mode_is "$HPATH" 644 'path unit'
contains "$LOGS/chown.log" "root:root $HSVC" 'helper unit owner'
contains "$LOGS/chown.log" "root:root $HPATH" 'path unit owner'
contains "$LOGS/systemctl.log" 'enable wrapt-home.service' 'helper unit enabled'
contains "$LOGS/systemctl.log" 'enable --now wrapt-home.path' 'path unit enabled and started'
ok 'with --home: wrapt-home.path and wrapt-home.service, root, oneshot, the exact ExecStart, run at boot'

owned_by var/lib/wrapt-home 0755 root
mode_is "$ROOT/var/lib/wrapt-home" 755 '/var/lib/wrapt-home'
contains "$LOGS/install.log" "-d -m 0700 -o wrapt-runner -g wrapt-runner $ROOT/var/lib/wrapt-runner/home-request" 'the spool is the runner agent'"'"'s'
[ -d "$ROOT/var/lib/wrapt-runner/home-request" ] || fail 'no spool directory'
ok 'with --home: /var/lib/wrapt-home is root 0755 and the spool belongs to the runner user'

CONF=$ROOT/etc/wrapt/home.conf
[ "$(cat "$CONF")" = 'server_image_repository=ghcr.io/wrapt-sh/wrapt
web_image_repository=ghcr.io/wrapt-sh/wrapt-web' ] || { cat "$CONF" >&2; fail 'home.conf defaults'; }
mode_is "$CONF" 644 'home.conf'
contains "$LOGS/chown.log" "root:root $CONF" 'home.conf owner'
ok 'with --home: home.conf holds the two default image repositories, root 0644'

contains "$LOGS/apt-get.log" 'install -y docker-compose-plugin' 'compose plugin installed'
ok 'with --home: installs docker-compose-plugin'

# Another repository pair through the flags; the runner itself is unchanged.
run_installer home-repos "${BASE[@]}" --home --server-image-repository registry.example:5000/org/wrapt --web-image-repository registry.example:5000/org/wrapt-web
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'home-repos run failed'; }
[ "$(cat "$ROOT/etc/wrapt/home.conf")" = 'server_image_repository=registry.example:5000/org/wrapt
web_image_repository=registry.example:5000/org/wrapt-web' ] || fail 'home.conf with flags'
ok 'the image repository flags set home.conf'
cmp -s <(sed -e 's/wrapt-home//' "$ROOT/etc/systemd/system/wrapt-runner.service") "$ROOT/etc/systemd/system/wrapt-runner.service" || fail 'runner unit mentions the helper'

expect_refused 'refuses --home with --kind lima' '--home' "${BASE[@]}" --home --kind lima
expect_refused 'refuses --home with --kind kubernetes' '--home' "${BASE[@]}" --home --kind kubernetes
expect_refused 'refuses an image repository flag without --home' 'only work with --home' "${BASE[@]}" --server-image-repository ghcr.io/org/wrapt
for bad in 'ghcr.io/org/wrapt:latest' 'ghcr.io/org/wrapt@sha256:abc' 'Org/Wrapt' 'wrapt' 'ghcr.io/org/wrapt;rm' 'ghcr.io/org/wrapt x' '/org/wrapt' 'ghcr.io//wrapt'; do
    expect_refused "refuses the image repository '$bad'" 'image repository' "${BASE[@]}" --home --web-image-repository "$bad"
done
# --kind lima without --home is as before.
expect_refused 'lima without --home is unchanged' 'not available on Linux' "${BASE[@]}" --kind lima

# A re-run with --home keeps every existing key of daemon.json and never sets the image store.
PRE_HOOK=seed_daemon run_installer home-daemon "${BASE[@]}" --home
[ "$RC" -eq 0 ] || { cat "$OUT" >&2; fail 'home-daemon run failed'; }
python3 -I - "$ROOT/etc/docker/daemon.json" <<'PY' || fail 'daemon.json keys with --home'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["registry-mirrors"] == ["https://mirror.example"], d
assert d["runtimes"]["sysbox-runc"]["path"] == "/usr/bin/sysbox-runc", d
assert "features" not in d and "storage-driver" not in d and "containerd-snapshotter" not in json.dumps(d), d
PY
(cd "$TMP/home-daemon" && env -i HOME="$TMP/home-daemon" PATH="$FAKES:/usr/bin:/bin:/usr/sbin:/sbin" FAKE_LOGS="$LOGS" FAKE_STATUS="$TMP/data/status.txt" \
    WRAPT_INSTALL_TEST_ROOT="$ROOT" bash "$INSTALLER" "${BASE[@]}" --home) > "$OUT" 2>&1 < /dev/null || { cat "$OUT" >&2; fail 'home re-run failed'; }
python3 -I - "$ROOT/etc/docker/daemon.json" <<'PY' || fail 'daemon.json keys after a --home re-run'
import json, sys
d = json.load(open(sys.argv[1]))
assert d["registry-mirrors"] == ["https://mirror.example"], d
assert "features" not in d and "containerd-snapshotter" not in json.dumps(d), d
PY
ok 'a --home run and its re-run keep every key of daemon.json and never set the image store'

echo "all $PASSED checks passed"
