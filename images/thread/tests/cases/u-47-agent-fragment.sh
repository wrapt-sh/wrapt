#!/usr/bin/env bash
# u-47-agent-fragment: the proprietary Claude Code binary and Claude Agent SDK are the optional anthropic fragment
# (layers/anthropic, OS7d-3b), and OpenCode, Bun and cargo-binstall, which contain copyleft code whose source we would
# have to pass on, are the upstream layer (layers/upstream). The base image has none of them. CI runs this case on the
# plain base (canary-base: WRAPT_THREAD_HARNESS_MANIFESTS="") and on the default image, which has the layers.
#   base image: no claude binary, no /opt/wrapt/agent-sdk, no Claude SDK in the driver tree, no Claude entry in
#     image.json, COMPONENTS.md or the notices; Codex and its SDK are present; a stand-in threadd that starts
#     the driver for `claude` gets exactly one agent_unavailable error line and a clean exit 0, without a stack trace
#     and within a bounded time; a Codex start still reaches its adapter and stops cleanly.
#   image with the fragment: the fragment's files are in place (root-owned) and the same `claude` start reaches the
#     SDK (no error), then stops cleanly.
#   without the upstream layer: none of its three programs, no entry of them, and an OpenCode start ends with
#     agent_unavailable. What the programs do when they are there is in u-20, u-30, u-49, u-55 and u-56.
# WRAPT_EXPECT_LAYERS=none (the caller says it of the base, CI does) fails on an image with any layer: the rest of the
# case follows what image.json says.
# Both halves use the stand-in threadd of tests/driver (no model call is made).
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"
# shellcheck source=../driver/lib.sh
source "$TESTS_DIR/driver/lib.sh"

has_claude=0; image_has_tool claude && has_claude=1
has_upstream=0; image_has_tool opencode && has_upstream=1
mock="$(start_mock mock47)" || { t_fail "start mock"; t_done; }
url="$(mock_url "$mock")"
driver_prepare codex 47 || { t_fail "container setup"; t_done; }
drv=/opt/wrapt/agent-driver
sdk=/opt/wrapt/agent-sdk
claude_start='{"send":{"t":"start","agent":"claude","session":"00000000-0000-4000-8000-000000000047","resume":false,"cwd":"/data/workspace","model":"claude-sonnet-5-5","permission_mode":"autonomous"}}'
codex_start='{"send":{"t":"start","agent":"codex","session":null,"resume":false,"cwd":"/data/workspace","model":"gpt-mock","permission_mode":"autonomous"}}'

# run_script <name> <json>: runs the stand-in against the real driver; sets rc, out, err (files).
run_script() {
  local script
  script="$(mktemp)"
  out="$(mktemp)"; err="$(mktemp)"
  printf '%s' "$2" >"$script"
  if driver_run "$script" "$out" "$err"; then rc=0; else rc=$?; fi
  rm -f "$script"
}

if [ "${WRAPT_EXPECT_LAYERS:-}" = none ]; then
  t_eq "the base image has no tool and no hook of a layer" "[] 0" \
    "$(docker exec "$c" jq -c '.harness_tools' /etc/wrapt/image.json) $(docker exec "$c" sh -c 'ls /etc/wrapt/image.d | grep -cE "^50-(anthropic|upstream|browsers)" || true')"
fi

# --- Codex is in the base either way ------------------------------------------------------------------------------
t_eq "codex is installed" "$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version tools.codex.version')" "$(docker exec -u dev "$c" sh -c 'codex --version | grep -oE "[0-9]+\.[0-9]+\.[0-9]+" | head -1')"
t_check "the Codex SDK is in the driver tree" docker exec "$c" test -s "$drv/node_modules/@openai/codex-sdk/package.json"
t_eq "the driver tree holds no Claude SDK" "0" "$(docker exec "$c" sh -c "ls -d $drv/node_modules/@anthropic-ai 2>/dev/null | wc -l")"
t_eq "the driver package.json and lock name no Claude SDK" "0" "$(docker exec "$c" sh -c "grep -c claude-agent-sdk $drv/package.json $drv/package-lock.json | grep -v ':0' | wc -l")"

run_script codex "$(jq -nc --argjson s "$codex_start" '{timeout_ms:60000, steps:[$s, {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:20000}]}')"
t_eq "a codex start reaches its adapter and stops cleanly (exit 0)" "0" "$rc"
[ "$rc" = 0 ] || driver_diag "$out" "$err"
t_eq "...without an error line" "0" "$(jq -sc '[.[] | select(.t=="error")] | length' "$out" 2>/dev/null)"
rm -f "$out" "$err"

