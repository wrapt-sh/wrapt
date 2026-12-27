#!/usr/bin/env bash
# The SSH tunnel loop of dev/threads-remote.sh (plan D8). Runs on the Mac, in the background
# (tunnels up) or in the foreground (tunnels run, for launchd). Must work under macOS /bin/bash 3.2.
# Inputs: the WRAPT_THREADS_REMOTE_* variables the wrapper exports.
# Test-only variables (not for normal use):
#   WRAPT_THREADS_REMOTE_TEST_BACKOFF_FIXED  sleep this many seconds (may be fractional) instead of the backoff
#   WRAPT_THREADS_REMOTE_TEST_STABLE_SECS    seconds a connection must last to reset the backoff (default 60)
#   WRAPT_THREADS_REMOTE_TEST_START_BARRIER  path; the loop waits (up to ~10 s) until it exists, right before it
#                                              takes the lock, so tests can start several loops at once
#   WRAPT_THREADS_REMOTE_TEST_LOCK_GRACE_TICKS  50 ms polls to wait for a lock's PID file before it counts as stale (default 40)
set -u

# Old HARNESS_ names still work for one release (ADR-0113, removed in RN2).
# shellcheck source=dev/lib/legacy-env.sh
. "${BASH_SOURCE[0]%/*}/../lib/legacy-env.sh"

log() { printf '%s tunnel-loop: %s\n' "$(date '+%Y-%m-%dT%H:%M:%S%z')" "$*"; }
die() { log "error: $*" >&2; exit 1; }

