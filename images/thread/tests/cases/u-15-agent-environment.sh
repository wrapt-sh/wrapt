#!/usr/bin/env bash
# u-15-agent-environment: Wrapt endpoints come from the document. The Acme upstream URL and
# credential arrive together at runtime: threadd exports them for agents and writes a dev-owned
# 0600 tmpfs file. Login (console, ssh) shells never export that file (F2-2, ADR-0055 as built).
# The document's proxy block still configures Docker; no agent or login shell gets proxy variables.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # scripts run in the container; helpers called through t_check
source "$(dirname "$0")/../lib.sh"

mock="$(start_mock mock15)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
proxy="http://$mock:$MOCK_PROXY_PORT"
# The CLIs query the kernel keyring; see u-33. Credentials live only on tmpfs.
c="$(u_start agentenv --network "$NET" --security-opt seccomp=unconfined --tmpfs /run/wrapt:rw,uid=1000,gid=1000,mode=0755)" || { t_fail "start container"; t_done; }
t_check "u_prepare" u_prepare "$c"
apply() { printf '%s' "$1" | docker exec -i "$c" /usr/local/sbin/wrapt-apply-environment; }
AGENT_SH='set -a; . /etc/wrapt/agent.env; set +a; '
agent_exec() {
  docker exec -u dev -w /data/workspace "$c" env HOME=/data/home \
    ACME_API_URL="$url" ACME_BASE_URL="$url" ACME_API_TOKEN=fictional-acme-token \
    timeout 40 bash -c "$AGENT_SH$1"
}
console_exec() { docker exec -u dev -w /data/workspace "$c" env -i HOME=/data/home TERM=dumb timeout 40 bash -lc "$1"; }
since() { mock_requests "$mock" | tail -n +$(($1 + 1)) | jq -s '.'; }
count() { mock_requests "$mock" | jq -s 'length'; }

doc="$(jq -nc --arg u "$url" --arg p "$proxy" '{version: 1, proxy: {http: $p, https: $p, no_proxy: ["localhost", "127.0.0.1"]}, endpoints: {wrapt_url: $u, wrapt_mcp_url: ($u + "/mcp")}}')"
t_check "apply endpoints and a Docker proxy block" apply "$doc"

# --- clean login: Wrapt endpoints only; all Acme values require runtime delivery -------------
t_eq "login shell has Wrapt endpoints and no tokens at rest" "$url|$url/mcp||" \
  "$(console_exec 'echo "$WRAPT_URL|$WRAPT_MCP_URL|${WRAPT_TOKEN-}|${ACME_API_TOKEN-}"')"
t_eq "without the tmpfs credential file a fresh login has no Acme runtime variable" "" \
  "$(console_exec 'env | grep -E "^ACME_(API_URL|BASE_URL|API_TOKEN)=" || true')"
t_eq "agent receives both upstream URL names and the token directly" "$url|$url|fictional-acme-token" \
  "$(agent_exec 'echo "$ACME_API_URL|$ACME_BASE_URL|$ACME_API_TOKEN"')"

# Acme stands for any connected service. No tool of it is in the image: this case only proves how a runtime
# credential reaches an agent process and no login shell.

# --- the console never exports the runtime credential file (F2-2) -----------------------------------
t_check "root delivers credentials as threadd does" write_agent_credentials "$c" <<CREDS
WRAPT_TOKEN=fictional-wrapt-agent-token
ACME_API_TOKEN=fictional-acme-token
ACME_API_URL=$url
ACME_BASE_URL=$url
CREDS
t_eq "a login shell exports no credential variable, with the file present" "" \
  "$(console_exec 'env | grep -E "^(ACME_(API_URL|BASE_URL|API_TOKEN)|WRAPT_TOKEN)=" || true')"
t_check "root scrubs runtime credentials" docker exec -u root "$c" rm /run/wrapt/agent-credentials.env

# --- a proxy document never reaches agent or console environments --------------------------------
t_eq "agent.env has no proxy assignment" "" "$(docker exec "$c" sh -c 'grep -iE "^[A-Za-z_]*_proxy=" /etc/wrapt/agent.env || true')"
t_eq "headless process has no proxy variable" "" "$(agent_exec 'env | grep -iE "^[A-Za-z_]*_proxy=" || true')"
t_eq "fresh login shell has no proxy variable" "" "$(console_exec 'env | grep -iE "^[A-Za-z_]*_proxy=" || true')"
t_eq "the recording proxy saw no request" "0" "$(mock_requests "$mock" | jq -s '[.[] | select(.proxy)] | length')"
if [ "$T_FAIL" -gt 0 ]; then mock_requests "$mock"; fi
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
