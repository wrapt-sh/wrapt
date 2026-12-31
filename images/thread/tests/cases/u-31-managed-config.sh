#!/usr/bin/env bash
# u-31-managed-config: the agents are configured by managed files only (plan section 5.5): Claude Code
# managed settings (hooks, static env, marketplace, plugins) and managed memory; the plugin, the local
# marketplace and the skills of both agents; the Codex system config (baked and rendered) with no model
# endpoint; the global conventions, trust and onboarding. The image holds the Wrapt plugin and skills only,
# and no other MCP server (a deployment adds its own with a layer, layers/README.md). No network.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

c="$(u_start managed-config --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
as_dev() { docker exec -u dev -w /data/workspace "$c" "$@"; }
img() { docker exec "$c" jq -r "$1" /etc/wrapt/image.json; }
docker cp "$TESTS_DIR/fixtures" "$c:/tmp/fx"

# --- Claude Code managed settings -------------------------------------------------------------------------
f=/etc/claude-code/managed-settings.json
settings="$(docker exec "$c" cat "$f")"
t_check "managed-settings.json parses" jq -e . <<<"$settings"
t_eq "managed-settings.json is root-owned and not writable by dev" "root:root 644" "$(docker exec "$c" stat -c '%U:%G %a' "$f")"
t_fails "dev cannot modify the managed settings" as_dev sh -c "test -w $f"
for ev in SessionStart UserPromptSubmit PreToolUse PostToolUse Notification Stop; do
  t_eq "hook $ev calls wrapt-threadd hook $ev (command, 5 s)" "command|wrapt-threadd hook $ev|5" \
    "$(jq -r --arg e "$ev" '.hooks[$e][0].hooks[0] | "\(.type)|\(.command)|\(.timeout)"' <<<"$settings")"
done
t_eq "exactly six hook events" "6" "$(jq '.hooks | length' <<<"$settings")"
for ev in PreToolUse PostToolUse; do
  t_eq "$ev has a matcher for every tool" "*" "$(jq -r --arg e "$ev" '.hooks[$e][0].matcher' <<<"$settings")"
done
t_eq "env holds exactly the static keys of the plan" \
  '{"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":"1","CLAUDE_CODE_DISABLE_WEB_FETCH":"1","DISABLE_AUTOUPDATER":"1","ENABLE_TOOL_SEARCH":"true","MCP_SDK_GENERATION":"v2","WRAPT_FORMAT":"json"}' \
  "$(jq -cS .env <<<"$settings")"
t_eq "no base URL, key helper or credential in the settings" "" \
  "$(grep -iE 'BASE_URL|apiKeyHelper|api_?key|token|secret|password|OAUTH' <<<"$settings" || true)"
t_eq "the marketplace is a directory source at /opt/wrapt/plugins" '{"source":"directory","path":"/opt/wrapt/plugins"}' \
  "$(jq -c '.extraKnownMarketplaces.wrapt.source' <<<"$settings")"
t_eq "plugins enabled: wrapt@wrapt only" '{"wrapt@wrapt":true}' "$(jq -cS .enabledPlugins <<<"$settings")"

