#!/usr/bin/env bash
# u-41-codex: Codex 0.163.0 completes a scripted task against the mock (plan G4, D12, D13, D18): a
# shell call, a Wrapt MCP call, a final message, with the image's system config, skills and global
# AGENTS.md. The mock model provider is selected by -c flags on the command line (never in the image);
# the key is fictional. A fictional seat login on tmpfs stays behind its symlink and is found nowhere
# under /data.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in a message
source "$(dirname "$0")/../lib.sh"

mock="$(start_mock mock41)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
c="$(u_start codex --network "$NET" --tmpfs /run/wrapt/codex-auth:rw,uid=1000,gid=1000,mode=0700)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
doc="$(jq -nc --arg u "$url" '{version: 1, endpoints: {wrapt_url: $u, wrapt_mcp_url: ($u + "/mcp")}}')"
t_check "apply an environment that points the Wrapt MCP URL at the mock" bash -c "printf '%s' '$doc' | docker exec -i '$c' /usr/local/sbin/wrapt-apply-environment"
t_check "start threadd's stand-in loopback MCP forwarder" start_mcp_forwarder "$c"
t_eq "the rendered system config has the loopback Wrapt MCP URL" 'url = "http://127.0.0.1:874/mcp"' "$(docker exec "$c" grep -F 'url = ' /etc/codex/config.toml)"
t_eq "...and no model provider" "0" "$(docker exec "$c" sh -c 'grep -c "^model_provider" /etc/codex/config.toml || true')"

# The fictional seat login, on tmpfs as threadd delivers it.
secret="$(jq -r .OPENAI_API_KEY "$TESTS_DIR/fixtures/seat/auth.json")"
docker exec -i -u dev "$c" sh -c 'umask 077; cat > /run/wrapt/codex-auth/auth.json' <"$TESTS_DIR/fixtures/seat/auth.json"
docker exec "$c" touch /tmp/before-run
docker exec "$c" rm -f /run/wrapt/threadd-stub/hooks.jsonl

out="$(mktemp)" err="$(mktemp)" norm="$(mktemp)"
provider="model_providers.mock={name=\"mock\",base_url=\"$url/v1\",wire_api=\"responses\",env_key=\"MOCK_LLM_KEY\"}"
docker exec -u dev -w /data/workspace -e HOME=/data/home -e MOCK_LLM_KEY=fictional-mock-key-AG1-TEST \
  "$c" \
  bash -c 'set -a; . /etc/wrapt/agent.env; set +a; exec codex exec --json --skip-git-repo-check -c model_provider=mock -c "$1" -c model=gpt-mock "$2" </dev/null' _ \
  "$provider" '[[scenario:codex-basic]] Write the proof file, ask Wrapt who you are, and report.' >"$out" 2>"$err"
rc=$?
t_eq "codex exec exits 0" "0" "$rc"
[ "$rc" = 0 ] || { echo "stderr:"; head -40 "$err"; echo "stdout tail:"; tail -8 "$out" | cut -c1-600; }
t_eq "the file the shell call wrote exists, written by dev" "wrapt-g4-codex|dev" \
  "$(docker exec "$c" sh -c 'cat /data/workspace/codex-basic.txt; stat -c "%U" /data/workspace/codex-basic.txt' | paste -sd'|' -)"

# --- the stream ----------------------------------------------------------------------------------------------
t_eq "the stream is JSON lines starting with thread.started and ending with turn.completed" "thread.started turn.completed" \
  "$(jq -rs '"\(first.type) \(last.type)"' "$out")"
t_eq "a command_execution item completed with exit 0" "0" "$(jq -s '[.[] | select(.type == "item.completed" and .item.type == "command_execution")][0].item.exit_code' "$out")"
t_eq "the Wrapt MCP call completed" "wrapt wrapt_whoami completed" \
  "$(jq -rs '[.[] | select(.type == "item.completed" and .item.type == "mcp_tool_call")][0].item | "\(.server) \(.tool) \(.status)"' "$out")"
t_eq "the Wrapt result is in the stream" "1" "$(jq -s '[.[] | select(.item.type? == "mcp_tool_call" and .type == "item.completed") | select((.item.result | tostring) | test("@maya"))] | length' "$out")"
t_eq "the last message is the scenario's final answer" "true" "$(jq -s '[.[] | select(.item.type? == "agent_message")] | last.item.text | startswith("codex-basic finished")' "$out")"
# The model name is not in Codex's catalog (the known models take their tools in a code-mode form, not as
# plain function tools), so Codex warns once with an error item; any other error item is a failure.
t_eq "no error item but the unknown-model notice" "0" "$(jq -s '[.[] | select(.item.type? == "error" and (.item.message | startswith("Model metadata for `gpt-mock` not found") | not))] | length' "$out")"