ALIAS=${WRAPT_THREADS_REMOTE_HOST-}
[[ $ALIAS =~ ^[A-Za-z0-9][A-Za-z0-9_.-]*$ ]] || die 'WRAPT_THREADS_REMOTE_HOST is missing or malformed'
FWD=${WRAPT_THREADS_REMOTE_FORWARD_IP-}
[[ $FWD =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die 'WRAPT_THREADS_REMOTE_FORWARD_IP is missing or malformed'
PORTS=${WRAPT_THREADS_REMOTE_PORTS-}
if [ -n "$PORTS" ]; then
    [[ $PORTS =~ ^[0-9]{1,5}(,[0-9]{1,5})*$ ]] || die 'WRAPT_THREADS_REMOTE_PORTS is malformed'
fi
STATE_DIR=${WRAPT_THREADS_REMOTE_STATE_DIR-}
case $STATE_DIR in /*) ;; *) die 'WRAPT_THREADS_REMOTE_STATE_DIR must be an absolute path' ;; esac
DIR=$STATE_DIR/$ALIAS
SOCKET=$DIR/docker.sock
PIDFILE=$DIR/tunnel.pid
[ "${#SOCKET}" -le 100 ] || die "socket path is longer than 100 bytes: $SOCKET"
STABLE_SECS=${WRAPT_THREADS_REMOTE_TEST_STABLE_SECS:-60}
FIXED=${WRAPT_THREADS_REMOTE_TEST_BACKOFF_FIXED-}

SSH_ARGS=(-N -o BatchMode=yes)
if [ -n "${WRAPT_THREADS_REMOTE_SSH_CONFIG-}" ]; then SSH_ARGS+=(-F "$WRAPT_THREADS_REMOTE_SSH_CONFIG"); fi
SSH_ARGS+=(-o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3
    -o StreamLocalBindUnlink=yes -o StreamLocalBindMask=0177 -o ControlMaster=no -o ControlPath=none
    -o ForwardAgent=no -o ForwardX11=no -o RequestTTY=no -o PermitLocalCommand=no
    -L "$SOCKET:/var/run/docker.sock")
if [ -n "$PORTS" ]; then
    IFS=, read -r -a PORT_LIST <<< "$PORTS"
    for port in "${PORT_LIST[@]}"; do
        SSH_ARGS+=(-R "$FWD:$port:127.0.0.1:$port")
    done
fi
SSH_ARGS+=("$ALIAS")

umask 077
mkdir -p "$DIR" || die "could not create $DIR"
chmod 700 "$DIR" || die "could not protect $DIR"

LOCK=$DIR/tunnel.lock
TAKEOVER=$DIR/tunnel.lock.takeover
GRACE_TICKS=${WRAPT_THREADS_REMOTE_TEST_LOCK_GRACE_TICKS:-40}
OWNED=false
# Only the process that created the lock cleans up (socket, PID file, and the lock last); a process
# that never acquired it removes nothing. Set before acquiring, so a signal or die also releases it.
release() {
    if [ "$OWNED" = true ]; then
        OWNED=false
        rm -f "$SOCKET" "$PIDFILE"
        rm -rf "$LOCK"
    fi
}
trap release EXIT
trap 'exit 1' TERM INT HUP

if [ -n "${WRAPT_THREADS_REMOTE_TEST_START_BARRIER-}" ]; then
    for ((i = 0; i < 200; i++)); do
        [ -e "$WRAPT_THREADS_REMOTE_TEST_START_BARRIER" ] && break
        sleep 0.05
    done
fi

is_loop() {   # PID is alive and is a tunnel loop
    [[ $1 =~ ^[0-9]+$ ]] && kill -0 "$1" 2>/dev/null \
        && [[ $(ps -o command= -p "$1" 2>/dev/null) == *tunnel-loop.sh* ]]
}
# The PID in the lock. An owner may sit between its mkdir and its PID write, so wait a little for it;
# empty when the lock has no PID after the grace period or has vanished.
lock_owner() {
    local ticks=0 owner=''
    while :; do
        owner=$(cat "$LOCK/pid" 2>/dev/null || true)
        if [ -n "$owner" ] || [ ! -d "$LOCK" ] || [ "$ticks" -ge "$GRACE_TICKS" ]; then break; fi
        ticks=$((ticks + 1))
        sleep 0.05
    done
    printf '%s' "$owner"
}
# mkdir is atomic on macOS and Linux (macOS has no flock). The lock lives for the whole loop, child ssh
# included. A stale lock (owner dead, PID reused by a non-loop, or no PID written) is removed under a second
# short-lived mkdir lock so two recoverers cannot both win: under it the lock is read again, and it is
# removed only if it still names the same stale owner (or still has none after another grace period).
acquire_lock() {
    local attempt owner again
    for ((attempt = 0; attempt < 10; attempt++)); do
        if mkdir "$LOCK" 2>/dev/null; then
            OWNED=true
            printf '%s\n' "$$" > "$LOCK/pid.$$" || die "could not write $LOCK/pid"
            mv -f "$LOCK/pid.$$" "$LOCK/pid" || die "could not write $LOCK/pid"
            return 0
        fi
        owner=$(lock_owner)
        [ -d "$LOCK" ] || continue   # released meanwhile: take it
        if is_loop "$owner"; then die "a tunnel loop is already running (PID $owner)"; fi
        if mkdir "$TAKEOVER" 2>/dev/null; then
            again=$(lock_owner)
            if [ -d "$LOCK" ] && [ "$again" = "$owner" ] && ! is_loop "$again"; then rm -rf "$LOCK"; fi
            rmdir "$TAKEOVER" 2>/dev/null
        else
            sleep 0.1   # another recoverer is at work
        fi
    done
    die "could not take the tunnel lock $LOCK (if no tunnel loop is starting, remove $TAKEOVER and try again)"
}
acquire_lock
printf '%s\n' "$$" > "$PIDFILE.$$" || die "could not write $PIDFILE"
mv -f "$PIDFILE.$$" "$PIDFILE" || die "could not write $PIDFILE"

CHILD=''
SLEEPER=''
shutdown() {
    trap '' TERM INT HUP
    log "stopping on signal"
    if [ -n "$SLEEPER" ]; then kill "$SLEEPER" 2>/dev/null; fi
    if [ -n "$CHILD" ]; then
        kill "$CHILD" 2>/dev/null
        wait "$CHILD" 2>/dev/null
    fi
    exit 0   # the EXIT trap removes the socket, the PID file and the lock, after the child has gone
}
trap shutdown TERM INT HUP

backoff=1
while :; do
    START=$(date +%s)
    log "starting ssh to $ALIAS (forward $FWD, ports: ${PORTS:-none})"
    ssh "${SSH_ARGS[@]}" &
    CHILD=$!
    wait "$CHILD"
    STATUS=$?
    CHILD=''
    DURATION=$(( $(date +%s) - START ))
    if [ "$DURATION" -ge "$STABLE_SECS" ]; then backoff=1; fi
    DELAY=${FIXED:-$backoff}
    log "ssh exited with status $STATUS after ${DURATION}s; reconnecting in ${DELAY}s"
    sleep "$DELAY" &
    SLEEPER=$!
    wait "$SLEEPER"
    SLEEPER=''
    backoff=$(( backoff * 2 ))
    if [ "$backoff" -gt 30 ]; then backoff=30; fi
done
