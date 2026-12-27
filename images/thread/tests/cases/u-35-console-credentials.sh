#!/usr/bin/env bash
# u-35-console-credentials (F2-2): a second read-write console viewer must not be able to read the
# thread owner's credentials. The console `shell` window is a tmux window started as a `dev` login
# shell. Only the current owner opens a writable console, and the credentials are
# not exported into console or ssh login shells (the `wrapt` CLI reads the tmpfs file itself),
# so `env` in that shell must show no seat token, Acme key or agent token. A uid split and
# no-sudo are NOT part of the decision: the owner reading their own seat is accepted.
# Everything is fictional.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # scripts run in the container; helpers called through t_check
source "$(dirname "$0")/../lib.sh"

SEAT=sk-ant-oat01-FICTIONAL-example-token
ACME=fictional-acme-key-u35
AGENT=fictional-wrapt-agent-token-u35

c="$(u_start consolecreds --security-opt seccomp=unconfined --tmpfs /run/wrapt:rw,uid=1000,gid=1000,mode=0755)" || { t_fail "start container"; t_done; }
t_check "u_prepare" u_prepare "$c"

t_check "root delivers the runtime credential file as threadd does" write_agent_credentials "$c" <<CREDS
WRAPT_TOKEN=$AGENT
ACME_API_TOKEN=$ACME
ACME_API_URL=https://acme.wrapt.example
ACME_BASE_URL=https://acme.wrapt.example
CREDS

# A stand-in for the agent driver: a long-lived process holding the seat token, the Acme key and
# the agent token in its environment, as threadd's driver launch does (seat.rs, credentials.rs).
# It runs as the agent's own user when the image has one, and as dev otherwise (today).
driver_user=dev
if docker exec "$c" getent passwd agent >/dev/null 2>&1; then driver_user=agent; fi
t_check "start the driver stand-in holding the credentials in its environment" \
  docker exec -d -u "$driver_user" -e CLAUDE_CODE_OAUTH_TOKEN="$SEAT" -e ACME_API_TOKEN="$ACME" -e WRAPT_TOKEN="$AGENT" \
  "$c" sleep 7351
if ! docker exec "$c" timeout 10 sh -c 'until pgrep -f "^sleep 7351$" >/dev/null; do sleep 0.1; done'; then
  t_fail "driver stand-in is running"; t_done
fi

# The console shell: a fresh dev login shell, exactly as tmux starts the `shell` window.
viewer() { docker exec -u dev -w /data/workspace "$c" env -i HOME=/data/home TERM=dumb timeout 40 bash -lc "$1"; }
# Prints the names of the secrets found in stdin; empty when none leaks.
found() {
  local text
  text="$(cat)"
  for pair in "seat:$SEAT" "acme:$ACME" "agent:$AGENT"; do
    case "$text" in *"${pair#*:}"*) printf '%s ' "${pair%%:*}" ;; esac
  done
}

t_eq "env in the console shell shows no credential value" "" "$(viewer 'env' | found)"
t_eq "the console shell has no credential variable names either" "" \
  "$(viewer 'env | grep -E "^(WRAPT_TOKEN|ACME_API_TOKEN|ACME_API_URL|ACME_BASE_URL|CLAUDE_CODE_OAUTH_TOKEN|CODEX_AUTH)=" | cut -d= -f1 || true')"
t_eq "an ssh-style login shell exports nothing either" "" "$(viewer 'env' | found)"
t_check "no profile.d script reads the credential file" docker exec "$c" sh -c '! grep -rl agent-credentials /etc/profile.d /etc/bash.bashrc /etc/environment'
# Residual (accepted, F2-2 decision): only the current owner gets a writable console, and `dev`
# shares the driver's uid and has sudo, so the owner can read their own seat from /proc. That is
# the owner's own seat; collaborators and the previous owner are read-only (see the Rust tests).
# The `wrapt` CLI still reads the tmpfs file itself.
t_eq "the wrapt wrapper still takes its token from the tmpfs file" "ok" \
  "$(viewer 'grep -q "^WRAPT_TOKEN=" /run/wrapt/agent-credentials.env && echo ok')"

t_done
