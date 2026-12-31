#!/usr/bin/env bash
# 60-wrapt: the `wrapt` CLI, built from this repository by the Dockerfile's wrapt-cli stage and
# installed as /usr/local/lib/wrapt/bin/wrapt, behind /usr/local/bin/wrapt's runtime-credential
# wrapper (copied now so the version check uses it). /usr/local/lib/wrapt survives final cleanup.
# The binary comes from a read-only bind mount of that stage
# (WRAPT_CLI_BIN), so it adds no layer of its own; Packer can point WRAPT_CLI_BIN at any build.
#
# Then the plugins and skills that make the Wrapt context available to both agents (ADR-0012 section 11):
#   /opt/wrapt/plugins/            the local plugin marketplace "wrapt" (Claude Code reads it through the
#                                    managed settings): plugin `wrapt` (sdks/agent-plugin)
#   /etc/codex/skills/               the Wrapt skills (from the plugin) and the company skills, for Codex
#   /etc/claude-code/.claude/skills/ the company skills, for Claude Code (it gets the Wrapt skills from the plugin)
# Everything is root-owned and not writable by dev. Sources (WRAPT_LIB_DIR is the staged tree):
#   sdks/agent-plugin/  images/thread/plugins/  images/thread/skills/
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

bin="${WRAPT_CLI_BIN:-/mnt/wrapt-cli/wrapt}"
[ -x "$bin" ] || die "wrapt binary not found at $bin"
install -d -m 0755 -o root -g root /usr/local/lib/wrapt/bin
install -m 0755 -o root -g root "$bin" /usr/local/lib/wrapt/bin/wrapt
install -m 0755 -o root -g root "$WRAPT_LIB_DIR/files/usr/local/bin/wrapt" /usr/local/bin/wrapt
threadd_bin="${WRAPT_THREADD_BIN:-/mnt/wrapt-cli/wrapt-threadd}"
[ -x "$threadd_bin" ] || die "wrapt-threadd binary not found at $threadd_bin"
install -m 0755 -o root -g root "$threadd_bin" /usr/local/bin/wrapt-threadd

want="$(version wrapt.cli)"
got="$(wrapt --version | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
[ "$got" = "$want" ] || die "wrapt --version is $got, versions.toml says $want"

# --- plugin marketplace ---------------------------------------------------------------------------------
plugin_src="${WRAPT_PLUGIN_SRC:-$WRAPT_LIB_DIR/sdks/agent-plugin}"
market_src="${WRAPT_MARKETPLACE_SRC:-$WRAPT_LIB_DIR/plugins}"
skills_src="${WRAPT_COMPANY_SKILLS_SRC:-$WRAPT_LIB_DIR/skills}"
for d in "$plugin_src/.claude-plugin/plugin.json" "$market_src/.claude-plugin/marketplace.json"; do
  [ -s "$d" ] || die "missing $d"
done

market=/opt/wrapt/plugins
rm -rf "$market"
install -d -m 0755 -o root -g root /opt/wrapt "$market" "$market/wrapt"
cp -R "$market_src/." "$market/"
cp -R "$plugin_src/." "$market/wrapt/"
# What a plugin of Wrapt tells an agent is in folders called `plugins` (sdks/agent-plugin/README.md).
# It comes with that plugin, never with the image.
find "$market/wrapt" -mindepth 1 -type d -name plugins -prune -exec rm -rf {} +
# Only the installed image copy uses threadd's loopback MCP forwarder, which holds and refreshes
# the bearer in memory. Agents send no Wrapt auth headers; the laptop plugin stays unchanged.
mcp="$market/wrapt/.mcp.json"
mcp_tmp="$(mktemp "$market/wrapt/.mcp.json.XXXXXX")"
jq '.wrapt = {type: "http", url: "http://127.0.0.1:874/mcp"}' "$mcp" >"$mcp_tmp"
chown root:root "$mcp_tmp"
chmod --reference="$mcp" "$mcp_tmp"
mv -f "$mcp_tmp" "$mcp"
find "$market" -name .gitkeep -delete
rm -f "$market/wrapt/bin/auth-headers"
chown -R root:root "$market"
chmod -R go-w,a+rX "$market"

# Every plugin the marketplace lists exists and carries its own name.
mapfile -t plugins < <(jq -r '.plugins[].name' "$market/.claude-plugin/marketplace.json")
[ "${#plugins[@]}" -gt 0 ] || die "the marketplace lists no plugin"
for p in "${plugins[@]}"; do
  dir="$market/$(jq -r --arg p "$p" '.plugins[] | select(.name == $p) | .source' "$market/.claude-plugin/marketplace.json")"
  [ "$(jq -r .name "$dir/.claude-plugin/plugin.json")" = "$p" ] || die "plugin $p: plugin.json at $dir has another name"
done
# Claude Code's own validator (offline), with a scratch home so nothing lands in /root. Claude Code comes with the
# optional anthropic fragment (OS7d-3b): the base image has none, so the plugin files are staged and not validated.
if command -v claude >/dev/null 2>&1; then
  vhome="$(mktemp -d)"
  for dir in "$market" "$market/wrapt"; do
    HOME="$vhome" claude plugin validate "$dir" >"$vhome/validate.log" 2>&1 || { cat "$vhome/validate.log" >&2; die "claude plugin validate $dir failed"; }
  done
  rm -rf "$vhome"
else
  log "claude is not installed (no anthropic fragment): skipping claude plugin validate"
fi

# --- skills: Wrapt (Codex) and company (both agents) ------------------------------------------------------
# add_skills <source dir with <name>/SKILL.md> <destination root>...: copies each skill into every root.
add_skills() {
  local src="$1" d name root
  shift
  for d in "$src"/*/; do
    [ -f "${d}SKILL.md" ] || continue
    name="$(basename "$d")"
    for root in "$@"; do
      [ ! -e "$root/$name" ] || die "skill $name already exists in $root"
      cp -R "$d" "$root/$name"
    done
  done
}
install -d -m 0755 -o root -g root /etc/codex/skills /etc/claude-code/.claude/skills
add_skills "$market/wrapt/skills" /etc/codex/skills
if [ -d "$skills_src" ]; then add_skills "$skills_src" /etc/codex/skills /etc/claude-code/.claude/skills; fi
for root in /etc/codex/skills /etc/claude-code/.claude/skills; do
  chown -R root:root "$root"
  chmod -R go-w,a+rX "$root"
done

# The full lists (a fragment replaces the arrays of the earlier ones).
list_dirs() { find "$1" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort | jq -R . | jq -s .; }
# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 60-wrapt '{tools: {wrapt_cli: $v}, plugins: $plugins, skills: {claude_code: $cc, codex: $cx}}' \
  --arg v "$got" \
  --argjson plugins "$(printf '%s\n' "${plugins[@]}" | jq -R . | jq -s 'sort')" \
  --argjson cc "$(list_dirs /etc/claude-code/.claude/skills)" --argjson cx "$(list_dirs /etc/codex/skills)"
log finished
