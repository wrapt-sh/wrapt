#!/usr/bin/env bash
# 90-config: permissions of the copied files/, unit enablement and masks, machine-specific state.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

# --- start-contract scripts -------------------------------------------------------------------
for f in wrapt-container-init wrapt-data-init wrapt-apply-environment; do
  chmod 0755 "/usr/local/sbin/$f"
done
chmod 0755 /usr/local/bin/gh
for f in /usr/local/lib/wrapt/ssh-session /usr/local/lib/wrapt/shims/claude /usr/local/lib/wrapt/shims/codex; do
  chown root:root "$f"
  chmod 0755 "$f"
done
chown root:root /etc/profile.d/wrapt-agent-homes.sh
chmod 0644 /etc/profile.d/wrapt-agent-homes.sh
# OpenCode's system config (Linux reads /etc/opencode; it outranks user and project files): sessions are
# never shared (ADR-0118 OS5c-1). Root-owned, so the agent cannot change it.
chown -R root:root /etc/opencode
chmod 0755 /etc/opencode
chmod 0644 /etc/opencode/opencode.json

# Codex system config rendered without optional blocks, so Codex is configured before an environment
# is applied (wrapt-apply-environment renders it again, with them, at every start).
/usr/local/sbin/wrapt-apply-environment --codex-default

# Baked Docker defaults; wrapt-apply-environment merges the environment on top of the base.
install -m 0644 /etc/docker/daemon.base.json /etc/docker/daemon.json

# The base of /etc/environment (PATH); wrapt-apply-environment appends generated lines to it.
install -d -m 0755 /etc/wrapt
if [ ! -e /etc/wrapt/environment.base ]; then
  if [ -f /etc/environment ]; then cp /etc/environment /etc/wrapt/environment.base; else : >/etc/wrapt/environment.base; fi
fi
# threadd starts every agent process (driver, console agent, setup, git) from an empty environment
# with all of environment.base, then agent.env and the dev identity (ADR-0051). The base therefore
# also carries the system locale (00-base.sh), which a process without a login would not get.
lang="$(sed -n 's/^LANG=//p' /etc/default/locale | tr -d '"')"
[ -n "$lang" ] || die "no LANG in /etc/default/locale"
env_base_set LANG "$lang"

# --- systemd -----------------------------------------------------------------------------------
# sshd runs as a service bound to 127.0.0.1, not through Ubuntu's socket activation (port 22 on all
# addresses).
# Ubuntu's early drop-in Include precedes global-only settings such as UsePAM and Subsystem.
# Put the conditional at the end of the main file; `Match all` cannot restore global scope.
if ! grep -qF 'ForceCommand /usr/local/lib/wrapt/ssh-session' /etc/ssh/sshd_config; then
  cat >>/etc/ssh/sshd_config <<'SSH'

Match User dev
    ForceCommand /usr/local/lib/wrapt/ssh-session
SSH
fi
systemctl disable ssh.socket 2>/dev/null || true
systemctl mask ssh.socket
systemctl enable ssh.service docker.service containerd.service chrony.service \
  wrapt-data-init.service wrapt-ssh-hostkeys.service wrapt-threadd.service

# Units that must not run by themselves (every machine), plus, in the OCI build only (ENV container=docker),
# the units that fail or do nothing in a container. A VM keeps its networking, udev, consoles and mounts.
mapfile -t mask_units < <(units_to_mask)
systemctl mask "${mask_units[@]}"

# --- pre-rename names resolve for one release (ADR-0113, ADR-0124, removed in WR3) -------------------
# Scripts in the company's repositories and old habits call `wp` and `harness`, and images built
# before the rename keep their `workplace` paths. The real directories are the `wrapt` ones; the old
# names are links to them.
ln -sfn wrapt /usr/local/bin/harness # legacy (ADR-0124): removed in WR3
ln -sfn wrapt /usr/local/bin/wp # legacy (ADR-0124): removed in WR3
ln -sfn wrapt /usr/local/lib/workplace # legacy (ADR-0124): removed in WR3
ln -sfn wrapt /etc/workplace # legacy (ADR-0124): removed in WR3
ln -sfn wrapt /usr/local/lib/harness # legacy (ADR-0124): removed in WR3
ln -sfn wrapt /etc/harness # legacy (ADR-0124): removed in WR3

# --- nothing machine-specific or secret ships -----------------------------------------------------
rm -f /etc/ssh/ssh_host_*
: >/etc/machine-id
rm -f /var/lib/dbus/machine-id
ln -s /etc/machine-id /var/lib/dbus/machine-id
find /tmp /var/tmp -mindepth 1 -delete
rm -rf /var/log/apt /var/log/dpkg.log /var/log/alternatives.log /var/log/bootstrap.log /var/log/faillog /var/log/lastlog
rm -rf /var/lib/apt/lists/* /var/cache/apt/*
log finished
