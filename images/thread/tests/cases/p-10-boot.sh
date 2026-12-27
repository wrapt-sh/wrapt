#!/usr/bin/env bash
# p-10-boot (privileged): systemd is PID 1 and reaches "running"; SSH host keys are generated at
# boot and differ between containers; chrony stays off in a container; stop is graceful.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"
require_priv

a="$(p_start boot-a)" || { t_fail "start container a"; t_done; }
b="$(p_start boot-b)" || { t_fail "start container b"; t_done; }

for c in "$a" "$b"; do
  if out="$(p_wait_running "$c" 240)"; then t_ok "$c: systemctl is-system-running = running"; else t_fail "$c: systemd did not reach running" "$out"; fi
done
t_eq "PID 1 is systemd" "systemd" "$(docker exec "$a" cat /proc/1/comm)"
t_eq "systemd detects a container" "docker" "$(docker exec "$a" systemd-detect-virt --container)"
t_eq "no failed units" "" "$(docker exec "$a" systemctl --failed --no-pager --no-legend)"
t_check "wrapt-data-init ran for the /data volume" docker exec "$a" systemctl is-active wrapt-data-init.service
t_eq "/data/workspace is owned by dev after boot" "dev:dev" "$(docker exec "$a" stat -c '%U:%G' /data/workspace)"
t_check "wrapt-ssh-hostkeys ran" docker exec "$a" systemctl is-active wrapt-ssh-hostkeys.service
t_check "ssh.service is active" docker exec "$a" systemctl is-active ssh.service
t_check "ssh.socket is not in use (sshd listens by itself)" docker exec "$a" sh -c '! systemctl is-active --quiet ssh.socket'
fa="$(docker exec "$a" ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}')"
fb="$(docker exec "$b" ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}')"
t_check "host keys exist after boot ($fa)" test -n "$fa"
t_check "host keys differ between two containers" test "$fa" != "$fb"
t_check "chrony is not running in a container" docker exec "$a" sh -c '! systemctl is-active --quiet chrony.service'
t_check "docker.service is active" docker exec "$a" systemctl is-active docker.service
t_check "wrapt-threadd.service is active before environment delivery" docker exec "$a" systemctl is-active wrapt-threadd.service
t_eq "the public socket is root:dev 0660" "root:dev 660" "$(docker exec "$a" stat -c '%U:%G %a' /run/wrapt/threadd/threadd.sock)"
t_eq "the control socket is root-only 0600" "root:root 600" "$(docker exec "$a" stat -c '%U:%G %a' /run/wrapt/threadd/control.sock)"
t_check "machine-id is generated at runtime, not baked" docker exec "$a" sh -c 'test -s /etc/machine-id'
t_eq "the two containers do not share a machine-id" "different" "$([ "$(docker exec "$a" cat /etc/machine-id)" != "$(docker exec "$b" cat /etc/machine-id)" ] && echo different || echo same)"

start=$SECONDS
docker stop -t 30 "$a" >/dev/null 2>&1
code="$(docker inspect -f '{{.State.ExitCode}}' "$a")"
# systemd halts on SIGRTMIN+3 and exits by itself; a SIGKILL after the timeout would show as 137.
t_check "docker stop ends systemd by SIGRTMIN+3, not SIGKILL (exit code $code)" test "$code" != 137
t_check "stop took under 25 s ($((SECONDS - start)) s)" test $((SECONDS - start)) -lt 25

t_done
