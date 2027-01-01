#!/usr/bin/env bash
# What the person of dev/threads-rehearsal.sh does in the browser, as the same calls to the server.
# Runs on the stranger's computer. Usage: person.sh <step> [argument]
#   setup <file>        the first administrator, with the link that `wrapt server up` printed into <file>
#   command             prints the command that Admin, Runners, Add a machine shows
#   pair <address> <code> <fingerprint>
#                       pairs the runner, compares the fingerprint and enables it
#   online              waits until that runner is online
#   accounts            a made-up Claude account and a made-up Codex account, and what the check says
#   thread <agent>      a thread that has to write a file and answer
#   again <TH-n>        another message to that thread, and its answer. A suspended one is resumed first,
#                       as the screen does it
#   finish <TH-n>       finishes a thread; a Codex login serves one thread at a time
#   terminal <TH-n>     opens that thread's terminal and types there; also over a restart (terminal.mjs)
#   loop <agent>        a loop that has to report its run
# Fictional data only. The answers of the agents come from the scenarios in dev/threads-rehearsal.
# shellcheck disable=SC2317 # until_true calls some functions
set -euo pipefail
base="${WRAPT:-http://localhost:8080}"
home="$HOME/rehearsal"; mkdir -p "$home"; chmod 700 "$home"
jar="$home/cookies"

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }
# call <METHOD> <path> [json]: prints the answer; anything but a 2xx ends the script with it.
call() {
  local code args=(-sS -b "$jar" -c "$jar" -o "$home/answer" -w '%{http_code}' -X "$1" -H "Origin: $base" -H 'Content-Type: application/json')
  [ ! -s "$home/csrf" ] || args+=(-H "X-CSRF-Token: $(cat "$home/csrf")")
  [ "$1" = GET ] || args+=(--data "${3:-{\}}")
  code="$(curl "${args[@]}" "$base$2")"
  case "$code" in 2??) cat "$home/answer" ;; *) fail "$1 $2 answered $code: $(head -c 600 "$home/answer")" ;; esac
}
# until_true <seconds> <what> <command...>
until_true() {
  local end=$((SECONDS + $1)) what="$2"; shift 2
  until "$@"; do [ "$SECONDS" -lt "$end" ] || return 1; sleep 2; done
  ok "$what"
}

setup() {
  local token password; token="$(grep -o '/setup#token=[A-Za-z0-9_-]*' "$1" | head -n 1)"; token="${token#*=}"
  [ -n "$token" ] || fail "no setup link in $1"
  password="rehearsal-$(openssl rand -hex 12)"
  (umask 077; echo "$password" > "$home/password")
  call POST /auth/setup/exchange "$(jq -n --arg t "$token" '{token:$t}')" >/dev/null
  call POST /auth/setup/admin "$(jq -n --arg p "$password" '{email:"ada@wrapt.example", display_name:"Ada Quill", password:$p, preset:"personal"}')" >/dev/null
  call GET /api/v1/bootstrap | jq -r .csrf_token > "$home/csrf"
  for step in $(call GET /api/v1/admin/instance/steps | jq -r '.items[] | select(.required and .state != "done") | .id'); do
    call POST "/api/v1/admin/instance/steps/$step:complete" >/dev/null || true
  done
  call POST /api/v1/admin/instance/setup:complete >/dev/null
  ok "Ada set Wrapt up"
}

command_of_the_screen() { call GET /api/v1/admin/runner-pairing-installer | jq -er .install_command; }

pair() {
  local print="$3" made id name
  made="$(call POST /api/v1/admin/runner-pairings "$(jq -n --arg a "$1" --arg c "$2" '{address:$a, code:$c}')")"
  [ "$(jq -r .fingerprint <<<"$made")" = "$print" ] || fail "another fingerprint: $made, the machine shows $print"
  ok "Wrapt reached the machine at $1 and shows its fingerprint"
  id="$(jq -r .id <<<"$made")"; name="$(jq -r .profile <<<"$made")"
  call POST "/api/v1/admin/runner-pairings/$id:confirm" "$(jq -n --arg f "$print" '{fingerprint:$f}')" >/dev/null
  made="$(call POST "/api/v1/admin/runners/$name:enable" '{"acknowledge":true}')"
  [ "$(jq -r .is_default <<<"$made")" = true ] || fail "the first runner is not the default: $made"
  ok "$name is enabled, and it is the default"
  online
}
online() {
  is_online() { [ "$(call GET /api/v1/admin/runners | jq -r '.items[0].health')" = online ]; }
  until_true 120 "the runner is online" is_online || fail "the runner does not come online: $(call GET /api/v1/admin/runners)"
}