if [ "$has_claude" = 0 ]; then
  # --- the base image: no Claude at all ------------------------------------------------------------------------------
  t_eq "no claude binary" "" "$(docker exec "$c" sh -c 'command -v claude || ls /usr/local/bin/claude 2>/dev/null || true')"
  t_check "no $sdk" docker exec "$c" test ! -e "$sdk"
  t_eq "image.json has no Claude Code or Claude SDK entry" "null|null" "$(docker exec "$c" jq -r '"\(.tools.claude_code)|\(.tools.claude_agent_sdk)"' /etc/wrapt/image.json)"
  t_eq "image.json lists no harness tool with an Anthropic id" "0" "$(docker exec "$c" jq '[(.harness_tools // [])[] | select(.id == "claude")] | length' /etc/wrapt/image.json)"
  t_eq "COMPONENTS.md lists neither Claude Code nor the Claude SDK" "0" "$(docker exec "$c" sh -c 'grep -ci claude /usr/share/doc/wrapt/COMPONENTS.md || true')"
  t_eq "no Claude notices directory" "0" "$(docker exec "$c" sh -c 'ls -d /usr/share/doc/wrapt/components/claude* 2>/dev/null | wc -l')"

  run_script claude "$(jq -nc --argjson s "$claude_start" '{timeout_ms:60000, allow_error_codes:["agent_unavailable"], steps:[$s, {wait:{t:"error",code:"agent_unavailable"},timeout_ms:30000}]}')"
  t_eq "a claude start ends the driver with exit 0 (a clean end, bounded in time)" "0" "$rc"
  [ "$rc" = 0 ] || driver_diag "$out" "$err"
  t_eq "exactly one error line, agent_unavailable" "agent_unavailable:1" "$(jq -rs '[.[] | select(.t=="error")] | "\(.[0].code):\(length)"' "$out" 2>/dev/null)"
  t_eq "...whose message names the agent and the missing fragment" "true" "$(jq -rs '[.[] | select(.t=="error")][0].message | (test("claude") and test("fragment"))' "$out" 2>/dev/null)"
  t_eq "...and carries no path or stack" "false" "$(jq -rs '[.[] | select(.t=="error")][0].message | test("/opt/|node_modules| at |\\.ts:")' "$out" 2>/dev/null)"
  t_eq "the driver wrote no stack trace to stderr" "0" "$(grep -cE '^[[:space:]]+at |node:internal|Error \[ERR_|ERR_MODULE_NOT_FOUND' "$err" || true)"
  t_eq "no other line after the error (no session, no state)" "0" "$(jq -sc '[.[] | select(.t=="session" or .t=="state")] | length' "$out" 2>/dev/null)"
  rm -f "$out" "$err"
else
  # --- an image with the fragment ---------------------------------------------------------------------------------
  cc="$(layer_pin anthropic claude)"
  t_eq "claude $cc is installed" "$cc" "$(docker exec -u dev "$c" sh -c 'claude --version | grep -oE "^[0-9]+\.[0-9]+\.[0-9]+"')"
  for f in package.json package-lock.json node_modules/@anthropic-ai/claude-agent-sdk/package.json; do
    t_check "$sdk/$f exists" docker exec "$c" test -s "$sdk/$f"
  done
  t_eq "$sdk is root-owned and not writable by dev" "root:root" "$(docker exec "$c" stat -c '%U:%G' "$sdk" "$sdk/node_modules" | sort -u | paste -sd, -)"
  t_fails "dev cannot write into $sdk" docker exec -u dev "$c" sh -c "touch $sdk/.w"
  t_eq "image.json records both Claude entries" "true" "$(docker exec "$c" jq '(.tools.claude_code != null) and (.tools.claude_agent_sdk != null)' /etc/wrapt/image.json)"
  t_eq "COMPONENTS.md lists Claude Code and the Claude SDK" "2" "$(docker exec "$c" sh -c 'grep -cE "^## (Claude Code|@anthropic-ai/claude-agent-sdk)" /usr/share/doc/wrapt/COMPONENTS.md')"

  run_script claude "$(jq -nc --argjson s "$claude_start" '{timeout_ms:60000, steps:[$s, {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:20000}]}')"
  t_eq "a claude start reaches the SDK and stops cleanly (exit 0)" "0" "$rc"
  [ "$rc" = 0 ] || driver_diag "$out" "$err"
  t_eq "...without an error line (no agent_unavailable)" "0" "$(jq -sc '[.[] | select(.t=="error")] | length' "$out" 2>/dev/null)"
  rm -f "$out" "$err"
fi

if [ "$has_upstream" = 0 ]; then
  t_eq "no opencode, bun, bunx or cargo-binstall" "" \
    "$(docker exec "$c" sh -c 'for p in opencode bun bunx cargo-binstall; do command -v $p; done; find / -xdev \( -name opencode -o -name bun -o -name bunx -o -name cargo-binstall \) \( -type f -o -type l \) 2>/dev/null')"
  t_check "mise is not told to install bun" docker exec "$c" sh -c '! grep -q bun /etc/mise/config.toml'
  t_eq "image.json has no entry of the three" "null|null|null" "$(docker exec "$c" jq -r '.tools | "\(.opencode)|\(.bun)|\(.cargo_binstall)"' /etc/wrapt/image.json)"
  t_eq "COMPONENTS.md lists none of the three" "0" "$(docker exec "$c" sh -c 'grep -cE "^- Id: (opencode|bun|cargo-binstall)$" /usr/share/doc/wrapt/COMPONENTS.md || true')"

  run_script opencode "$(jq -nc '{timeout_ms:60000, allow_error_codes:["agent_unavailable"], steps:[
    {send:{t:"start",agent:"opencode",session:null,resume:false,cwd:"/data/workspace",model:"anthropic/claude-sonnet-5-5",permission_mode:"autonomous"}},
    {wait:{t:"error",code:"agent_unavailable"},timeout_ms:30000}]}')"
  t_eq "an OpenCode start ends the driver with exit 0" "0" "$rc"
  [ "$rc" = 0 ] || driver_diag "$out" "$err"
  t_eq "...and exactly one error line, agent_unavailable" "agent_unavailable:1" "$(jq -rs '[.[] | select(.t=="error")] | "\(.[0].code):\(length)"' "$out" 2>/dev/null)"
  rm -f "$out" "$err"
fi

docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
