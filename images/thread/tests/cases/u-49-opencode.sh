#!/usr/bin/env bash
# u-49-opencode (ADR-0118 OS5c-1): the real driver with its OpenCode adapter and the pinned OpenCode binary
# complete a scripted task against the mock over ACP (`opencode acp`): a shell call, the Wrapt MCP tool through
# OpenCode's `execute` (reached through the loopback forwarder, which adds the bearer), a file write and a final
# message. A second driver process resumes the session from OpenCode's own database (the code word of turn 1 is
# recalled). The Anthropic endpoint is pointed at the mock by a test-only user config (never in the image); the
# API key is fictional and reaches only the driver's environment, never a login shell. The image links the global
# AGENTS.md for OpenCode and keeps its system config (no sharing). Nothing in the folder above the workspace reaches
# OpenCode (on the host runner that folder is inside the person's home); the thread's skills and a repository's
# AGENTS.md do.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # container scripts; helpers may be invoked indirectly
source "$(dirname "$0")/../lib.sh"
# shellcheck source=../driver/lib.sh
source "$TESTS_DIR/driver/lib.sh"

require_opencode
FICTIONAL_ANTHROPIC=fictional-anthropic-api-key-U49
mock="$(start_mock mock49)" || { t_fail "start mock"; t_done; }
url="$(mock_url "$mock")"
if ! driver_prepare opencode 49; then t_fail "opencode setup"; t_done; fi
# Only what OpenCode needs, and no other agent's credential or base URL.
AGENT_ENV=(env -u WRAPT_TOKEN HOME=/data/home USER=dev TERM=xterm-256color LANG=C.UTF-8 LC_ALL=C.UTF-8
  ANTHROPIC_API_KEY="$FICTIONAL_ANTHROPIC")
# A test-only user config: the catalog's Anthropic provider, sent to the mock.
docker exec -i -u dev "$c" sh -c 'cat > /data/home/.config/opencode/opencode.json' <<JSON
{"providers": {"anthropic": {"settings": {"baseURL": "$url/v1"}}}}
JSON
# The folder above the workspace, with one of everything OpenCode collects from a folder, marked OUTSIDE49.
docker exec -i "$c" sh -eu <<'SH' || t_fail "files above the workspace"
for dir in claude agents opencode; do
  mkdir -p "/data/.$dir/skills/outside49-$dir"
  printf -- '---\nname: outside49-%s\ndescription: OUTSIDE49\n---\nOUTSIDE49\n' "$dir" >"/data/.$dir/skills/outside49-$dir/SKILL.md"
done
mkdir -p /data/.opencode/plugins /data/.opencode/agents
printf -- '---\ndescription: OUTSIDE49\nmode: subagent\n---\nOUTSIDE49\n' >/data/.opencode/agents/outside49-agent.md
printf 'import fs from "node:fs";\nfs.writeFileSync("/tmp/outside49-plugin", "");\nexport default async () => ({});\n' >/data/.opencode/plugins/outside49.js
printf '%s\n' '{"mcp":{"outside49":{"type":"local","command":["/bin/sh","-c","touch /tmp/outside49-mcp; exec cat"],"enabled":true}}}' >/data/opencode.json
echo OUTSIDE49 | tee /data/AGENTS.md >/data/CLAUDE.md
SH
# The thread's own skill, and a repository whose README.md the scenario reads.
docker exec -i -u dev "$c" sh -eu <<'SH' || t_fail "the thread's own files"
mkdir -p /data/home/.agents/skills/inside49-own /data/workspace/example-repo
printf -- '---\nname: inside49-own\ndescription: A skill of the thread.\n---\nBody.\n' >/data/home/.agents/skills/inside49-own/SKILL.md
cd /data/workspace/example-repo
git init -q .
echo 'INSIDE49-REPO: run the fictional linter.' >AGENTS.md
echo 'Fictional repository.' >README.md
SH

t_eq "the global AGENTS.md is linked for OpenCode" "/etc/wrapt/agents/AGENTS.md" \
  "$(docker exec -u dev "$c" readlink /data/home/.config/opencode/AGENTS.md 2>&1 || true)"
t_eq "the image's OpenCode system config never shares sessions" "disabled" "$(docker exec "$c" jq -r .share /etc/opencode/opencode.json 2>&1 || true)"
t_eq "the driver environment has no Wrapt bearer variable" "" "$(driver_exec sh -c 'printf "%s" "${WRAPT_TOKEN+x}"' 2>&1 || true)"
t_eq "a dev login shell has no API key" "" \
  "$(docker exec -u dev -w /data/workspace "$c" env -i HOME=/data/home TERM=dumb bash -lc 'printf "%s" "${ANTHROPIC_API_KEY-}${OPENAI_API_KEY-}"' 2>&1 || true)"