accounts() {
  local me bucket
  me="$(call GET /api/v1/bootstrap | jq -r .user.id)"
  add() { # add <provider> <kind of credential> <credential>
    bucket="$(call POST /api/v1/threads/pool/buckets "$(jq -n --arg p "$1" --arg m "$me" '{label:("Rehearsal " + $p), provider:$p, sharing:"personal", holder_id:$m, slots:2}')" | jq -r .id)"
    call POST "/api/v1/threads/pool/buckets/$bucket/credential" "$(jq -n --arg k "$2" --arg s "$3" '{credential_type:$k, secret:$s}')" >/dev/null
    call POST "/api/v1/threads/pool/buckets/$bucket:check" >/dev/null
    jq -e '.status == "ok" and .last_error == null' "$home/answer" >/dev/null || fail "the account of $1 is not accepted: $(cat "$home/answer")"
    ok "the account of $1 is accepted"
  }
  add anthropic claude_oauth_token "sk-ant-oat01-fictional-$(openssl rand -hex 24)"
  add openai codex_auth_json "$(jq -nc --arg k "sk-fictional-$(openssl rand -hex 20)" '{OPENAI_API_KEY:$k}')"
}

after=0 # only what the thread said after this event counts
said() { call GET "/api/v1/threads/$1/events?after=$after&limit=500" > "$home/events"; grep -qF -- "$2" "$home/events"; }
wait_for_answer() { # wait_for_answer <TH-n> <words>
  until_true "${SECONDS_FOR_A_THREAD:-300}" "$1 answered: $2" said "$1" "$2" || {
    call GET "/api/v1/threads/$1" | jq -c '{key, status, error, waiting_reason, queue_reason}' >&2 || true
    jq -c '.events[-12:][] | {seq, kind, data}' "$home/events" 2>/dev/null | cut -c1-400 >&2 || true
    fail "$1 did not answer"
  }
}
thread() {
  local key
  key="$(call POST /api/v1/threads "$(jq -n --arg a "$1" '{project:"default", agent:$a, message:("Write a note. [[scenario:rehearsal-" + $a + "]]")}')" | jq -r .key)"
  echo "$key" > "$home/thread.$1"
  wait_for_answer "$key" "The rehearsal's $1 has written the note."
}
again() {
  is_idle() { [ "$(call GET "/api/v1/threads/$1" | jq -r .status)" = idle ]; }
  if [ "$(call GET "/api/v1/threads/$1" | jq -r .status)" = suspended ]; then
    call POST "/api/v1/threads/$1:resume" >/dev/null
    until_true 120 "$1 is resumed" is_idle "$1" || fail "$1 does not resume"
  fi
  after="$(call GET "/api/v1/threads/$1/events?limit=500" | jq .head)"
  call POST "/api/v1/threads/$1/messages" '{"text":"Read the note. [[scenario:rehearsal-again]]"}' >/dev/null
  wait_for_answer "$1" "The rehearsal's agent has read the note."
  grep -qF 'written by an agent' <<<"$(jq -c '.events[] | select(.kind == "tool.completed") | .data.output' "$home/events")" || fail "$1 did not find its note"
  ok "$1 still has its note"
}
finish() { call POST "/api/v1/threads/$1:finish" >/dev/null; ok "$1 is finished"; }

# The person signs in a second time, because one of the two sessions is revoked.
terminal() {
  rm -f "$home/cookies-2"
  (
    jar="$home/cookies-2"
    call POST /auth/password/sign-in "$(jq -n --arg p "$(cat "$home/password")" '{email:"ada@wrapt.example", password:$p}')" >/dev/null
    call GET /api/v1/bootstrap | jq -r .csrf_token > "$home/csrf-2"
  )
  NODE_EXTRA_CA_CERTS=/etc/ssl/certs/ca-certificates.crt /opt/internet/bin/node /opt/internet/terminal.mjs "$1" "$home" || exit 1
}

loop() {
  local key digest n
  key="$(call POST /api/v1/loops "$(jq -n --arg a "$1" '{project:"default", name:("Rehearsal " + $a), definition:{agent:$a, instructions:("Say that the rehearsal ran. [[scenario:rehearsal-loop-" + $a + "]]")}}')" | jq -r .loop.key)"
  digest="$(call GET "/api/v1/loops/$key/access" | jq -r .digest)"
  call POST "/api/v1/loops/$key:publish" "$(jq -n --arg d "$digest" '{access_digest:$d}')" >/dev/null
  n="$(call POST "/api/v1/loops/$key:run" '{"mode":"normal", "version":"current"}' | jq -r .number)"
  finished() { call GET "/api/v1/loops/$key/runs/$n" > "$home/run"; jq -e '.run.finished_at != null' "$home/run" >/dev/null; }
  until_true "${SECONDS_FOR_A_THREAD:-300}" "$key, run $n, ended" finished || fail "the run does not end: $(cat "$home/run")"
  jq -e --arg s "The rehearsal's $1 ran the loop." '.run.status == "succeeded" and .run.summary == $s' "$home/run" >/dev/null || fail "no report of the run: $(cat "$home/run")"
  ok "$key reported its run: $(jq -r .run.summary "$home/run")"
}

step="${1:?a step}"; shift
case "$step" in
  command) command_of_the_screen ;;
  setup | pair | online | accounts | thread | again | finish | terminal | loop) "$step" "$@" ;;
  *) fail "no step $step" ;;
esac