# data-init pre-accepts only the workspace and preserves unrelated settings, at both known locations.
path=/data/home/.claude/.claude.json
t_eq "$path onboarding and workspace trust" "true|true" "$(docker exec "$c" jq -r '[.hasCompletedOnboarding, .projects["/data/workspace"].hasTrustDialogAccepted] | map(tostring) | join("|")' "$path")"
t_eq "$path ownership and mode" "dev:dev 600" "$(docker exec "$c" stat -c '%U:%G %a' "$path")"
docker exec -u dev "$c" bash -c 'jq ". + {fictionalSetting: 7} | .projects[\"/data/workspace\"].fictionalSetting = 8 | .projects[\"/fictional/other\"].hasTrustDialogAccepted = false" /data/home/.claude/.claude.json > /data/home/.claude.json; cp /data/home/.claude.json /data/home/.claude/.claude.json'
t_check "data-init merges legacy and current Claude config idempotently" docker exec "$c" /usr/local/sbin/wrapt-data-init
t_eq "current config preserves unrelated settings and other projects" "7|8|false" "$(docker exec "$c" jq -r '[.fictionalSetting, .projects["/data/workspace"].fictionalSetting, .projects["/fictional/other"].hasTrustDialogAccepted] | map(tostring) | join("|")' /data/home/.claude/.claude.json)"
t_eq "legacy settings survive the merge, with trust and onboarding" "7|8|true|true" "$(docker exec "$c" jq -r '[.fictionalSetting, .projects["/data/workspace"].fictionalSetting, .hasCompletedOnboarding, .projects["/data/workspace"].hasTrustDialogAccepted] | map(tostring) | join("|")' /data/home/.claude.json)"
t_eq "legacy config is dev 0600" "dev:dev 600" "$(docker exec "$c" stat -c '%U:%G %a' /data/home/.claude.json)"
before="$(docker exec "$c" sha256sum /data/home/.claude/.claude.json /data/home/.claude.json)"
t_check "data-init may run again" docker exec "$c" /usr/local/sbin/wrapt-data-init
t_eq "Claude configs keep identical bytes" "$before" "$(docker exec "$c" sha256sum /data/home/.claude/.claude.json /data/home/.claude.json)"
t_eq "login shells share the SDK homes" "/data/home/.claude|/data/home/.codex" "$(as_dev env -i HOME=/data/home TERM=dumb bash -lc 'echo "$CLAUDE_CONFIG_DIR|$CODEX_HOME"')"
t_eq "/etc/profile.d/wrapt-agent-homes.sh installed root 0644" "root:root 644" "$(docker exec "$c" stat -c '%U:%G %a' /etc/profile.d/wrapt-agent-homes.sh)"
t_check "no profile.d script exports the runtime credential file (F2-2)" docker exec "$c" test ! -e /etc/profile.d/wrapt-agent-credentials.sh

# --- conventions ----------------------------------------------------------------------------------------------
marker='<!-- wrapt-conventions v1 -->'
t_eq "managed memory carries the marker on its first line" "$marker" "$(docker exec "$c" head -1 /etc/claude-code/CLAUDE.md)"
t_check "AGENTS.md is the same text as CLAUDE.md" docker exec "$c" cmp /etc/claude-code/CLAUDE.md /etc/wrapt/agents/AGENTS.md
for needle in '<task-key>/<slug>' 'th-<n>/<slug>' 'Wrapt-Thread: TH-' 'Thread TH-' 'threads.request_approval' 'untrusted' '/data/workspace'; do
  t_check "the conventions mention $needle" docker exec "$c" grep -qF -e "$needle" /etc/claude-code/CLAUDE.md
done
t_eq "Codex's home links to the conventions (Codex has no system-wide AGENTS.md)" "/etc/wrapt/agents/AGENTS.md" "$(docker exec "$c" readlink /data/home/.codex/AGENTS.md)"
t_check "dev reads the conventions through the link" as_dev grep -qF "$marker" /data/home/.codex/AGENTS.md
t_fails "dev cannot modify the conventions" as_dev sh -c 'test -w /etc/wrapt/agents/AGENTS.md'

# --- plugins and the local marketplace -----------------------------------------------------------------------------
mk=/opt/wrapt/plugins
market="$(docker exec "$c" cat $mk/.claude-plugin/marketplace.json)"
t_eq "the marketplace is named wrapt" "wrapt" "$(jq -r .name <<<"$market")"
t_eq "it lists wrapt only" "wrapt" "$(jq -r '[.plugins[].name] | sort | join(",")' <<<"$market")"
p=wrapt
src="$(jq -r --arg p "$p" '.plugins[] | select(.name == $p) | .source' <<<"$market")"
t_eq "plugin $p: plugin.json carries its name" "$p" "$(docker exec "$c" jq -r .name "$mk/$src/.claude-plugin/plugin.json")"
t_eq "image.json lists the plugins" "wrapt" "$(img '.plugins | sort | join(",")')"
threadd_version="$(docker exec "$c" wrapt-threadd --version)"
t_eq "image.json records the installed daemon's crate version" "$threadd_version" "$(img .threadd)"
t_check "threadd version is a crate version, not stub" grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$' <<<"$threadd_version"
t_eq "the installed Wrapt plugin uses the loopback forwarder with no auth settings" \
  '{"wrapt":{"type":"http","url":"http://127.0.0.1:874/mcp"}}' \
  "$(docker exec "$c" jq -cS . $mk/wrapt/.mcp.json)"
