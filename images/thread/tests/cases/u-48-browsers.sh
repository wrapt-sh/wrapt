#!/usr/bin/env bash
# u-48-browsers: Playwright's Chromium, headless shell and ffmpeg are the optional browsers layer (layers/browsers,
# OS1c-4, ADR-0114), not part of the base image. The expected mode comes from the caller, never from the image:
#   WRAPT_EXPECT_BROWSERS=absent   an image without the layer (CI canary-base, and the base with the agents added on
#                                  somebody's machine): no browser, no browser metadata, no browser notice; the
#                                  playwright package is there; no Claude Code and no Claude SDK unless its layer is
#                                  there (the OS1c-2 check; u-47 with WRAPT_EXPECT_LAYERS=none says there is none)
#   WRAPT_EXPECT_BROWSERS=present  an image built with the layer (the default; unset means this): the browsers, their
#                                  metadata and their notices are in place, dev-owned
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

mode="${WRAPT_EXPECT_BROWSERS:-present}"
case "$mode" in absent | present) ;; *) t_fail "WRAPT_EXPECT_BROWSERS is '$mode' (absent or present)"; t_done ;; esac
c="$(u_start browsers48 --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
doc=/usr/share/doc/wrapt
pw=/opt/wrapt/ms-playwright
want="$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version playwright.version')"

t_eq "the playwright package is in the image ($want)" "Version $want" "$(dev_exec "$c" playwright --version)"
t_eq "PLAYWRIGHT_BROWSERS_PATH" "$pw" "$(dev_exec "$c" printenv PLAYWRIGHT_BROWSERS_PATH)"
t_check "COMPONENTS.md lists the playwright package" docker exec "$c" grep -q '^- Id: playwright$' "$doc/COMPONENTS.md"

if [ "$mode" = absent ]; then
  t_check "the browsers directory exists, empty" docker exec "$c" sh -c "test -d $pw && [ -z \"\$(ls -A $pw)\" ]"
  t_check "no Chromium, headless shell or ffmpeg directory under $pw" docker exec "$c" sh -c "! ls -d $pw/chromium-* $pw/chromium_headless_shell-* $pw/ffmpeg-* >/dev/null 2>&1"
  t_check "no browser binary anywhere under /opt/wrapt" docker exec "$c" sh -c '! find /opt/wrapt /usr/local /opt/mise /home /data -type f \( -name chrome -o -name headless_shell -o -name "ffmpeg-linux*" -o -name chrome-headless-shell \) 2>/dev/null | grep -q .'
  t_check "image.json records no Chromium" docker exec "$c" jq -e '.tools | has("chromium") | not' /etc/wrapt/image.json
  t_check "the browsers layer fragment is not recorded" docker exec "$c" test ! -e /etc/wrapt/image.d/50-browsers.json
  t_check "COMPONENTS.md has no Chromium or ffmpeg entry" docker exec "$c" sh -c "! grep -q -i -E '^- Id: playwright-(chromium|ffmpeg)$|^## Playwright (Chromium|ffmpeg)' $doc/COMPONENTS.md"
  t_check "no Chromium or ffmpeg licence text in the notices" docker exec "$c" sh -c "! test -e $doc/components/playwright-chromium && ! test -e $doc/components/playwright-ffmpeg"
  # OS1c-2: nothing proprietary in the base either.
  if ! image_has_tool claude; then
    t_check "no claude binary" docker exec "$c" sh -c '! command -v claude >/dev/null'
    t_check "no Claude Agent SDK" docker exec "$c" sh -c '! test -e /opt/wrapt/agent-sdk && ! find /opt/wrapt -path "*/@anthropic-ai/claude-agent-sdk*" -maxdepth 8 2>/dev/null | grep -q .'
  fi
else
  t_check "Chromium is installed under $pw" docker exec "$c" sh -c "ls -d $pw/chromium-* >/dev/null"
  t_check "the ffmpeg build is installed under $pw" docker exec "$c" sh -c "ls -d $pw/ffmpeg-* >/dev/null"
  t_eq "dev owns the browsers" "dev" "$(docker exec "$c" stat -c '%U' "$pw/$(docker exec "$c" sh -c "ls $pw | grep -m1 '^chromium-'")")"
  t_check "image.json records the Chromium version" docker exec "$c" jq -e '.tools.chromium | test("^[0-9]+\\.")' /etc/wrapt/image.json
  t_check "COMPONENTS.md lists Chromium and ffmpeg" docker exec "$c" sh -c "grep -q '^- Id: playwright-chromium\$' $doc/COMPONENTS.md && grep -q '^- Id: playwright-ffmpeg\$' $doc/COMPONENTS.md"
  t_eq "COMPONENTS.md gives the Chromium entry the playwright pin" "- Version: $want" "$(docker exec "$c" sh -c "grep -A3 '^- Id: playwright-chromium\$' $doc/COMPONENTS.md | grep '^- Version:'")"
  t_check "the browsers' licence texts are installed" docker exec "$c" sh -c "test -s $doc/components/playwright-chromium/LICENSE && test -s $doc/components/playwright-ffmpeg/COPYING.LGPLv2.1"
fi

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
