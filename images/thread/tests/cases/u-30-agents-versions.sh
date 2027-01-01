#!/usr/bin/env bash
# u-30-agents-versions: Codex, its SDK and the wrapt CLI, and on an image with their layer Claude Code with its SDK
# (layers/anthropic) and OpenCode (layers/upstream), are installed at the pinned versions and recorded in image.json;
# the SDK and Claude Code versions correspond (0.3.N <-> 2.1.N); the layers' tools are the only harness tools of the
# image (a deployment adds its own with a layer, layers/README.md); the managed skill
# directories are root-owned and read-only for dev; no auto-updater is active. All with the network disabled.
# CI runs it on the image with all layers (wrapt-thread:canary). The checks of an agent apply when it is a harness tool
# of the image; the base image (no layer) is checked by u-47.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

c="$(u_start agents-versions --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

want() { docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version $1"; }
img() { docker exec "$c" jq -r ".$1" /etc/wrapt/image.json; }
as_dev() { docker exec -u dev -w /data/workspace "$c" "$@"; }
dev_sh() { as_dev bash -c "$1"; }
# The fragment (layers/anthropic) pins: the claude version from its manifest for this architecture, the SDK from its versions.toml.
arch="$(img arch)"
layer_in_image=/usr/local/lib/wrapt/layers/anthropic
cc_ver="$(docker exec "$c" jq -r --arg a "$arch" '[.harness.tools[] | select(.id == "claude" and .arch == $a)][0].version // empty' "$layer_in_image/harness.json" 2>/dev/null)"
sdk_ver_want="$(docker exec "$c" bash -c "VERSIONS_TOML=$layer_in_image/versions.toml; . /usr/local/lib/wrapt/lib/common.sh; version agents.claude_agent_sdk" 2>/dev/null)"
has_tool() { [ "$(docker exec "$c" jq -r --arg t "$1" '[(.harness_tools // [])[] | select(.id == $t)] | length' /etc/wrapt/image.json)" != 0 ]; }
has_claude=0; has_tool claude && has_claude=1
has_opencode=0; has_tool opencode && has_opencode=1
check_ver() {
  local name="$1" key="$2" jkey="$3" cmd="$4" w
  w="$(want "$key")"
  t_eq "$name $w (installed, as dev)" "$w" "$(dev_sh "$cmd" 2>&1 | tail -1)"
  t_eq "image.json records $name" "$w" "$(img "$jkey")"
}

# --- binaries ------------------------------------------------------------------------------------------
if [ "$has_claude" = 1 ]; then
  t_eq "claude $cc_ver (installed, as dev)" "$cc_ver" "$(dev_sh 'claude --version | grep -oE "^[0-9]+\.[0-9]+\.[0-9]+"' 2>&1 | tail -1)"
  t_eq "image.json records claude" "$cc_ver" "$(img tools.claude_code)"
else
  t_eq "no claude binary without the anthropic fragment" "" "$(docker exec "$c" sh -c 'command -v claude || true')"
fi
check_ver "codex" tools.codex.version tools.codex 'codex --version | grep -oE "[0-9]+\.[0-9]+\.[0-9]+" | head -1'
if [ "$has_opencode" = 1 ]; then
  oc_ver="$(layer_pin upstream opencode)"
  t_eq "opencode $oc_ver (installed, as dev)" "$oc_ver" "$(dev_sh 'opencode --version | grep -oE "[0-9]+\.[0-9]+\.[0-9]+" | head -1' 2>&1 | tail -1)"
  t_eq "image.json records opencode" "$oc_ver" "$(img tools.opencode)"
fi
check_ver "wrapt CLI" wrapt.cli tools.wrapt_cli 'wrapt --version | grep -oE "[0-9]+\.[0-9]+\.[0-9]+" | head -1'
binaries="codex codex-code-mode-host wrapt"
[ "$has_claude" = 0 ] || binaries="$binaries claude"
[ "$has_opencode" = 0 ] || binaries="$binaries opencode cargo-binstall"
for b in $binaries; do
  t_eq "$b is /usr/local/bin/$b, owned by root, not writable by dev" "/usr/local/bin/$b root:root" \
    "$(docker exec "$c" sh -c "command -v $b; stat -c '%U:%G' /usr/local/bin/$b" | paste -sd' ' -)"
  t_fails "dev cannot modify $b" as_dev sh -c "test -w /usr/local/bin/$b"
done

# The image holds exactly the tools of its layers.
want_tools=""
[ "$has_opencode" = 0 ] || want_tools="cargo-binstall=$(layer_pin upstream cargo-binstall)"
[ "$has_claude" = 0 ] || want_tools="$want_tools claude=$cc_ver"
[ "$has_opencode" = 0 ] || want_tools="$want_tools opencode=$oc_ver"
t_eq "image.json lists the harness tools of the layers only" "${want_tools# }" "$(img 'harness_tools | map("\(.id)=\(.version)") | sort | join(" ")')"

# The CLI wrapper reads current tmpfs credentials; its root-owned ELF is retained at this path.
t_eq "wrapt wrapper is root 0755" "root:root 755" "$(docker exec "$c" stat -c '%U:%G %a' /usr/local/bin/wrapt)"
t_eq "wrapt wrapper uses POSIX sh" '#!/bin/sh' "$(docker exec "$c" head -1 /usr/local/bin/wrapt)"
t_eq "real wrapt binary is root 0755" "root:root 755" "$(docker exec "$c" stat -c '%U:%G %a' /usr/local/lib/wrapt/bin/wrapt)"
t_eq "real wrapt binary is ELF" "7f454c46" "$(docker exec "$c" sh -c 'od -An -tx1 -N4 /usr/local/lib/wrapt/bin/wrapt | tr -d " \n"')"
t_fails "dev cannot modify the real wrapt binary" as_dev test -w /usr/local/lib/wrapt/bin/wrapt

# --- SDKs (/opt/wrapt/agent-driver) ------------------------------------------------------------------------
drv=/opt/wrapt/agent-driver
sdk_ver() { docker exec "$c" jq -r .version "$drv/node_modules/$1/package.json"; }
t_eq "@openai/codex-sdk $(want agents.codex_sdk)" "$(want agents.codex_sdk)" "$(sdk_ver @openai/codex-sdk)"
t_eq "image.json records the Codex SDK" "$(want agents.codex_sdk)" "$(img tools.codex_sdk)"
t_eq "the driver package.json pins the Codex SDK exactly and holds no Claude SDK" "$(want agents.codex_sdk)|null" \
  "$(docker exec "$c" jq -r '.dependencies["@openai/codex-sdk"] + "|" + (.dependencies["@anthropic-ai/claude-agent-sdk"] // "null")' "$drv/package.json")"
t_check "package-lock.json is present" docker exec "$c" test -s "$drv/package-lock.json"
t_check "the Codex SDK imports under Node 24 (as dev)" dev_sh "cd $drv && node --input-type=module -e 'await import(\"@openai/codex-sdk\")'"
t_eq "no platform binaries of the Codex SDK (optional dependencies omitted)" "0" \
  "$(docker exec "$c" sh -c "ls -d $drv/node_modules/@openai/codex-linux-* 2>/dev/null | wc -l")"
t_eq "the driver tree holds no Claude SDK" "0" "$(docker exec "$c" sh -c "ls -d $drv/node_modules/@anthropic-ai 2>/dev/null | wc -l")"
if [ "$has_claude" = 1 ]; then
  sdk=/opt/wrapt/agent-sdk
  claude_sdk_ver() { docker exec "$c" jq -r .version "$sdk/node_modules/@anthropic-ai/claude-agent-sdk/package.json"; }
  t_eq "@anthropic-ai/claude-agent-sdk $sdk_ver_want (in $sdk)" "$sdk_ver_want" "$(claude_sdk_ver)"
  t_eq "image.json records the Claude Agent SDK" "$sdk_ver_want" "$(img tools.claude_agent_sdk)"
  t_eq "$sdk package.json pins the SDK exactly" "$sdk_ver_want" "$(docker exec "$c" jq -r '.dependencies["@anthropic-ai/claude-agent-sdk"]' "$sdk/package.json")"
  t_check "$sdk package-lock.json is present" docker exec "$c" test -s "$sdk/package-lock.json"
  t_eq "SDK 0.3.N corresponds to Claude Code 2.1.N" "2.1.$(claude_sdk_ver | cut -d. -f3)" "$(img tools.claude_code | cut -d. -f1-3)"
  t_check "the Claude SDK imports under Node 24 (as dev)" dev_sh "cd $sdk && node --input-type=module -e 'await import(\"@anthropic-ai/claude-agent-sdk\")'"
  t_eq "no platform binaries of the Claude SDK (optional dependencies omitted)" "0" \
    "$(docker exec "$c" sh -c "ls -d $sdk/node_modules/@anthropic-ai/claude-agent-sdk-* 2>/dev/null | wc -l")"
  t_eq "$sdk is root-owned and not writable by dev" "root:root" "$(docker exec "$c" stat -c '%U:%G' "$sdk" "$sdk/node_modules" "$sdk/package.json" | sort -u | paste -sd, -)"
  t_fails "dev cannot write into $sdk" as_dev sh -c "touch $sdk/.w"
else
  t_check "no /opt/wrapt/agent-sdk without the fragment" docker exec "$c" test ! -e /opt/wrapt/agent-sdk
fi
t_eq "$drv is root-owned and not writable by dev" "root:root" "$(docker exec "$c" stat -c '%U:%G' "$drv" "$drv/node_modules" "$drv/package.json" | sort -u | paste -sd, -)"
t_fails "dev cannot write into $drv" as_dev sh -c "touch $drv/.w"
t_eq "/opt/wrapt itself is root-owned" "root:root" "$(docker exec "$c" stat -c '%U:%G' /opt/wrapt)"
t_fails "dev cannot create files in /opt/wrapt" as_dev sh -c 'touch /opt/wrapt/.w'
t_eq "dev owns the Playwright install and browsers" "dev dev" "$(docker exec "$c" stat -c '%U' /opt/wrapt/playwright /opt/wrapt/ms-playwright | paste -sd' ' -)"

# Runtime type stripping must resolve the driver's .ts imports, without build tools in the image.
for source in main protocol claude codex opencode acp events log queue; do
  t_check "driver src/$source.ts is installed" docker exec "$c" test -s "$drv/src/$source.ts"
done
t_check "driver protocol imports under Node 24 as dev" dev_sh "node --input-type=module -e 'await import(\"$drv/src/protocol.ts\")'"
t_eq "driver sources are root-owned" "root:root" "$(docker exec "$c" sh -c "find $drv/src -printf '%u:%g\\n' | sort -u")"
t_eq "driver sources are not writable by dev" "" "$(as_dev find "$drv/src" -writable)"
t_check "typescript is omitted from the runtime install" docker exec "$c" sh -c "! test -e $drv/node_modules/typescript"
t_check "driver tests are excluded from the build context" docker exec "$c" sh -c "! test -e /usr/local/lib/wrapt/agent-driver/test"

# --- no auto-updaters --------------------------------------------------------------------------------------------
t_eq "DISABLE_AUTOUPDATER=1 for dev" "1" "$(as_dev printenv DISABLE_AUTOUPDATER)"
t_eq "OPENCODE_DISABLE_AUTOUPDATE=1 for dev" "1" "$(as_dev printenv OPENCODE_DISABLE_AUTOUPDATE)"
t_eq "OpenCode's system config is root-owned and never shares sessions" "root:root 644 disabled" \
  "$(docker exec "$c" sh -c "stat -c '%U:%G %a' /etc/opencode/opencode.json; jq -r .share /etc/opencode/opencode.json" | paste -sd' ' -)"
t_fails "dev cannot modify /etc/opencode/opencode.json" as_dev sh -c 'test -w /etc/opencode/opencode.json'

# --- the managed skill directories ------------------------------------------------------------------------------------
for root in /etc/claude-code/.claude/skills /etc/codex/skills; do
  t_eq "nothing under $root is writable by dev" "" "$(docker exec -u dev "$c" find "$root" -writable | head -5)"
  t_eq "everything under $root is owned by root" "root:root" "$(docker exec "$c" sh -c "find $root -printf '%u:%g\n' | sort -u | paste -sd,")"
done
t_eq "no skills copied to the dev home or root's" "0" "$(docker exec "$c" sh -c 'ls -d /data/home/.claude/skills /root/.claude /root/.agents 2>/dev/null | wc -l')"
# Codex finds skills in ~/.agents/skills: wrapt-data-init links each skill of /etc/codex/skills there (u-31); nothing else is in it.
t_eq "~/.agents/skills holds only links into /etc/codex/skills" "0" "$(docker exec "$c" sh -c 'for f in /data/home/.agents/skills/*; do case "$(readlink "$f")" in /etc/codex/skills/*) ;; *) echo "$f";; esac; done | wc -l')"

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
