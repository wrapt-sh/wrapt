#!/usr/bin/env bash
# Browsers layer hook (OS1c-4, ADR-0114), run by provision.d/50-harness-tools.sh as root after the base's playwright
# package (35-playwright.sh) is in place. `playwright install --with-deps chromium` installs the browsers' OS libraries
# and fonts through apt (Ubuntu packages) and downloads Playwright's Chromium, its headless shell and its ffmpeg build
# from Playwright's own servers into PLAYWRIGHT_BROWSERS_PATH. The project does not redistribute them: a published
# base image is built without this layer. The browsers are dev-owned, like the rest of the Playwright install.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../../lib/common.sh
source "$(dirname "$here")/../lib/common.sh"
export DEBIAN_FRONTEND=noninteractive

pv="$(version playwright.version)"
prefix=/opt/wrapt/playwright
[ "$(playwright --version)" = "Version ${pv}" ] || die "playwright --version is $(playwright --version)"

install -d -m 0755 "$PLAYWRIGHT_BROWSERS_PATH"
# --with-deps runs apt-get (update, then install of the browser's OS libraries and fonts).
apt_retry "$prefix/node_modules/.bin/playwright" install --with-deps chromium
apt_clean

chown -R dev:dev "$PLAYWRIGHT_BROWSERS_PATH"
ls -d "$PLAYWRIGHT_BROWSERS_PATH"/chromium-* >/dev/null || die "no Chromium under $PLAYWRIGHT_BROWSERS_PATH"

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 50-browsers '{tools: {chromium: $chromium}}' \
  --arg chromium "$(jq -r '.browsers[] | select(.name == "chromium") | .browserVersion' "$prefix/node_modules/playwright-core/browsers.json")"

rm -rf /root/.cache /root/.npm
log finished
