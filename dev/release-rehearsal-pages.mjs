// The pages of a fresh installation in a real browser, for dev/release-rehearsal.sh, which starts it in
// a container of Playwright that shares the network of the stranger's computer.
//   node pages.mjs setup <picture>   the first page of a new server is its setup
//   node pages.mjs used <picture>    Home, a thread, a loop and the plugins, for the administrator;
//                                    `seen` has the session, the loop and the thread, one per line
import { readFileSync } from 'node:fs';
import { chromium } from 'playwright-core';

const base = 'http://localhost:8080';
const [what, picture] = process.argv.slice(2);
// Playwright's own Chromium crashes a page with a composer without this flag, see
// apps/web/playwright.config.ts.
const browser = await chromium.launch({
  args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
const page = await context.newPage();
const problems = [];
page.on('pageerror', (e) => problems.push(`an error in the page: ${e.message}`));
page.on('response', (r) => {
  // How the web app learns that nobody is signed in yet.
  if (what === 'setup' && r.status() === 401 && r.url() === `${base}/api/v1/bootstrap`) return;
  if (r.status() >= 400 && r.url().startsWith(base))
    problems.push(`${r.status()} for ${r.request().method()} ${r.url()}`);
});

async function look(name, path, text) {
  await page.goto(base + path);
  await page.getByText(text).first().waitFor({ timeout: 30_000 });
  await page.waitForLoadState('networkidle');
  await page.screenshot({ path: `${picture}-${name}.png` });
  console.log(`ok: ${path} shows "${text}"`);
}

try {
  if (what === 'setup') {
    await look('page', '/', 'Set up a new Wrapt');
  } else {
    const [session, loop, thread] = readFileSync('/pages/seen', 'utf8').split('\n').filter(Boolean);
    await context.addCookies([
      { name: 'wrapt_session', value: session, url: base, httpOnly: true },
    ]);
    await look('home', '/', 'pick up where you left off');
    await look('thread', `/threads/${thread}`, 'Say that the boot check ran.');
    await look('loop', `/loops/${loop}`, 'Boot check loop');
    await look('plugins', '/admin/plugins', 'No plugins installed');
  }
} catch (e) {
  await page.screenshot({ path: `${picture}-failed.png` }).catch(() => {});
  problems.push(`${page.url()}: ${e.message}`);
}
await browser.close();
for (const p of new Set(problems)) console.error(`FAIL: ${p}`);
process.exitCode = problems.length ? 1 : 0;
