#!/usr/bin/env bash
# u-43: the real driver + pinned SDKs, loopback MCP credentials, normalized events and real tools.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # container scripts; helpers may be invoked indirectly
source "$(dirname "$0")/../lib.sh"
# shellcheck source=../driver/lib.sh
source "$TESTS_DIR/driver/lib.sh"

# No model call: diagnose plugin registration and loopback HTTP forwarding with the driver's exact environment.
claude_preflight() {
  local mark listing name result='' rc
  mark="$(mock_requests "$mock" | jq -s 'length' || true)"
  [[ "$mark" =~ ^[0-9]+$ ]] || mark=0
  if listing="$(driver_exec timeout 60 claude mcp list 2>&1)"; then rc=0; else rc=$?; fi
  printf '\n--- claude mcp list (exit %s) ---\n%s\n' "$rc" "$listing"
  t_eq "Claude MCP list preflight exits 0" "0" "$rc"
  name="$(sed -nE 's/^[[:space:]]*([^[:space:]]*[Ww]rapt[^[:space:]]*):[[:space:]].*/\1/p' <<<"$listing" | sed -n '1p' || true)"
  if [ -n "$name" ]; then
    if result="$(driver_exec timeout 60 claude mcp get "$name" 2>&1)"; then rc=0; else rc=$?; fi
    printf '\n--- claude mcp get %s (exit %s) ---\n%s\n' "$name" "$rc" "$result"
    t_eq "Claude MCP get preflight exits 0" "0" "$rc"
  else
    t_fail "Claude MCP list identifies the Wrapt server" "$listing"
  fi
  t_check "Claude MCP get shows the fixed loopback URL" grep -qF 'http://127.0.0.1:874/mcp' <<<"${result:-}"
  t_eq "Claude MCP get shows no headers or helper" "" "$(grep -iE 'headers?[: ]|headersHelper|bearer' <<<"${result:-}" || true)"
  t_eq "installed Claude MCP config has no auth settings" \
    '{"wrapt":{"type":"http","url":"http://127.0.0.1:874/mcp"}}' \
    "$(docker exec "$c" jq -cS . /opt/wrapt/plugins/wrapt/.mcp.json 2>&1 || true)"
  printf '\n--- Claude preflight MCP records since mark %s ---\n' "$mark"
  if ! mock_requests "$mock" | jq -cs --argjson mark "$mark" '.[$mark:][] | select(.path=="/mcp") | {method,path,authorization_present,authorization_test_token}'; then
    t_fail "read Claude preflight MCP evidence" "mock request retrieval or JSON decoding failed"
  fi
}