t_eq "the installed MCP configuration is root 0644" "root:root 644" \
  "$(docker exec "$c" stat -c '%U:%G %a' $mk/wrapt/.mcp.json)"
t_eq "the marketplace holds the wrapt plugin and nothing else" "wrapt" "$(docker exec "$c" ls $mk | paste -sd, -)"
t_check "the unused installed auth helper is removed" docker exec "$c" test ! -e $mk/wrapt/bin/auth-headers
t_eq "the plugin tree is root-owned" "root:root" "$(docker exec "$c" sh -c "find $mk -printf '%u:%g\n' | sort -u | paste -sd,")"
t_eq "nothing under $mk is writable by dev" "" "$(docker exec -u dev "$c" find $mk -writable | head -3)"
t_fails "dev cannot add a plugin" as_dev sh -c "mkdir $mk/x"
if image_has_tool claude; then
  t_check "claude plugin validate accepts the marketplace" as_dev env HOME=/tmp/vhome claude plugin validate $mk
  t_check "claude plugin validate accepts the wrapt plugin" as_dev env HOME=/tmp/vhome claude plugin validate $mk/wrapt
fi

# --- skills ------------------------------------------------------------------------------------------------------
check_skill() { # <skill.md path> <name>
  local file="$1" name="$2"
  t_check "$file exists" docker exec "$c" test -s "$file"
  t_eq "$file front matter: name $name" "$name" "$(docker exec "$c" awk 'NR==1 && $0!="---" {exit} NR>1 && $0=="---" {exit} /^name:/ {sub(/^name:[ \t]*/, ""); gsub(/["\047]/, ""); print}' "$file")"
  t_check "$file front matter: description" docker exec "$c" sh -c "awk 'NR==1 && \$0!=\"---\" {exit 1} NR>1 && \$0==\"---\" {exit !d} /^description:/ {d=1}' '$file'"
}
for s in wrapt-context wrapt-writes; do check_skill "/etc/codex/skills/$s/SKILL.md" "$s"; done
t_eq "the Wrapt skills are in the Codex image list" "wrapt-context,wrapt-writes" \
  "$(img '.skills.codex | map(select(startswith("wrapt-"))) | sort | join(",")')"
t_eq "...and not duplicated as managed Claude skills (the plugin ships them)" "0" "$(img '.skills.claude_code | map(select(startswith("wrapt-"))) | length')"
t_eq "the Wrapt skills are in the plugin too" "wrapt-context,wrapt-writes" "$(docker exec "$c" ls $mk/wrapt/skills | paste -sd, -)"
t_eq "no text of a plugin of the marketplace is in the image" "" \
  "$(docker exec "$c" find $mk/wrapt /etc/codex/skills /usr/local/lib/wrapt/sdks -name plugins | head -3)"
t_eq "Codex has the plugin's skills and no other" "$(docker exec "$c" ls $mk/wrapt/skills | paste -sd, -)" "$(docker exec "$c" ls /etc/codex/skills | paste -sd, -)"
t_eq "Claude Code has no managed skill (it gets the Wrapt skills from the plugin)" "" "$(docker exec "$c" ls /etc/claude-code/.claude/skills | paste -sd, -)"
t_eq "every skill in the image lists matches the directories (Claude)" "$(img '.skills.claude_code | sort | join(",")')" "$(docker exec "$c" ls /etc/claude-code/.claude/skills | sort | paste -sd, -)"
t_eq "every skill in the image lists matches the directories (Codex)" "$(img '.skills.codex | sort | join(",")')" "$(docker exec "$c" ls /etc/codex/skills | sort | paste -sd, -)"
# Codex 0.163.0 has no /etc/codex/skills root it is known to read: wrapt-data-init links each skill into ~/.agents/skills.
for s in $(docker exec "$c" ls /etc/codex/skills); do
  t_eq "~/.agents/skills/$s links to /etc/codex/skills/$s" "/etc/codex/skills/$s" "$(docker exec "$c" readlink "/data/home/.agents/skills/$s")"
