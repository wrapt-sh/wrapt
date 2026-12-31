#!/usr/bin/env bash
# u-40-claude: Claude Code 2.1.304 completes a scripted task against the mock (plan G4, D12, D13, D18):
# a Bash call that writes a file, a call of the Wrapt MCP tool, a final answer, with the managed
# settings, hooks, plugins, skills and memory of the image. The model endpoint and the OAuth token are
# fictional and exist in the test process only (never in the image). Claude half of u-32: the token is
# found nowhere on disk afterwards.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

TOKEN='fictional-claude-oauth-AG1-TEST-0001'
# Claude Code comes with the anthropic fragment (OS7d-3b); the plain base image has none (u-47 covers it).
image_has_tool claude || t_skip "the image has no claude (no anthropic fragment)"
mock="$(start_mock mock40)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
c="$(u_start claude --network "$NET")" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
doc="$(jq -nc --arg u "$url" '{version: 1, endpoints: {wrapt_url: $u, wrapt_mcp_url: ($u + "/mcp")}}')"
t_check "apply an environment that points the Wrapt MCP URL at the mock" bash -c "printf '%s' '$doc' | docker exec -i '$c' /usr/local/sbin/wrapt-apply-environment"
t_check "start threadd's stand-in loopback MCP forwarder" start_mcp_forwarder "$c"
docker exec "$c" touch /tmp/before-run
docker exec "$c" rm -f /run/wrapt/threadd-stub/hooks.jsonl

out="$(mktemp)" err="$(mktemp)" norm="$(mktemp)"
# agent.env supplies Wrapt endpoints.
docker exec -u dev -w /data/workspace -e HOME=/data/home -e "CLAUDE_CODE_OAUTH_TOKEN=$TOKEN" -e "ANTHROPIC_BASE_URL=$url" "$c" \
  bash -c 'set -a; . /etc/wrapt/agent.env; set +a; exec claude -p --permission-mode bypassPermissions --output-format stream-json --verbose "$1"' _ \
  '[[scenario:claude-basic]] Write the proof file, ask Wrapt who you are, and report.' >"$out" 2>"$err"
rc=$?
t_eq "claude -p exits 0" "0" "$rc"
[ "$rc" = 0 ] || { echo "stderr:"; head -40 "$err"; echo "stdout tail:"; tail -5 "$out" | cut -c1-600; }
t_eq "the file the Bash call wrote exists, written by dev" "wrapt-g4-claude|dev" \
  "$(docker exec "$c" sh -c 'cat /data/workspace/claude-basic.txt; stat -c "%U" /data/workspace/claude-basic.txt' | paste -sd'|' -)"

# --- the stream ----------------------------------------------------------------------------------------------
t_eq "the stream is JSON lines" "true" "$(jq -s 'length > 5' "$out" 2>/dev/null || echo false)"
init="$(jq -c 'select(.type == "system" and .subtype == "init")' "$out" | head -1)"
t_eq "init: Claude Code version" "$(layer_pin anthropic claude)" "$(jq -r .claude_code_version <<<"$init")"
t_eq "init: bypassPermissions, cwd /data/workspace" "bypassPermissions /data/workspace" "$(jq -r '"\(.permissionMode) \(.cwd)"' <<<"$init")"
t_eq "init: the Wrapt MCP server is connected" "connected" "$(jq -r '.mcp_servers[] | select(.name | test("wrapt")) | .status' <<<"$init")"
t_eq "init: the Wrapt MCP server is the only one" "1" "$(jq '.mcp_servers | length' <<<"$init")"
t_eq "init: the Wrapt skills are loaded, and none of a plugin" "wrapt:wrapt-context,wrapt:wrapt-writes" \
  "$(jq -r '[.skills[] | select(test("^wrapt:"))] | sort | join(",")' <<<"$init")"
t_eq "init: only the Wrapt plugin is enabled from the local marketplace" "wrapt@wrapt" \
  "$(jq -r '[.plugins[].source | select(endswith("@wrapt"))] | sort | join(" ")' <<<"$init")"
t_eq "init: no WebFetch tool" "0" "$(jq '[.tools[] | select(. == "WebFetch")] | length' <<<"$init")"
t_eq "init: the Wrapt MCP tool is among the tools" "1" "$(jq '[.tools[] | select(test("wrapt_whoami$"))] | length' <<<"$init")"
t_eq "the Wrapt result is in the stream" "1" "$(jq -s '[.[] | select(.type == "user") | .message.content[]? | select(.type == "tool_result") | select((.content | tostring) | test("@maya"))] | length' "$out")"
t_eq "result: success, 3 turns" "success 3" "$(jq -rs 'map(select(.type == "result")) | last | "\(.subtype) \(.num_turns)"' "$out")"

