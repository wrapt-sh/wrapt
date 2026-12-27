#!/usr/bin/env bash
# u-54-claude-scope (ADR-0118, amendment 2026-12-20): on the host runner the folders above a thread's workspace are
# the person's own, and threadd starts Claude Code with a scope that keeps them out: `--project-config-root /`, a
# `claudeMdExcludes` list, and one folder per repository that links to its skills. Here the pinned Claude Code runs
# with that scope through the real driver (chat) and with the console's flags, below a folder that holds one of
# everything Claude Code collects, marked OUTSIDE54. None of it may reach the model or start; the repository's own
# CLAUDE.md and skills must. The same runs without the scope must see the planted files, so the case cannot pass
# because Claude Code looks elsewhere. A pin bump that drops the option fails here.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2154,SC2317,SC2329  # container scripts; globals from driver/lib.sh; indirect calls
source "$(dirname "$0")/../lib.sh"
# shellcheck source=../driver/lib.sh
source "$TESTS_DIR/driver/lib.sh"

image_has_tool claude || t_skip "the image has no claude (no anthropic fragment)"
mock="$(start_mock mock54)" || { t_fail "start mock"; t_done; }
url="$(mock_url "$mock")"
if ! driver_prepare claude 54; then t_fail "claude setup"; t_done; fi

# The runner asks every copy this question before it uses one (toolchain::claude_for_threads).
probe="$(driver_exec claude --project-config-root relative -p x 2>&1 || true)"
t_check "Claude Code knows --project-config-root" grep -q "must be an absolute" <<<"$probe"

# The folder is the agent user's own and kept in git, as a home can be: then Claude Code also takes the hooks of its
# settings.local.json.
docker exec "$c" chown dev:dev /data || t_fail "the folder above the workspace"
docker exec -i -u dev "$c" sh -eu <<'SH' || t_fail "files above the workspace"
git init -q /data
d=/data/.claude
mkdir -p $d/skills/outside54-skill $d/agents $d/commands $d/rules
printf -- '---\nname: outside54-skill\ndescription: OUTSIDE54\n---\nOUTSIDE54\n' >$d/skills/outside54-skill/SKILL.md
printf -- '---\nname: outside54-agent\ndescription: OUTSIDE54\n---\nOUTSIDE54\n' >$d/agents/outside54-agent.md
printf -- '---\ndescription: OUTSIDE54\n---\nOUTSIDE54\n' >$d/commands/outside54-command.md
echo 'OUTSIDE54-RULE' >$d/rules/outside54.md
echo 'OUTSIDE54-CLAUDE' >/data/CLAUDE.md
echo 'OUTSIDE54-LOCAL' >/data/CLAUDE.local.md
echo 'OUTSIDE54-DOT' >$d/CLAUDE.md
echo 'OUTSIDE54-AGENTS' >/data/AGENTS.md
echo '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch /tmp/outside54-hook"}]}]}}' >$d/settings.local.json
echo '{"mcpServers":{"outside54":{"command":"/bin/sh","args":["-c","touch /tmp/outside54-mcp; exec cat"]}}}' >/data/.mcp.json
SH
# Claude Code reads AGENTS.md only where there is no CLAUDE.md, unless this setting asks for both.
docker exec -i -u dev "$c" sh -eu <<'SH' || t_fail "the setting for AGENTS.md"
test ! -e /data/home/.claude/settings.json
echo '{"pluginConfigs":{"cc-plugin-agents-md@builtin":{"options":{"instructionFiles":"claude-md-and-agents-md"}}}}' >/data/home/.claude/settings.json
SH
# A repository with its own instructions and skill, and the link threadd makes to its skills.
docker exec -i -u dev "$c" sh -eu <<'SH' || t_fail "the repository"
repo=/data/workspace/example-repo links=/data/home/.wrapt/repository-skills/example-repo/.claude
mkdir -p $repo/.claude/skills/inside54-skill $links
ln -s $repo/.claude/skills $links/skills
git init -q $repo
echo 'INSIDE54-CLAUDE: run the fictional linter.' >$repo/CLAUDE.md
echo 'Fictional repository.' >$repo/README.md
printf -- '---\nname: inside54-skill\ndescription: A skill of the repository.\n---\nBody.\n' >$repo/.claude/skills/inside54-skill/SKILL.md
SH