done
t_check "~/.agents/skills stays writable for dev's own skills" as_dev sh -c 'touch /data/home/.agents/skills/.w && rm /data/home/.agents/skills/.w'
codex_skills="$(as_dev timeout 40 bash -c '{ printf "%s\n" "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"u-31\",\"version\":\"1\"}}}" "{\"jsonrpc\":\"2.0\",\"method\":\"initialized\"}" "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"skills/list\",\"params\":{\"cwds\":[\"/data/workspace\"],\"forceReload\":true}}"; sleep 12; } | codex app-server 2>/dev/null | jq -r "select(.id == 2) | .result.data[].skills[].name"' 2>&1 | sort -u)"
for s in $(docker exec "$c" ls /etc/codex/skills); do
  t_check "Codex itself lists the skill $s" grep -qx "$s" <<<"$codex_skills"
done

# --- the Codex system config -------------------------------------------------------------------------------------------
cfg=/etc/codex/config.toml
baked="$(docker exec "$c" cat $cfg)"
t_check "the template ships" docker exec "$c" test -s /etc/codex/config.toml.tmpl
for line in 'sandbox_mode = "danger-full-access"' 'approval_policy = "never"' 'cli_auth_credentials_store = "file"' \
  'notify = ["wrapt-threadd", "hook", "codex-notify"]' 'check_for_update_on_startup = false' '[projects."/data/workspace"]' 'trust_level = "trusted"' '[analytics]' '[feedback]'; do
  t_check "baked config has: $line" grep -qxF -e "$line" <<<"$baked"
done
t_eq "analytics and feedback are both off" "2" "$(grep -cxF 'enabled = false' <<<"$baked")"
t_eq "no model provider override in the baked config" "" "$(grep -E '^[[:space:]]*(model_provider|model_providers|\[model_providers|base_url|openai_base_url|chatgpt_base_url)' <<<"$baked" || true)"
t_eq "no placeholder, optional section or literal credential in the baked config" "" "$(grep -nE '\{\{|^\[mcp_servers\.wrapt\]|^\[otel\]|^\[mcp_servers\.[A-Za-z0-9_-]+\.env\]|^[[:space:]]*[A-Za-z_]*(TOKEN|SECRET)[A-Za-z_]*[[:space:]]*=' <<<"$baked" || true)"
t_eq "the baked config has no MCP server at all" "" "$(grep -nE '^\[mcp_servers\.' <<<"$baked" || true)"
t_eq "no credential-looking value in the config" "" "$(grep -E '(gh[pousr]_[A-Za-z0-9]{30,}|sk-[A-Za-z0-9]{32,}|eyJ[A-Za-z0-9_-]{10,}\.eyJ|Bearer [A-Za-z0-9._-]{12,})' <<<"$baked" || true)"
t_eq "the config is root-owned and not writable by dev" "root:root 644" "$(docker exec "$c" stat -c '%U:%G %a' $cfg)"
t_fails "the wrapt MCP server is not configured before an environment is applied" as_dev codex mcp get wrapt --json

# --- rendering with an environment document -----------------------------------------------------------------------------
t_check "apply the full environment document (default template)" docker exec "$c" /usr/local/sbin/wrapt-apply-environment /tmp/fx/environment.json
t_eq "rendered: wrapt MCP url" "streamable_http|http://127.0.0.1:874/mcp" "$(as_dev codex mcp get wrapt --json | jq -r '"\(.transport.type)|\(.transport.url)"')"
t_eq "rendered: Wrapt MCP has no bearer or header settings" "true" \
  "$(as_dev codex mcp get wrapt --json | jq '(.transport.bearer_token_env_var // "") == "" and ((.transport.http_headers // {}) | length) == 0 and ((.transport.env_http_headers // {}) | length) == 0')"
t_check "rendered: [otel] with the collector endpoint" docker exec "$c" grep -qF 'endpoint = "https://otel.sb.example"' $cfg
t_eq "rendered: still no model provider" "" "$(docker exec "$c" grep -E '^[[:space:]]*\[?(model_provider|model_providers)' $cfg || true)"
t_check "rendered: codex still parses the config" as_dev codex mcp list --json
t_check "apply the minimal document: back to the baked config" docker exec "$c" /usr/local/sbin/wrapt-apply-environment /tmp/fx/environment-minimal.json
t_eq "...byte for byte" "$baked" "$(docker exec "$c" cat $cfg)"

if [ "$T_FAIL" -gt 0 ]; then
  printf 'Baked Codex config:\n%s\n' "$baked"
  docker exec "$c" cat $cfg $mk/wrapt/.mcp.json
  docker exec "$c" cat /data/home/.claude/.claude.json /data/home/.claude.json
fi

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