# --- the mock's record ---------------------------------------------------------------------------------------------
reqs="$(mock_requests "$mock")"
mcp="$(jq -s '[.[] | select(.path == "/mcp")]' <<<"$reqs")"
t_eq "the MCP calls reached the mock (at least discover/initialize, list, call)" "true" "$(jq 'length >= 3' <<<"$mcp")"
t_eq "...all carry the forwarder's Wrapt bearer" "true" "$(jq 'length > 0 and all(.[]; .authorization_test_token == "fictional-wrapt-agent-token")' <<<"$mcp")"
t_eq "...none was rejected" "0" "$(jq '[.[] | select(.rejected)] | length' <<<"$mcp")"
t_eq "...the tool call was wrapt_whoami" "1" "$(jq '[.[] | select(.body.method? == "tools/call" and .body.params.name == "wrapt_whoami")] | length' <<<"$mcp")"
flows="$(jq -r '[.[].flow] | unique | join(",")' <<<"$mcp")"
t_eq "Claude Code used one known MCP flow (finding: $flows)" "true" "$([[ "$flows" == "2026-07-28" || "$flows" == "2025-11-25" ]] && echo true || echo false)"
model="$(jq -s '[.[] | select(.path == "/v1/messages" and .scenario == "claude-basic")]' <<<"$reqs")"
t_eq "the model was called for each step (3 scenario requests)" "3" "$(jq 'length' <<<"$model")"
t_eq "no scenario error and nothing rejected on the model route" "0" "$(jq '[.[] | select(.scenario_error != null or .rejected)] | length' <<<"$model")"
# Claude Code strips HTML comments from memory files, so the managed CLAUDE.md is recognised by its text.
t_eq "the model request carries the managed CLAUDE.md (conventions text)" "true" "$(jq 'map(.body | tostring | contains("Wrapt thread conventions")) | all' <<<"$model")"
t_eq "the model request names the Bash tool and the Wrapt tool" "true" "$(jq 'map(.body.tools | map(.name) | (index("Bash") != null and (map(select(test("wrapt_whoami$"))) | length) > 0)) | all' <<<"$model")"
side="$(jq -s '[.[] | select(.path != "/mcp" and (.scenario == null))] | map("\(.method) \(.path) answered=\(.answered)") | join("; ")' <<<"$reqs")"
echo "  info - requests outside the scenario: $side"

# --- hooks ------------------------------------------------------------------------------------------------------------
hooks="$(docker exec "$c" cat /run/wrapt/threadd-stub/hooks.jsonl 2>/dev/null)"
for e in SessionStart UserPromptSubmit Stop; do
  t_eq "the stub recorded $e" "1" "$(jq -s --arg e "$e" '[.[] | select(.event == $e)] | length' <<<"$hooks")"
done
for ev in PreToolUse PostToolUse; do
  t_eq "the stub recorded $ev for Bash and for the Wrapt tool" "Bash wrapt_whoami" \
    "$(jq -rs --arg e "$ev" '[.[] | select(.event == $e) | .payload.tool_name | sub("^mcp__.*__"; "")] | sort | join(" ")' <<<"$hooks")"
done

# --- golden ----------------------------------------------------------------------------------------------------------------
jq -S -s -f "$TESTS_DIR/normalize/claude-stream.jq" "$out" >"$norm"
golden_check "the normalized stream equals golden/claude-basic.json" claude-basic "$norm"

# --- the OAuth token reaches no file (Claude half of u-32) --------------------------------------------------------
t_eq "no file written since the run holds the token" "" "$(docker exec "$c" sh -c "find / -xdev \\( -path /proc -o -path /sys \\) -prune -o -type f -newer /tmp/before-run -print0 | xargs -0 -r grep -lIF -e '$TOKEN' 2>/dev/null")"
t_eq "no file under /data, /etc, /root, /home, /tmp, /var, /usr/local, /opt/wrapt holds it" "" "$(docker exec "$c" sh -c "grep -rIlF -e '$TOKEN' /data /etc /root /home /tmp /var /usr/local /opt/wrapt 2>/dev/null")"
t_eq "the token is not in the dev home's Claude files either (name check)" "0" "$(docker exec "$c" sh -c "find /data -name '.credentials.json' | wc -l" | tr -d ' ')"

rm -f "$out" "$err" "$norm"
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
