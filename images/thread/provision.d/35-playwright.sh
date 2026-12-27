#!/usr/bin/env bash
# 35-playwright: the pinned playwright npm package (Apache-2.0, with Node 24 from mise) in /opt/wrapt/playwright, and the
# empty, dev-owned PLAYWRIGHT_BROWSERS_PATH (/opt/wrapt/ms-playwright). No browser is installed here (OS1c-4, ADR-0114):
# Chromium, its headless shell, Playwright's ffmpeg build and the browsers' OS libraries come from the optional layer
# layers/browsers/, which downloads them from Playwright's own servers.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"
export DEBIAN_FRONTEND=noninteractive

pv="$(version playwright.version)"
prefix=/opt/wrapt/playwright
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export npm_config_cache="$work/npm" npm_config_update_notifier=false npm_config_audit=false npm_config_fund=false

install -d -m 0755 "$prefix" "$PLAYWRIGHT_BROWSERS_PATH"
npm install --prefix "$prefix" --save-exact "playwright@${pv}"
ln -sfn "$prefix/node_modules/.bin/playwright" /usr/local/bin/playwright
[ "$(playwright --version)" = "Version ${pv}" ] || die "playwright --version is $(playwright --version)"

env_base_set PLAYWRIGHT_BROWSERS_PATH "$PLAYWRIGHT_BROWSERS_PATH"

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 35-playwright '{tools: {playwright: $pw}}' \
  --arg pw "$(playwright --version | awk '{print $2}')"

# /opt/wrapt itself and the other things under it (agent-driver, from 40-agents.sh) are root-owned;
# dev owns only what it writes at run time: the Playwright install and the browsers directory.
chown root:root /opt/wrapt
chmod 0755 /opt/wrapt
chown -R dev:dev "$prefix" "$PLAYWRIGHT_BROWSERS_PATH"
rm -rf /root/.cache /root/.npm
log finished
