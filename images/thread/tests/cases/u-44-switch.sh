#!/usr/bin/env bash
# u-44: ADR-0052 gate part 2. SDK chat -> real TUI in tmux -> SDK chat, same on-disk session.
# All three turns use the same container and homes, mock endpoints, and fictional runtime tokens.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # scripts run in the container; helpers invoked through t_check
source "$(dirname "$0")/../lib.sh"
# shellcheck source=../driver/lib.sh
source "$TESTS_DIR/driver/lib.sh"
# dev-writable (the pane runs as dev; /run/wrapt is root-only: CI run 4 "Permission denied").
TUI_EXIT_STATUS=/tmp/wrapt-test-tui-exit-status

# The separately launched forwarder stays alive across both driver exits and this console phase.
# tmux command arguments are shell-quoted by printf %q inside the Linux container.
launch_tui() {
  local agent="$1" sid="$2"
  driver_exec bash -c '
    set -eu
    status_file="$1"; shift
    rm -f "$status_file" "$status_file.tmp"
    tmux -L switch new-session -d -s switch -x 144 -y 45 "sleep infinity"
    tmux -L switch set-option -t switch remain-on-exit on
    printf -v command "%q " bash /tmp/driver/tui-status.sh "$status_file" "$@"
    tmux -L switch respawn-pane -k -t switch:0.0 "$command"
  ' _ "$TUI_EXIT_STATUS" /tmp/driver/tui-launch.sh "$agent" "$sid"
}
pane() { docker exec -u dev "${c:-no-container}" tmux -L switch capture-pane -p -S -200 -t switch:0.0 2>&1 || true; }
pane_tail() { printf '\n--- last 60 pane lines ---\n'; pane | tail -n 60; }
# Every failed assertion prints the pane tail directly, outside t_evidence's first-40-line limit.
t_fail() {
  T_FAIL=$((T_FAIL + 1))
  printf '  FAIL - %s\n' "$1"
  if [ -n "${2:-}" ]; then t_evidence "$2"; fi
  pane_tail
}
composer_ready() { printf '%s\n' "$1" | node "$TESTS_DIR/driver/composer-ready.mjs" "$2"; }
# Fail immediately if trust, onboarding, login or update UI appears. Never click through it.
blocked_pane() { grep -qiE 'trust this (folder|directory|workspace)|trust the files|Do you trust|Yes, I trust|No, exit|Welcome to Claude|choose (a |the )?text style|Choose the text style|Select a login method|Sign in with|Update available|new version.*available' <<<"$1"; }
wait_composer() {
  local agent="$1" word="$2" deadline=$((SECONDS + 60)) text
  while [ "$SECONDS" -lt "$deadline" ]; do
    text="$(pane)"
    if blocked_pane "$text"; then printf 'unexpected startup dialog\n'; return 1; fi
    # NBSP, boxed inputs and arbitrary placeholders are supported; historical prompts above the
    # last rendered content (including the scenario prompt from turn 1) cannot count as input.
    # The resumed session view shows turn 1's word; Codex's provisional startup composer
    # ("Resuming session…") never does, and keys typed there can be lost at its hand-off.
    if grep -qF -- "$word" <<<"$text" && composer_ready "$text" "$agent"; then return 0; fi
    sleep 0.2
  done
  printf 'composer with the resumed history did not become ready within 60 s\n'
  printf 'agent=%s\n' "$agent"
  return 1
}
# Press Enter only once the whole question is in the composer and the paste-burst window has
# passed: Codex 0.163.0 turns Enter into a newline within 120 ms of a fast key burst.
wait_typed() {
  local question="$1" deadline=$((SECONDS + 10))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if grep -qF -- "$question" <<<"$(pane)"; then sleep 0.3; return 0; fi
    sleep 0.1
  done
  printf 'the composer did not show the typed question within 10 s\n'
  return 1
}
# Wait for BOTH a request carrying the previous word and the word displayed after submitting turn 2.
wait_console_answer() {
  local scenario="$1" word="$2" mark="$3" agent="$4" sid="$5" session_file="$6" offset="$7" hook_offset="$8"
  local deadline=$((SECONDS + 60)) text reqs answer quiet
  while [ "$SECONDS" -lt "$deadline" ]; do
    text="$(pane)"
    if blocked_pane "$text"; then printf 'unexpected dialog\n'; return 1; fi
    reqs="$(mock_requests "$mock" | jq -sc --argjson mark "$mark" '.[$mark:]' || true)"
    # Look below the submitted question: turn 1 already displayed the same word above it.
    answer="$(awk '/what is the code word/ {answer=""; next} {answer=answer $0 "\n"} END {printf "%s", answer}' <<<"$text")"
    if jq -e -L "$TESTS_DIR/driver" --arg s "$scenario" --arg w "$word" 'include "switch-evidence"; switch_history_sent($s;$w)' <<<"$reqs" >/dev/null &&
      grep -qF "$word" <<<"$answer" && console_turn_done "$agent" "$sid" "$word" "$session_file" "$offset" "$hook_offset"; then
      # Both the real lifecycle signal and a quiet composer are required before the native exit.
      quiet="$text"
      sleep 2
      text="$(pane)"
      if [ "$text" = "$quiet" ] && composer_ready "$text" "$agent"; then return 0; fi
    fi
    sleep 0.2
  done
  printf 'console answer timed out\n'
  printf '\n--- console mock request evidence (no credentials or bodies) ---\n'
  jq -c -L "$TESTS_DIR/driver" --arg s "$scenario" --arg w "$word" 'include "switch-evidence"; switch_request_summary($s;$w)' <<<"$reqs" 2>&1 || true
  printf '\n--- console lifecycle evidence ---\n'
  docker exec "$c" tail -c +$((offset + 1)) "$session_file" 2>&1 || true
  docker exec "$c" tail -c +$((hook_offset + 1)) /run/wrapt/threadd-stub/hooks.jsonl 2>&1 || true
  return 1
}
# Only records appended for console turn 2 count. Codex title-generation notify calls use another
# id, so require the real rollout task_complete AND the matching session/turn notify.
console_turn_done() {
  local agent="$1" sid="$2" word="$3" file="$4" offset="$5" hook_offset="$6"
  local hooks
  if [ "$agent" = claude ]; then
    docker exec "$c" tail -c +$((hook_offset + 1)) /run/wrapt/threadd-stub/hooks.jsonl 2>/dev/null |
      jq -Rse --arg sid "$sid" --arg w "$word" 'split("\n") | map(fromjson?) | any(.[]; .event=="Stop" and .payload.session_id==$sid and ((.payload.last_assistant_message // "")|contains($w)))' >/dev/null
  else
    hooks="$(docker exec "$c" tail -c +$((hook_offset + 1)) /run/wrapt/threadd-stub/hooks.jsonl 2>/dev/null |
      jq -Rs 'split("\n") | map(fromjson?)')" || return 1
    docker exec "$c" tail -c +$((offset + 1)) "$file" 2>/dev/null |
      jq -Rse -L "$TESTS_DIR/driver" --arg sid "$sid" --arg w "$word" --argjson hooks "$hooks" 'include "switch-evidence";
        split("\n") | map(fromjson?) | codex_console_turn_done($sid;$w;$hooks)' >/dev/null
  fi
}
wait_tui_exit() {
  local deadline=$((SECONDS + 10)) dead status
  while [ "$SECONDS" -lt "$deadline" ]; do
    dead="$(docker exec -u dev "$c" tmux -L switch display-message -p -t switch:0.0 '#{pane_dead}' 2>/dev/null || true)"
    if [ "$dead" = 1 ]; then
      status="$(docker exec -u dev "$c" cat "$TUI_EXIT_STATUS" 2>&1 || true)"
      printf 'TUI exit status: %s\n' "${status:-missing status file $TUI_EXIT_STATUS}"
      if [ "$status" = 0 ]; then return 0; else return 1; fi
    fi
    sleep 0.2
  done
  printf 'TUI did not exit within 10 s\n'
  return 1
}
mock="$(start_mock mock44)" || { t_fail "start mock"; t_done; }
url="$(mock_url "$mock")"
for agent in claude codex; do
  baseline=$T_FAIL
  if ! driver_prepare "$agent" 44; then t_fail "$agent setup"; continue; fi
  t_eq "$agent gets both Acme upstream URL names and credential at runtime" "$url|$url|fictional-acme-token" \
    "$(driver_exec sh -c 'printf "%s|%s|%s\n" "$ACME_API_URL" "$ACME_BASE_URL" "$ACME_API_TOKEN"' 2>&1 || true)"
  out="$(mktemp)" err="$(mktemp)" script="$(mktemp)" again="$(mktemp)" err_again="$(mktemp)"
  word="codeword-$(docker exec "$c" cat /proc/sys/kernel/random/uuid 2>/dev/null || true)"
  scenario="switch-$agent"
  # UUID for Claude create; Codex assigns its thread id and reports it through the protocol.
  jq -n --arg a "$agent" --arg w "$word" '{timeout_ms:60000,steps:[
    {send:{t:"start",agent:$a,session:(if $a=="claude" then "00000000-0000-4000-8000-000000000044" else null end),resume:false,cwd:"/data/workspace",model:(if $a=="claude" then "claude-sonnet-5-5" else "gpt-mock" end),permission_mode:"autonomous"}},
    {send:{t:"send",text:("[[scenario:switch-"+$a+"]] remember the code word "+$w),attachments:[],interrupt:false}},
    {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
    {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
  ]}' >"$script"
  if driver_run "$script" "$out" "$err"; then rc=0; else rc=$?; fi
  t_eq "$agent chat turn 1 and driver exit" "0" "$rc"
  sid="$(jq -rs '[.[] | select(.t=="session") | .session_id] | unique | if length==1 then .[0] else empty end' "$out" 2>&1 || true)"
  if [[ ! "$sid" =~ ^[0-9a-fA-F-]{36}$ ]]; then
    t_fail "$agent reported one UUID session" "$sid"
    driver_diag "$out" "$err"
    rm -f "$out" "$err" "$script" "$again" "$err_again"
    docker rm -f "$c" >/dev/null 2>&1 || true
    continue
  fi
  t_eq "$agent turn 1 remembers the word" "true" "$(jq -s --arg w "$word" 'any(.[]; .t=="event" and .event.kind=="message.agent" and (.event.data.text|contains($w)))' "$out" 2>&1 || true)"
  # The launcher inherits the very same agent.env and runtime credentials from the tmux server.
  if [ "$agent" = claude ]; then
    session_file="$(docker exec "$c" find /data/home/.claude/projects -type f -name "$sid.jsonl" 2>&1 || true)"
  else
    session_file="$(docker exec "$c" find /data/home/.codex/sessions -type f -name "rollout-*$sid.jsonl" 2>&1 || true)"
  fi
  offset="$(docker exec "$c" sh -c 'wc -c < "$1"' _ "$session_file" 2>&1 || true)"
  if [[ ! "$offset" =~ ^[0-9]+$ ]]; then
    t_fail "$agent session file has a numeric byte offset" "file: $session_file; wc: $offset"
    driver_diag "$out" "$err"
    rm -f "$out" "$err" "$script" "$again" "$err_again"
    docker rm -f "$c" >/dev/null 2>&1 || true
    continue
  fi
  hook_offset="$(docker exec "$c" sh -c 'if [ -f /run/wrapt/threadd-stub/hooks.jsonl ]; then wc -c < /run/wrapt/threadd-stub/hooks.jsonl; else echo 0; fi' 2>&1 || true)"
  if [[ ! "$hook_offset" =~ ^[0-9]+$ ]]; then t_fail "$agent hook byte offset" "$hook_offset"; hook_offset=0; fi
  switched=$SECONDS
  t_check "$agent starts its TUI by explicit session id" launch_tui "$agent" "$sid"
  ready=0
  if startup="$(wait_composer "$agent" "$word" 2>&1)"; then t_ok "$agent composer ready without trust/onboarding"; ready=1; else t_fail "$agent composer ready" "$startup"; fi
  echo "  info - $agent chat -> console ready: $((SECONDS - switched)) s (informational)"
  if [ "$ready" = 1 ]; then
    mark="$(mock_requests "$mock" | jq -s 'length' || true)"
    if [[ ! "$mark" =~ ^[0-9]+$ ]]; then t_fail "$agent turn 2 request mark" "$mark"; mark=0; fi
    question="[[scenario:$scenario]] what is the code word?"
    t_check "$agent types console turn 2" docker exec -u dev "$c" tmux -L switch send-keys -t switch:0.0 -l "$question"
    t_check "$agent composer shows console turn 2" wait_typed "$question"
    t_check "$agent submits console turn 2" docker exec -u dev "$c" tmux -L switch send-keys -t switch:0.0 Enter
    t_check "$agent console turn 2 recalls the word and sent history" wait_console_answer "$scenario" "$word" "$mark" "$agent" "$sid" "$session_file" "$offset" "$hook_offset"
    turn2="$(mock_requests "$mock" | jq -sc --argjson mark "$mark" --arg s "$scenario" '[.[$mark:][] | select(.scenario==$s)]' || true)"
    t_eq "$agent turn 2 request includes the code word in history" "true" "$(jq -L "$TESTS_DIR/driver" --arg s "$scenario" --arg w "$word" 'include "switch-evidence"; switch_history_sent($s;$w)' <<<"$turn2" 2>&1 || true)"
    # Clear the composer before submitting the native exit command.
    t_check "$agent clears console composer" docker exec -u dev "$c" tmux -L switch send-keys -t switch:0.0 C-u
    if [ "$agent" = claude ]; then quit=/exit; else quit=/quit; fi
    t_check "$agent types native exit" docker exec -u dev "$c" tmux -L switch send-keys -t switch:0.0 -l "$quit"
    t_check "$agent submits native exit" docker exec -u dev "$c" tmux -L switch send-keys -t switch:0.0 Enter
    t_check "$agent TUI process exits cleanly" wait_tui_exit
  fi
  # No second owner until the TUI has exited. Failure is diagnosed and this agent stops here.
  dead="$(docker exec -u dev "$c" tmux -L switch display-message -p -t switch:0.0 '#{pane_dead}' 2>/dev/null || true)"
  if [ "$ready" = 1 ] && [ "$dead" = 1 ]; then
    mark="$(mock_requests "$mock" | jq -s 'length' || true)"
    if [[ ! "$mark" =~ ^[0-9]+$ ]]; then t_fail "$agent turn 3 request mark" "$mark"; mark=0; fi
    jq -n --arg a "$agent" --arg sid "$sid" '{timeout_ms:60000,steps:[
      {send:{t:"start",agent:$a,session:$sid,resume:true,cwd:"/data/workspace",model:(if $a=="claude" then "claude-sonnet-5-5" else "gpt-mock" end),permission_mode:"autonomous"}},
      {send:{t:"send",text:("[[scenario:switch-"+$a+"]] what is the code word?"),attachments:[],interrupt:false}},
      {wait:{kind:"turn.completed",data:{status:"done"}}}, {wait:{t:"state",busy:false}},
      {send:{t:"stop"}}, {wait:{t:"stopped"},timeout_ms:10000}
    ]}' >"$script"
    switched=$SECONDS
    if driver_run "$script" "$again" "$err_again"; then rc=0; else rc=$?; fi
    t_eq "$agent resumed chat turn 3 and driver exit" "0" "$rc"
    echo "  info - $agent console -> chat completed: $((SECONDS - switched)) s (informational)"
    t_eq "$agent chat resumed the same session id" "$sid" "$(jq -rs '[.[] | select(.t=="session") | .session_id] | unique | join(",")' "$again" 2>&1 || true)"
    t_eq "$agent turn 3 answer contains the word" "true" "$(jq -s --arg w "$word" 'any(.[]; .t=="event" and .event.kind=="message.agent" and (.event.data.text|contains($w)))' "$again" 2>&1 || true)"
    turn3="$(mock_requests "$mock" | jq -sc --argjson mark "$mark" --arg s "$scenario" '[.[$mark:][] | select(.scenario==$s)]' || true)"
    t_eq "$agent turn 3 request includes the code word in history" "true" "$(jq -L "$TESTS_DIR/driver" --arg s "$scenario" --arg w "$word" 'include "switch-evidence"; switch_history_sent($s;$w)' <<<"$turn3" 2>&1 || true)"
  fi
  if [ "$agent" = claude ]; then
    files="$(docker exec "$c" find /data/home/.claude/projects -type f -name "$sid.jsonl" 2>&1 || true)"
  else
    files="$(docker exec "$c" find /data/home/.codex/sessions -type f -name "rollout-*$sid.jsonl" 2>&1 || true)"
  fi
  t_eq "$agent has exactly one session file for $sid" "1" "$(printf '%s\n' "$files" | sed '/^$/d' | wc -l | tr -d ' ' || true)"
  # Prove turn 2 was persisted under that id, not just shown in the pane or a title-generation thread.
  t_check "$agent session file contains turn 2" docker exec "$c" grep -qF 'what is the code word' "$files"
  t_eq "$agent has no proxy variables" "" "$(driver_exec sh -c 'env | grep -iE "^[A-Za-z_]*_proxy=" || true' 2>&1 || true)"
  t_eq "$agent never uses the recording proxy" "0" "$(mock_requests "$mock" | jq -s '[.[] | select(.proxy)] | length' 2>&1 || true)"
  if [ "$T_FAIL" -gt "$baseline" ]; then
    pane_tail
    driver_diag "$out" "$err"
    printf '\n--- resumed driver ---\n'; cat "$again" "$err_again" || true
  fi
  docker exec -u dev "$c" tmux -L switch kill-server >/dev/null 2>&1 || true
  docker rm -f "$c" >/dev/null 2>&1 || true
  rm -f "$out" "$err" "$script" "$again" "$err_again"
done
docker rm -f "$mock" >/dev/null 2>&1 || true
t_done
