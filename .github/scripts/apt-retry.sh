#!/usr/bin/env bash
# Run one apt-get command as root with a hard time bound and a bounded retry.
#
# On 3 and 4 December 2026 `apt-get update` hung for about 44 minutes on the Azure Ubuntu mirror and
# the job timeout cancelled test shards. `Acquire::Retries` only retries failed downloads; a
# connection that stalls is never retried. So every attempt runs under `timeout`, apt gives up on a
# silent connection after 30 seconds, and a stalled attempt is retried. `Dpkg::Use-Pty=0` keeps dpkg
# in the same process group (by default apt starts it in its own session), so the timeout also stops
# a hung installer and releases the dpkg lock.
#
# Usage: apt-retry.sh <attempt-timeout-minutes> <apt-get arguments...>
#   apt-retry.sh 2 update -q
#   apt-retry.sh 3 install -y -q tmux openssh-server
#
# Up to 3 attempts. After a timed-out `install`, `dpkg --configure -a` (under its own timeout) leaves
# no half-configured package for the next attempt. Exits with the last attempt's status, so a real
# failure such as an unknown package still fails the step.
#
# Test-only overrides: APT_RETRY_ATTEMPTS, APT_RETRY_PAUSE (seconds), APT_RETRY_TIMEOUT_UNIT (m),
# APT_RETRY_KILL_AFTER (30s), APT_RETRY_RECOVERY (dpkg timeout in units, 1).
set -u

minutes="${1:?usage: apt-retry.sh <attempt-timeout-minutes> <apt-get arguments...>}"
shift
attempts="${APT_RETRY_ATTEMPTS:-3}"
pause="${APT_RETRY_PAUSE:-5}"
unit="${APT_RETRY_TIMEOUT_UNIT:-m}"
kill_after="${APT_RETRY_KILL_AFTER:-30s}"
recovery="${APT_RETRY_RECOVERY:-1}"

status=0
for i in $(seq 1 "$attempts"); do
  sudo timeout --kill-after="$kill_after" "${minutes}${unit}" apt-get \
    -o Acquire::Retries=5 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 -o Dpkg::Use-Pty=0 "$@"
  status=$?
  if [ "$status" -eq 0 ]; then
    exit 0
  fi
  echo "apt-retry: attempt $i of $attempts failed with status $status (124 and 137 mean it was cut by the ${minutes}${unit} limit)" >&2
  if [ "$status" -eq 124 ] || [ "$status" -eq 137 ]; then
    case "${1:-}" in
      install | upgrade | dist-upgrade)
        sudo timeout --kill-after="$kill_after" "${recovery}${unit}" dpkg --configure -a || true
        ;;
    esac
  fi
  if [ "$i" -lt "$attempts" ]; then
    sleep "$pause"
  fi
done
exit "$status"
