#!/usr/bin/env bash
# p-20 (privileged): real systemd threadd, lazy tunnel delivery, relay, SDK, MCP rotation,
# tmux console hooks, credential scrub and dirty shutdown. Everything is fictional and local.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # container scripts; EXIT diagnostics
source "$(dirname "$0")/../lib.sh"
require_priv

c="$(p_start threadd)" || { t_fail "start container"; t_done; }
# Always retain the daemon's last journal lines on failure, with fictional secrets redacted.
diag() {
  local rc=$?
  if [ "$rc" -ne 0 ]; then
    docker exec "$c" journalctl -u wrapt-threadd -n 80 --no-pager 2>&1 |
      sed -E 's/Bearer[[:space:]]+[^[:space:]]+/Bearer [redacted]/g; s/fictional-[A-Za-z0-9._~+\/=-]+/[redacted]/g' || true
  fi
}
trap diag EXIT
if ! out="$(p_wait_running "$c" 240)"; then t_fail "systemd did not reach running" "$out"; t_done; fi
t_check "threadd is active before settings and certificates arrive" docker exec "$c" systemctl is-active wrapt-threadd.service
pid="$(docker exec "$c" systemctl show -p MainPID --value wrapt-threadd.service)"

scenario="$(mktemp)"
printf '%s\n' '{"name":"p20","marker":"[[scenario:p20]]","steps":[{"text":"p20 agent response."}]}' >"$scenario"
mock="$(start_mock mock20 "$scenario")" || { rm -f "$scenario"; t_fail "start mock LLM and MCP"; t_done; }
rm -f "$scenario"
url="$(mock_url "$mock")"
t_check "stage the scripted control plane's TCP dial recorder" docker cp "$TESTS_DIR/driver/control-standin.mjs" "$c:/tmp/control-standin.mjs"
t_check "start a listener at the non-default loopback tunnel address" docker exec -d "$c" node /tmp/control-standin.mjs --listen 18743 /run/wrapt/p20-dials
if ! docker exec "$c" timeout 10 sh -c 'until test -f /run/wrapt/p20-dials.ready; do sleep 0.1; done'; then
  t_fail "tunnel dial recorder readiness"; t_done
fi
# Delivered after service startup, exactly as the provider applies its version-1 start document.
jq -nc --arg u "$url" '{version:1, endpoints:{wrapt_url:$u,wrapt_mcp_url:($u+"/mcp")}, threadd:{tunnel_addr:"127.0.0.1:18743",tunnel_server_name:"tunnel.wrapt.example"}}' |
  docker exec -i "$c" wrapt-apply-environment || { t_fail "apply start environment"; t_done; }
# Only this test points the real SDK and TUI at a mock model. No daemon flags are overridden.
printf 'ANTHROPIC_BASE_URL=%s\nTERM=xterm-256color\nLANG=C.UTF-8\n' "$url" |
  docker exec -i "$c" sh -c 'cat >> /etc/wrapt/agent.env'

t_check "create a local fixture repository as dev" docker exec -i -u dev -e HOME=/data/home "$c" bash -se <<'REPO'
mkdir -p /tmp/p20-seed/.wrapt
cd /tmp/p20-seed
git init -q -b main
git config user.name 'Example Builder'
git config user.email builder@wrapt.example
printf 'p20 repository\n' > README.md
cat > .wrapt/thread.yaml <<'YAML'
version: 1
setup:
  - "printf 'setup as %s\\n' \"$(id -un)\" > /data/workspace/p20-setup.txt"
egress: [api.wrapt.example]
YAML
git add .
git commit -qm 'Fictional p20 fixture'
git clone -q --bare . /tmp/p20-origin.git
REPO

# A throwaway CA and client certificate, with the same identity SAN as TunnelCa::issue_client.
# The TCP recorder closes before TLS: a recorded accept proves the configured address was dialed.
t_check "deliver throwaway tunnel certificates after boot" docker exec -i "$c" bash -se <<'CERT'
umask 077
cd /run/wrapt/tunnel
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=p20-ca.wrapt.example -keyout ca.key -out ca.pem >/dev/null 2>&1
openssl req -new -newkey rsa:2048 -nodes -subj /CN=sb-20 -keyout key.pem -out client.csr >/dev/null 2>&1
printf '%s\n' 'subjectAltName=URI:urn:harness:tunnel:sb-20:TH-20:p20-machine' 'extendedKeyUsage=clientAuth' > client.ext
openssl x509 -req -in client.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 1 -extfile client.ext -out cert.pem >/dev/null 2>&1
chmod 0644 ca.pem cert.pem
rm -f ca.key ca.srl client.csr client.ext
CERT

t_check "real threadd relay contract completes" node "$TESTS_DIR/driver/control-standin.mjs" "$c" "$mock"
t_eq "lazy settings used without restarting the service" "$pid" "$(docker exec "$c" systemctl show -p MainPID --value wrapt-threadd.service)"
t_check "threadd dialed the delivered non-default tunnel address" docker exec "$c" test -s /run/wrapt/p20-dials
t_check "threadd stays active after the stopped relay report" docker exec "$c" systemctl is-active wrapt-threadd.service

t_done