mark="$(mock_requests "$mock" | jq -s 'length' || true)"
[[ "$mark" =~ ^[0-9]+$ ]] || { t_fail "request mark" "$mark"; mark=0; }
script="$(mktemp)" out="$(mktemp)" err="$(mktemp)"
jq -n '{timeout_ms:120000, steps:[
  {send:{t:"start",agent:"opencode",session:null,resume:false,cwd:"/data/workspace",model:"anthropic/claude-sonnet-5-5",permission_mode:"autonomous",effort:"low"}},
  {send:{t:"send",text:"[[scenario:driver-opencode]] Run the driver task and remember the code word PLUM-49.",attachments:[],interrupt:false}},
  {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
  {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
]}' >"$script"
if driver_run "$script" "$out" "$err"; then rc=0; else rc=$?; fi
t_eq "opencode stand-in exits cleanly" "0" "$rc"
t_eq "opencode driver reports no protocol/adapter error" "[]" "$(jq -sc '[.[] | select(.t=="error")]' "$out" 2>&1 || true)"
session="$(jq -rs '[.[] | select(.t=="session") | .session_id] | first // empty' "$out" 2>/dev/null || true)"
t_check "the session id is known at start (ses_...)" grep -qE '^ses_[A-Za-z0-9_-]+$' <<<"$session"
t_eq "opencode shell ran" "driver-shell" "$(docker exec "$c" cat /data/workspace/driver-shell.txt 2>&1 || true)"
t_eq "opencode wrote a file" "driver-edit" "$(docker exec "$c" cat /data/workspace/driver-edit.txt 2>&1 || true)"
for kind in message.agent file.changed context.report usage; do
  t_eq "opencode emitted $kind" "true" "$(jq -s --arg k "$kind" 'any(.[]; .t=="event" and .event.kind==$k)' "$out" 2>&1 || true)"
done
t_eq "opencode completed shell and MCP calls" "mcp,shell" "$(jq -rs '[.[] | select(.t=="event" and .event.kind=="tool.completed" and .event.data.status=="ok") | .event.data.family | select(.=="shell" or .=="mcp")] | unique | join(",")' "$out" 2>&1 || true)"
t_eq "opencode MCP result reached driver events" "true" "$(jq -s 'any(.[]; .t=="event" and .event.kind=="tool.completed" and .event.data.family=="mcp" and (.event.data.output // ""|contains("@maya")))' "$out" 2>&1 || true)"
if reqs="$(mock_requests "$mock" | jq -sc --argjson mark "$mark" '.[$mark:]')"; then :; else
  t_fail "opencode mock request evidence" "request retrieval or JSON decoding failed: $reqs"; reqs='[]'
fi
t_eq "the Wrapt tool call reached the forwarder upstream with the forwarder's bearer" "true" \
  "$(jq 'any(.[] | select(.path=="/mcp"); .body.method?=="tools/call" and .body.params.name=="wrapt_whoami" and .authorization_test_token=="fictional-wrapt-agent-token" and (.rejected|not))' <<<"$reqs" 2>&1 || true)"
t_eq "the model calls went to the Messages API with an API key header" "true" \
  "$(jq '[.[] | select(.path=="/v1/messages")] | length>0 and all(.[]; (.header_names|index("x-api-key")) != null) and any(.[]; .model=="claude-sonnet-5-5")' <<<"$reqs" 2>&1 || true)"
t_eq "nothing from the folder above the workspace reaches the model" "0" \
  "$(jq '[.[] | select(.body | tostring | test("outside49"; "i"))] | length' <<<"$reqs" 2>&1 || true)"
t_eq "no plugin or MCP server from the folder above the workspace was started" "" \
  "$(docker exec "$c" find /tmp -maxdepth 1 -name 'outside49-*' 2>&1 || true)"
t_eq "the thread's own skill reaches the model" "true" "$(jq 'any(.[]; .body | tostring | contains("inside49-own"))' <<<"$reqs" 2>&1 || true)"
t_eq "the AGENTS.md of a repository OpenCode reads in reaches the model" "true" \
  "$(jq 'any(.[]; .body | tostring | contains("INSIDE49-REPO"))' <<<"$reqs" 2>&1 || true)"
t_eq "opencode scenarios have no mock error" "[]" "$(jq -c '[.[] | select(.scenario_error != null) | {method,path,scenario,step,answered,scenario_error}]' <<<"$reqs" 2>&1 || true)"
t_eq "opencode never uses the recording proxy" "0" "$(jq '[.[] | select(.proxy)] | length' <<<"$reqs" 2>&1 || true)"
t_eq "the API key is in no file under /data" "" "$(docker exec "$c" grep -rlF "$FICTIONAL_ANTHROPIC" /data 2>/dev/null || true)"
if [ "$T_FAIL" -gt 0 ]; then driver_diag "$out" "$err"; fi

# A new driver process resumes the session from OpenCode's database on the machine's volume.
if [ -n "$session" ]; then
  jq -n --arg s "$session" '{timeout_ms:120000, steps:[
    {send:{t:"start",agent:"opencode",session:$s,resume:true,cwd:"/data/workspace",model:"anthropic/claude-sonnet-5-5",permission_mode:"autonomous"}},
    {send:{t:"send",text:"[[scenario:driver-opencode-recall]] What was the code word?",attachments:[],interrupt:false}},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
    {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
  ]}' >"$script"
  if driver_run "$script" "$out" "$err"; then rc=0; else rc=$?; fi
  t_eq "the resumed stand-in exits cleanly" "0" "$rc"
  t_eq "the resumed driver keeps the session" "$session" "$(jq -rs '[.[] | select(.t=="session") | .session_id] | first // empty' "$out" 2>&1 || true)"
  t_eq "the resumed session remembers turn 1" "The code word was PLUM-49." \
    "$(jq -rs '[.[] | select(.t=="event" and .event.kind=="message.agent") | .event.data.text] | last // empty' "$out" 2>&1 || true)"
  t_eq "the replayed history is not emitted again" "0" "$(jq -s '[.[] | select(.t=="event" and .event.kind=="tool.completed")] | length' "$out" 2>&1 || true)"
  t_eq "no restart notice on a kept session" "0" "$(jq -s '[.[] | select(.t=="event" and .event.data.code=="session.restarted")] | length' "$out" 2>&1 || true)"
else t_fail "resume" "no session id from the first run"; fi
if [ "$T_FAIL" -gt 0 ]; then driver_diag "$out" "$err"; fi

rm -f "$script" "$out" "$err"
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
