#!/usr/bin/env bash
# Shared setup and diagnostics for u-43/u-44. Source after tests/lib.sh; c, mock and url are case-local.
# shellcheck shell=bash
# shellcheck disable=SC2034,SC2154,SC2317,SC2329  # globals and helpers shared with the sourcing cases

# driver_prepare <claude|codex> <case number>: one container, shared agent homes across all launches.
driver_prepare() {
  local agent="$1" number="$2" doc
  c="$(u_start "driver$number-$agent" --network "$NET" --tmpfs /run/wrapt:rw,uid=1000,gid=1000,mode=0755)" || return 1
  u_prepare "$c" || return 1
  doc="$(jq -nc --arg u "$url" --arg p "http://$mock:$MOCK_PROXY_PORT" '{version:1, proxy:{http:$p,https:$p,no_proxy:["localhost","127.0.0.1"]}, endpoints:{wrapt_url:$u,wrapt_mcp_url:($u+"/mcp")}}')"
  docker exec -i "$c" /usr/local/sbin/wrapt-apply-environment <<<"$doc" || return 1
  docker cp "$TESTS_DIR/driver" "$c:/tmp/driver" || return 1
  start_mcp_forwarder "$c" || return 1
  # This is a test-only user config; the image's /etc/codex/config.toml is left intact.
  docker exec -i -u dev "$c" sh -c 'cat > /data/home/.codex/config.toml' <<TOML
model_provider = "mock"
model = "gpt-mock"
model_reasoning_effort = "low"
# Unknown-model fallback metadata omits apply_patch in 0.163.0. Keep the fictional model and give
# only these tests a catalog with the real custom tool enabled; production config stays intact.
model_catalog_json = "/tmp/driver/mock-models.json"
[tools.update_plan]
enabled = true
[model_providers.mock]
name = "mock"
base_url = "$url/v1"
wire_api = "responses"
env_key = "MOCK_LLM_KEY"
TOML
  AGENT_ENV=(env -u WRAPT_TOKEN HOME=/data/home USER=dev TERM=xterm-256color LANG=C.UTF-8 LC_ALL=C.UTF-8
    CLAUDE_CONFIG_DIR=/data/home/.claude CODEX_HOME=/data/home/.codex
    ACME_API_TOKEN=fictional-acme-token
    ACME_API_URL="$url" ACME_BASE_URL="$url"
    CLAUDE_CODE_OAUTH_TOKEN=fictional-claude-oauth-G2-TEST ANTHROPIC_BASE_URL="$url"
    MOCK_LLM_KEY=fictional-mock-key-G2-TEST)
}
# driver_exec <argv...>: agent.env, static Acme credential and homes; Wrapt MCP auth stays
# in the separately running forwarder. The CLI wrapper reads its tmpfs file at use time.
driver_exec() {
  docker exec -u dev -w /data/workspace "$c" "${AGENT_ENV[@]}" bash -c 'set -a; . /etc/wrapt/agent.env; set +a; exec "$@"' _ "$@"
}
# driver_run <host script.json> <stdout file> <stderr file>
driver_run() {
  docker cp "$1" "$c:/tmp/driver-script.json" &&
    docker exec "$c" chmod 0644 /tmp/driver-script.json &&
    driver_exec timeout 180 node /tmp/driver/threadd-standin.mjs /tmp/driver-script.json >"$2" 2>"$3"
}
# driver_diag <stdout file> <stderr file>: protocol and compact mock evidence, never model tokens.
driver_diag() {
  printf '\n--- driver protocol ---\n'; cat "$1" || true
  printf '\n--- driver stderr ---\n'; cat "$2" || true
  printf '\n--- loopback MCP forwarder ---\n'
  docker exec "$c" cat /run/wrapt/test-mcp-forwarder.log 2>&1 || true
  printf '\n--- mock requests (tools offered, no model credentials or request bodies) ---\n'
  mock_requests "$mock" | jq -cs '.' | jq -c -f "$TESTS_DIR/driver/mock-records.jq" || true
  printf '\n--- mock logs ---\n'; docker logs "$mock" 2>&1 || true
  printf '\n--- session files ---\n'
  docker exec "$c" find /data/home/.claude/projects /data/home/.codex/sessions -type f 2>/dev/null || true
}
