#!/usr/bin/env bash
# u-42-sdks: the pinned Agent SDK and Codex SDK drive the image's own claude and codex binaries (plan D9,
# G4): one query() turn with pathToClaudeCodeExecutable, bypassPermissions and a Bash tool, and one Codex
# SDK turn with the path override, both against the mock, as dev with the image's Node 24. The mock model
# provider and the base URL are the test's own (fictional key, never in the image). The Claude half needs the
# anthropic fragment (claude and /opt/wrapt/agent-sdk, OS7d-3b); it is skipped on an image without it.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

mock="$(start_mock mock42)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
c="$(u_start sdks --network "$NET")" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
doc="$(jq -nc --arg u "$url" '{version: 1, endpoints: {wrapt_url: $u, wrapt_mcp_url: ($u + "/mcp")}}')"
t_check "apply an environment that points the Wrapt MCP URL at the mock" bash -c "printf '%s' '$doc' | docker exec -i '$c' /usr/local/sbin/wrapt-apply-environment"
t_check "start threadd's stand-in loopback MCP forwarder" start_mcp_forwarder "$c"
docker cp "$TESTS_DIR/sdk/sdk-turns.mjs" "$c:/tmp/sdk-turns.mjs"
docker exec "$c" chmod 0644 /tmp/sdk-turns.mjs
want() { docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version $1"; }
has_claude=0; image_has_tool claude && has_claude=1
sdk_want="$(docker exec "$c" bash -c 'VERSIONS_TOML=/usr/local/lib/wrapt/layers/anthropic/versions.toml; . /usr/local/lib/wrapt/lib/common.sh; version agents.claude_agent_sdk' 2>/dev/null)"
cc_want="$(layer_pin anthropic claude)"
run_sdk() { # run_sdk <claude|codex>: one JSON line on stdout
  docker exec -u dev -w /data/workspace -e HOME=/data/home -e "MOCK_URL=$url" -e CLAUDE_CODE_OAUTH_TOKEN=fictional-claude-oauth-AG1-TEST-0002 \
    "$c" \
    bash -c 'set -a; . /etc/wrapt/agent.env; set +a; exec node /tmp/sdk-turns.mjs "$1"' _ "$1"
}

t_eq "the image's default node is 24" "v24" "$(docker exec -u dev "$c" bash -lc 'node --version' | cut -d. -f1)"

# --- Agent SDK -> /usr/local/bin/claude -----------------------------------------------------------------------
errf="$(mktemp)"
if [ "$has_claude" = 1 ]; then
res="$(run_sdk claude 2>"$errf" | tail -1)"
t_eq "the Agent SDK turn succeeds" "success" "$(jq -r .result_subtype <<<"$res" 2>/dev/null)"
[ "$(jq -r .result_subtype <<<"$res" 2>/dev/null)" = success ] || { echo "$res" | cut -c1-600; head -20 "$errf"; }
t_eq "...with the SDK version of the fragment" "$sdk_want" "$(jq -r .sdk_version <<<"$res" 2>/dev/null)"
t_eq "...driving the system binary at the fragment's Claude Code version" "$cc_want|/usr/local/bin/claude" \
  "$(jq -r '"\(.init_claude_code_version)|\(.system_binary)"' <<<"$res" 2>/dev/null)"
t_eq "...in bypassPermissions mode" "bypassPermissions" "$(jq -r .permission_mode <<<"$res" 2>/dev/null)"
t_eq "...and it ran a Bash tool" "Bash" "$(jq -r '.tools_used | join(",")' <<<"$res" 2>/dev/null)"
t_eq "...whose file exists" "wrapt-g4-sdk-claude" "$(docker exec "$c" cat /data/workspace/sdk-claude.txt 2>/dev/null)"
echo "  info - claude: $(jq -c '{sdk_version, system_version, init_claude_code_version}' <<<"$res" 2>/dev/null)"
else
  echo "  info - no anthropic fragment in this image: the Agent SDK turn is covered by u-47 (agent_unavailable)"
fi

# --- Codex SDK -> /usr/local/bin/codex ---------------------------------------------------------------------------
res="$(run_sdk codex 2>"$errf" | tail -1)"
t_eq "the Codex SDK turn succeeds" "sdk-codex finished." "$(jq -r .final_response <<<"$res" 2>/dev/null)"
[ "$(jq -r .final_response <<<"$res" 2>/dev/null)" = "sdk-codex finished." ] || { echo "$res" | cut -c1-600; head -20 "$errf"; }
t_eq "...with the SDK version of the manifest" "$(want agents.codex_sdk)" "$(jq -r .sdk_version <<<"$res" 2>/dev/null)"
t_eq "...driving the system binary at the manifest's Codex version" "/usr/local/bin/codex|codex-cli $(want tools.codex.version)" \
  "$(jq -r '"\(.system_binary)|\(.system_version)"' <<<"$res" 2>/dev/null)"
t_eq "...and it ran a command that exited 0" "0" "$(jq -r '.commands | join(",")' <<<"$res" 2>/dev/null)"
t_eq "...whose file exists" "wrapt-g4-sdk-codex" "$(docker exec "$c" cat /data/workspace/sdk-codex.txt 2>/dev/null)"
echo "  info - codex: $(jq -c '{sdk_version, system_version, items}' <<<"$res" 2>/dev/null)"

rm -f "$errf"
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