# A separate session preserves the existing event goldens. One driver process performs both MCP
# turns; only the stand-in's private control channel rotates the bearer after turn.completed.
rotation_proof() {
  local agent="$1" initial_mark="$2" script out err rc boundary reqs before after baseline="$T_FAIL" block
  local audit audit_rc run_pid driver_pid='' deadline
  script="$(mktemp)" out="$(mktemp)" err="$(mktemp)" audit="$(mktemp)"
  if [ "$agent" = codex ]; then
    block="$(docker exec "$c" awk '/^\[mcp_servers.wrapt\]/{p=1;next} /^\[/{p=0} p' /etc/codex/config.toml 2>&1 || true)"
    t_check "Codex Wrapt block uses the loopback URL" grep -qxF 'url = "http://127.0.0.1:874/mcp"' <<<"$block"
    t_eq "Codex Wrapt block has no bearer or header setting" "" "$(grep -iE 'bearer|http_headers|WRAPT_TOKEN' <<<"$block" || true)"
  fi
  jq -n --arg a "$agent" --arg url "$url" '{timeout_ms:60000, assert_no_wrapt_bearer:true, steps:[
    {send:{t:"start",agent:$a,session:(if $a=="claude" then "00000000-0000-4000-8000-000000000143" else null end),resume:false,cwd:"/data/workspace",model:(if $a=="claude" then "claude-sonnet-5-5" else "gpt-mock" end),permission_mode:"autonomous"}},
    {send:{t:"send",text:("[[scenario:rotate-"+$a+"]] Call Wrapt identity for turn 1."),attachments:[],interrupt:false}},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
    {rotate_token:"fictional-wrapt-agent-token-b",records_url:($url+"/_requests")},
    {send:{t:"send",text:("[[scenario:rotate-"+$a+"]] Call Wrapt identity for turn 2."),attachments:[],interrupt:false}},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
    {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
  ]}' >"$script"
  driver_run "$script" "$out" "$err" &
  run_pid=$!
  deadline=$((SECONDS + 10))
  while [ "$SECONDS" -lt "$deadline" ]; do
    driver_pid="$(jq -rs '[.[] | select(.t=="test.driver_started") | .driver_pid][0] // empty' "$out" 2>/dev/null || true)"
    if [[ "$driver_pid" =~ ^[0-9]+$ ]]; then break; fi
    if ! kill -0 "$run_pid" 2>/dev/null; then break; fi
    sleep 0.05
  done
  audit_rc=1
  if [[ "$driver_pid" =~ ^[0-9]+$ ]]; then
    # driver_run continues independently even if the root audit cannot read a native process.
    # --privileged: reading another user's /proc/<pid>/environ needs CAP_SYS_PTRACE, which Docker
    # does not grant even to root (CI run 4: EACCES for every process).
    if docker exec --privileged -u root "$c" node /tmp/driver/agent-environment-audit.mjs "$driver_pid" "$agent" >"$audit" 2>&1; then audit_rc=0; else audit_rc=$?; fi
  else printf 'no live driver PID marker for the root environment audit\n' >"$audit"; fi
  if wait "$run_pid"; then rc=0; else rc=$?; fi
  t_eq "$agent rotation uses one clean driver process" "0" "$rc"
  t_eq "$agent rotation completes two turns" "2" "$(jq -s '[.[] | select(.t=="event" and .event.kind=="turn.completed" and .event.data.status=="done")] | length' "$out" 2>&1 || true)"
  t_eq "$agent rotation keeps one session" "1" "$(jq -s '[.[] | select(.t=="session") | .session_id] | unique | length' "$out" 2>&1 || true)"
  t_eq "$agent Wrapt result reached both rotation turns" "2" "$(jq -s '[.[] | select(.t=="event" and .event.kind=="tool.completed" and .event.data.family=="mcp" and .event.data.status=="ok" and ((.event.data.output // "")|contains("@maya")))] | length' "$out" 2>&1 || true)"
  if jq -se 'any(.[]; .t=="test.agent_environment" and .processes==0 and (.errors|length)>0 and all(.errors[]; .code=="EACCES"))' "$audit" >/dev/null 2>&1; then
    # The rotation above already proves the bearer comes from the forwarder (the agents could not
    # know token B); this audit is the second, environment-level proof where the runner allows it.
    printf '  info - %s\n' "$agent subprocess environment audit unavailable: no ptrace capability on this runner (EACCES for every process)"
  else
    t_eq "$agent driver and SDK subprocess environments contain no Wrapt bearer" "true" \
      "$(jq -s 'any(.[]; .t=="test.agent_environment" and .ok and .processes>=2 and .sdk_processes>=1 and .wrapt_bearer_present==false)' "$audit" 2>&1 || true)"
    t_eq "$agent root environment audit exits cleanly" "0" "$audit_rc"
  fi
  boundary="$(jq -rs '[.[] | select(.t=="test.token_rotated")] | if length==1 then .[0].requests else empty end' "$out" 2>/dev/null || true)"
  if [[ ! "$boundary" =~ ^[0-9]+$ ]]; then t_fail "$agent recorded rotation boundary" "$boundary"; boundary=0; fi
  reqs="$(mock_requests "$mock" | jq -s '.' || true)"
  before="$(jq -c --argjson start "$initial_mark" --argjson end "$boundary" '[.[$start:$end][] | select(.path=="/mcp")]' <<<"$reqs" 2>&1 || true)"
  after="$(jq -c --argjson start "$boundary" '[.[$start:][] | select(.path=="/mcp")]' <<<"$reqs" 2>&1 || true)"
  t_eq "$agent every MCP request before rotation carries token A" "true" \
    "$(jq 'length>0 and all(.[]; .authorization_present and .authorization_test_token=="fictional-wrapt-agent-token" and (.rejected|not)) and any(.[]; .body.method?=="tools/call")' <<<"$before" 2>&1 || true)"
  t_eq "$agent every MCP request after rotation carries token B" "true" \
    "$(jq 'length>0 and all(.[]; .authorization_present and .authorization_test_token=="fictional-wrapt-agent-token-b" and (.rejected|not)) and any(.[]; .body.method?=="tools/call")' <<<"$after" 2>&1 || true)"
  if [ "$T_FAIL" -gt "$baseline" ]; then
    printf '\n--- root agent environment audit (no values) ---\n'; cat "$audit" || true
    driver_diag "$out" "$err"
  fi
  rm -f "$script" "$out" "$err" "$audit"
}

