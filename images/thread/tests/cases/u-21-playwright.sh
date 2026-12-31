#!/usr/bin/env bash
# u-21-playwright: the pinned Playwright and its Chromium work as dev with the network disabled. Chromium comes from the
# browsers layer (layers/browsers, OS1c-4): this case runs on images built with it (the default build),
# never on one without (WRAPT_EXPECT_BROWSERS=absent), which u-48 checks.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

[ "${WRAPT_EXPECT_BROWSERS:-present}" = present ] || t_skip "the image has no browsers (WRAPT_EXPECT_BROWSERS)"
c="$(u_start playwright --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

want="$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version playwright.version')"
t_eq "playwright $want (CLI, as dev)" "Version $want" "$(dev_exec "$c" playwright --version)"
t_eq "image.json records playwright" "$want" "$(docker exec "$c" jq -r .tools.playwright /etc/wrapt/image.json)"
t_check "image.json records the Chromium version" docker exec "$c" jq -e '.tools.chromium | test("^[0-9]+\\.")' /etc/wrapt/image.json
t_eq "PLAYWRIGHT_BROWSERS_PATH" "/opt/wrapt/ms-playwright" "$(dev_exec "$c" printenv PLAYWRIGHT_BROWSERS_PATH)"
t_check "Chromium is installed under PLAYWRIGHT_BROWSERS_PATH" docker exec "$c" sh -c 'ls -d /opt/wrapt/ms-playwright/chromium-* >/dev/null'
t_check "no browser cache in the dev home" docker exec "$c" sh -c '! test -e /data/home/.cache/ms-playwright'

script='
const { chromium } = require("/opt/wrapt/playwright/node_modules/playwright");
(async () => {
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  await page.goto("data:text/html,<title>offline</title><h1 id=x>hello from chromium</h1>");
  const text = await page.textContent("#x");
  const title = await page.title();
  const ua = await page.evaluate(() => navigator.userAgent);
  await browser.close();
  console.log(JSON.stringify({ text, title, headless: /HeadlessChrome/.test(ua) }));
})().catch((e) => { console.error(e); process.exit(1); });
'
out="$(docker exec -u dev -w /data/workspace "$c" node -e "$script" 2>&1)"
t_eq "headless Chromium renders a data: page offline" '{"text":"hello from chromium","title":"offline","headless":true}' "$(tail -1 <<<"$out")"
[ "$(tail -1 <<<"$out")" = '{"text":"hello from chromium","title":"offline","headless":true}' ] || printf '%s\n' "$out" | head -30

shot="$(docker exec -u dev -w /data/workspace "$c" node -e '
const { chromium } = require("/opt/wrapt/playwright/node_modules/playwright");
(async () => {
  const b = await chromium.launch();
  const p = await b.newPage();
  await p.setContent("<body style=\"background:#123\"><p>x</p></body>");
  await p.screenshot({ path: "/tmp/shot.png" });
  await b.close();
})();' 2>&1 && docker exec "$c" sh -c 'head -c 4 /tmp/shot.png | od -An -c | tr -d " "')"
t_eq "a screenshot is a PNG" '211PNG' "$(tail -1 <<<"$shot" | sed 's/\\//g' | cut -c1-6)"

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