# --- the mock's record ---------------------------------------------------------------------------------------------
reqs="$(mock_requests "$mock")"
mcp="$(jq -s '[.[] | select(.path == "/mcp")]' <<<"$reqs")"
t_eq "the MCP calls reached the mock (at least initialize, list, call)" "true" "$(jq 'length >= 3' <<<"$mcp")"
t_eq "...all carried the fictional Wrapt bearer" "true" "$(jq 'length > 0 and all(.[]; .authorization_test_token == "fictional-wrapt-agent-token")' <<<"$mcp")"
t_eq "...none was rejected" "0" "$(jq '[.[] | select(.rejected)] | length' <<<"$mcp")"
t_eq "...the tool call was wrapt_whoami" "1" "$(jq '[.[] | select(.body.method? == "tools/call" and .body.params.name == "wrapt_whoami")] | length' <<<"$mcp")"
flows="$(jq -r '[.[].flow] | unique | join(",")' <<<"$mcp")"
t_eq "Codex used one known MCP flow (finding: $flows)" "true" "$([[ "$flows" == "2026-07-28" || "$flows" == "2025-11-25" ]] && echo true || echo false)"
model="$(jq -s '[.[] | select(.path == "/v1/responses" and .scenario == "codex-basic")]' <<<"$reqs")"
t_eq "the model was called for each step (3 scenario requests)" "3" "$(jq 'length' <<<"$model")"
t_eq "no scenario error and nothing rejected on the model route" "0" "$(jq '[.[] | select(.scenario_error != null or .rejected)] | length' <<<"$model")"
first="$(jq '.[0].body | tostring' <<<"$model")"
t_eq "the first request lists the Wrapt skills" "2" "$(for s in wrapt-context wrapt-writes; do grep -c -F "$s" <<<"$first" >/dev/null && echo "$s"; done | wc -l | tr -d ' ')"
t_eq "the first request carries the global AGENTS.md marker" "true" "$(jq '.[0].body | tostring | contains("wrapt-conventions v1")' <<<"$model")"
t_eq "the first request offers the Wrapt tool" "true" "$(jq '.[0].body.tools | tostring | contains("wrapt_whoami")' <<<"$model")"
side="$(jq -s '[.[] | select(.path != "/mcp" and (.scenario == null))] | map("\(.method) \(.path) answered=\(.answered)") | join("; ")' <<<"$reqs")"
echo "  info - requests outside the scenario: $side"

# --- notify ----------------------------------------------------------------------------------------------------------
notified="$(docker exec "$c" cat /run/wrapt/threadd-stub/hooks.jsonl 2>/dev/null | jq -s '[.[] | select(.event == "codex-notify")] | length')"
if [ "${notified:-0}" -ge 1 ]; then
  echo "  info - codex exec invoked notify ($notified time(s)); payload type: $(docker exec "$c" cat /run/wrapt/threadd-stub/hooks.jsonl | jq -rs '[.[] | select(.event == "codex-notify") | .payload.type] | join(",")')"
else
  echo "  info - codex exec did not invoke notify: notify is console-only in this release"
fi

# --- golden ----------------------------------------------------------------------------------------------------------------
jq -S -s -f "$TESTS_DIR/normalize/codex-exec.jq" "$out" >"$norm"
golden_check "the normalized stream equals golden/codex-basic.json" codex-basic "$norm"

# --- the seat login --------------------------------------------------------------------------------------------------
t_eq "~/.codex/auth.json is still the symlink into tmpfs" "/run/wrapt/codex-auth/auth.json" "$(docker exec "$c" readlink /data/home/.codex/auth.json)"
t_eq "no regular auth.json under /data" "0" "$(docker exec "$c" find /data -name auth.json -type f | wc -l | tr -d ' ')"
t_eq "no file written since the run holds the seat credential" "" "$(docker exec "$c" sh -c "find / -xdev \\( -path /proc -o -path /sys \\) -prune -o -type f -newer /tmp/before-run -print0 | xargs -0 -r grep -lIF -e '$secret' 2>/dev/null")"
t_eq "no file under /data, /etc, /root, /home, /tmp, /var holds it" "" "$(docker exec "$c" sh -c "grep -rIlF -e '$secret' /data /etc /root /home /tmp /var 2>/dev/null")"

rm -f "$out" "$err" "$norm"
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