mock="$(start_mock mock43)" || { t_fail "start mock"; t_done; }
url="$(mock_url "$mock")"
agents=(codex); image_has_tool claude && agents=(claude codex)
for agent in "${agents[@]}"; do
  baseline=$T_FAIL
  if ! driver_prepare "$agent" 43; then t_fail "$agent setup"; continue; fi
  agent_mark="$(mock_requests "$mock" | jq -s 'length' || true)"
  if [[ ! "$agent_mark" =~ ^[0-9]+$ ]]; then t_fail "$agent initial request mark" "$agent_mark"; agent_mark=0; fi
  t_eq "$agent environment contains no Wrapt bearer variable" "" "$(driver_exec sh -c 'printf "%s" "${WRAPT_TOKEN+x}"' 2>&1 || true)"
  t_eq "$agent gets both Acme upstream URL names and credential at runtime" "$url|$url|fictional-acme-token" \
    "$(driver_exec sh -c 'printf "%s|%s|%s\n" "$ACME_API_URL" "$ACME_BASE_URL" "$ACME_API_TOKEN"' 2>&1 || true)"
  if [ "$agent" = claude ]; then
    # 2.1.304 hides TodoWrite by default (u-40 golden). Exercise the G1 TodoWrite mapper explicitly;
    # ToolSearch below loads its deferred schema, without changing the image's managed settings.
    AGENT_ENV+=(CLAUDE_CODE_ENABLE_TASKS=false CLAUDE_CODE_ENABLE_TODO_TOOLS=true)
    claude_preflight
  fi
  t_eq "$agent process has no proxy variables" "" "$(driver_exec sh -c 'env | grep -iE "^[A-Za-z_]*_proxy=" || true' 2>&1 || true)"
  mark="$(mock_requests "$mock" | jq -s 'length' || true)"
  if [[ ! "$mark" =~ ^[0-9]+$ ]]; then t_fail "$agent request mark" "$mark"; mark=0; fi
  script="$(mktemp)" out="$(mktemp)" err="$(mktemp)" norm="$(mktemp)"
  jq -n --arg a "$agent" --arg url "$url" '{timeout_ms:60000, steps:([
    {send:{t:"start",agent:$a,session:(if $a=="claude" then "00000000-0000-4000-8000-000000000043" else null end),resume:false,cwd:"/data/workspace",model:(if $a=="claude" then "claude-sonnet-5-5" else "gpt-mock" end),permission_mode:"autonomous"}},
    {send:{t:"send",text:("[[scenario:driver-"+$a+"]] Run the driver task."),attachments:[],interrupt:false}},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}}
  ] + (if $a=="claude" then [
    {send:{t:"set_permission_mode",mode:"ask"}},
    {send:{t:"send",text:"[[scenario:driver-claude-approval]] Run the approval task.",attachments:[],interrupt:false}},
    {approve:"allow_once"}, {approve:"deny"},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}}
  ] else [] end) + [
    {send:{t:"send",text:("[[scenario:driver-"+$a+"-interrupt]] Wait for interruption."),attachments:[],interrupt:false}},
    {wait_request:{url:($url+"/_requests"),match:{scenario:("driver-"+$a+"-interrupt")}}},
    {send:{t:"interrupt"}},
    {wait:{kind:"turn.completed",data:{status:"interrupted"}}}, {wait:{t:"state",busy:false}},
    {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
  ])}' >"$script"
  if driver_run "$script" "$out" "$err"; then rc=0; else rc=$?; fi
  t_eq "$agent stand-in exits cleanly" "0" "$rc"
  t_eq "$agent driver reports no protocol/adapter error" "[]" "$(jq -sc '[.[] | select(.t=="error")]' "$out" 2>&1 || true)"
  t_eq "$agent task edited a file" "driver-edit" "$(docker exec "$c" cat /data/workspace/driver-edit.txt 2>&1 || true)"
  t_eq "$agent shell ran" "driver-shell" "$(docker exec "$c" cat /data/workspace/driver-shell.txt 2>&1 || true)"
  for kind in message.agent file.changed plan.updated; do
    t_eq "$agent emitted $kind" "true" "$(jq -s --arg k "$kind" 'any(.[]; .t=="event" and .event.kind==$k)' "$out" 2>&1 || true)"
  done
  t_eq "$agent completed shell and MCP calls" "mcp,shell" "$(jq -rs '[.[] | select(.t=="event" and .event.kind=="tool.completed" and .event.data.status=="ok") | .event.data.family | select(.=="shell" or .=="mcp")] | unique | join(",")' "$out" 2>&1 || true)"
  if [ "$agent" = claude ]; then
    t_eq "Claude approval decisions" "allow_once,deny" "$(jq -rs '[.[] | select(.t=="event" and .event.kind=="approval.resolved") | .event.data.decision] | join(",")' "$out" 2>&1 || true)"
    t_eq "approved Bash call ran" "allowed" "$(docker exec "$c" cat /data/workspace/driver-allowed.txt 2>&1 || true)"
    t_check "denied Bash call never ran" docker exec "$c" test ! -e /data/workspace/driver-denied.txt
  fi
  if reqs="$(mock_requests "$mock" | jq -sc --argjson mark "$mark" '.[$mark:]')"; then :; else
    t_fail "$agent mock request evidence" "request retrieval or JSON decoding failed: $reqs"
    reqs='[]'
  fi
  t_eq "$agent Wrapt tool call reached the forwarder upstream" "true" "$(jq 'any(.[] | select(.path=="/mcp"); .body.method?=="tools/call" and .body.params.name=="wrapt_whoami" and (.rejected|not))' <<<"$reqs" 2>&1 || true)"
  t_eq "$agent MCP result reached driver events" "true" "$(jq -s 'any(.[]; .t=="event" and .event.kind=="tool.completed" and .event.data.family=="mcp" and (.event.data.output // ""|contains("@maya")))' "$out" 2>&1 || true)"
  t_eq "$agent scenarios have no mock error" "[]" "$(jq -c '[.[] | select(.scenario_error != null) | {method,path,scenario,step,answered,scenario_error}]' <<<"$reqs" 2>&1 || true)"
  t_eq "$agent never uses the recording proxy" "0" "$(jq '[.[] | select(.proxy)] | length' <<<"$reqs" 2>&1 || true)"
  if [ "$agent" = codex ]; then
    t_eq "Codex offered freeform apply_patch" "true" "$(jq '[.[] | .body.tools[]? | if .type=="namespace" then .tools[]? else . end] | any(.[]; .name=="apply_patch" and .type=="custom")' <<<"$reqs" 2>&1 || true)"
    t_eq "Codex offered update_plan" "true" "$(jq '[.[] | .body.tools[]? | if .type=="namespace" then .tools[]? else . end] | any(.[]; .name=="update_plan")' <<<"$reqs" 2>&1 || true)"
  fi
  if jq -S -s -f "$TESTS_DIR/normalize/driver-events.jq" "$out" >"$norm"; then
    golden_check "$agent normalized driver events" "driver-$agent" "$norm"
  else t_fail "$agent driver normalization"; fi
  if [ "$T_FAIL" -gt "$baseline" ]; then driver_diag "$out" "$err"; fi
  rotation_proof "$agent" "$agent_mark"
  rm -f "$script" "$out" "$err" "$norm"
  docker rm -f "$c" >/dev/null 2>&1 || true
done
docker rm -f "$mock" >/dev/null 2>&1 || true
t_done