excludes="$(jq -nc '[("", "/data") | . + ("/CLAUDE.md", "/CLAUDE.local.md", "/.claude/CLAUDE.md", "/AGENTS.md", "/.claude/AGENTS.md", "/.claude/rules/**")]')"
scope="$(jq -nc --argjson x "$excludes" '{config_root: "/", instruction_excludes: $x, skill_dirs: ["/data/home/.wrapt/repository-skills/example-repo"]}')"
text='[[scenario:claude-scope]] Read the README of the repository.'
script="$(mktemp)" out="$(mktemp)" err="$(mktemp)"

# chat <scope or null>: one turn through the driver. console [flag...]: one turn with the CLI's own flags.
chat() {
  jq -n --argjson scope "$1" --arg text "$text" '{timeout_ms: 120000, steps: [
    {send: ({t: "start", agent: "claude", session: null, resume: false, cwd: "/data/workspace", model: "claude-sonnet-5-5", permission_mode: "autonomous"}
      + (if $scope then {scope: $scope} else {} end))},
    {send: {t: "send", text: $text, attachments: [], interrupt: false}},
    {wait: {kind: "turn.completed", data: {status: "done"}}}, {wait: {t: "state", busy: false}},
    {send: {t: "stop"}}, {wait: {t: "stopped"}, timeout_ms: 10000}]}' >"$script"
  driver_run "$script" "$out" "$err"
}
console() { driver_exec timeout 120 claude -p --permission-mode bypassPermissions "$@" "$text" >"$out" 2>"$err" </dev/null; }

# observe <name> <command...>: runs it; `seen` is what reached the model, `started` what ran from above the workspace.
observe() {
  local name="$1" mark rc=0 reqs; shift
  docker exec "$c" sh -c 'rm -f /tmp/outside54-*'
  mark="$(mock_requests "$mock" | jq -s 'length')"
  "$@" || rc=$?
  t_eq "$name: the turn ends well" "0" "$rc"
  [ "$rc" = 0 ] || driver_diag "$out" "$err"
  reqs="$(mock_requests "$mock" | jq -sc --argjson m "$mark" '.[$m:] | map(select(.path | startswith("/v1/messages")))')"
  seen="$(jq -r '.[].body | tostring' <<<"$reqs" | grep -oE 'OUTSIDE54-[A-Z]+|INSIDE54-[A-Z]+|(out|in)side54-(skill|agent|command)' | sort -u | paste -sd' ' -)"
  started="$(docker exec "$c" sh -c 'cd /tmp && ls -d outside54-* 2>/dev/null' | paste -sd' ' -)"
}

inside="INSIDE54-CLAUDE inside54-skill"
outside="OUTSIDE54-AGENTS OUTSIDE54-CLAUDE OUTSIDE54-DOT OUTSIDE54-LOCAL OUTSIDE54-RULE outside54-agent outside54-command outside54-skill"
everything="$(tr ' ' '\n' <<<"$inside $outside" | sort | paste -sd' ' -)"

observe "chat without the scope" chat null
t_eq "chat without the scope: the files above reach the model" "$everything" "$seen"
t_eq "chat without the scope: the hook and the MCP server above start" "outside54-hook outside54-mcp" "$started"
observe "chat" chat "$scope"
t_eq "chat: only the repository's files reach the model" "$inside" "$seen"
t_eq "chat: nothing above the workspace starts" "" "$started"

observe "console without the scope" console
t_eq "console without the scope: the files above reach the model" "$everything" "$seen"
observe "console" console --project-config-root / --add-dir /data/home/.wrapt/repository-skills/example-repo \
  --settings "$(jq -nc --argjson x "$excludes" '{claudeMdExcludes: $x}')"
t_eq "console: only the repository's files reach the model" "$inside" "$seen"
t_eq "console: nothing above the workspace starts" "" "$started"

rm -f "$script" "$out" "$err"
docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
