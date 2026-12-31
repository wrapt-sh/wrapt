/**
 * Time and size of a release build, without plugins, with Tasks loaded by the page, and with Tasks
 * in the build: for a new visitor, and again with the files in the browser. The builds take turns, a
 * minute for each line and speed. Not a gate: it prints a table.
 *
 *   pnpm visual:build:plugins --release && node visual/plugins/measure.ts [seconds]
 */
import { chromium, type Browser } from '@playwright/test';
import { installedPlugins, startMockWrapt } from './mock-wrapt.ts';

const seconds = Number(process.argv[2] ?? '60');

/** A computer next to the server; and a phone on a mobile network (4 times slower, 10 Mbit/s). */
const SPEEDS = {
  desk: undefined,
  phone: { cpu: 4, latency: 40, bytesPerSecond: (10 * 1024 * 1024) / 8 },
} as const;

const [tasks] = installedPlugins();
if (!tasks) throw new Error('Tasks is not built: pnpm visual:build:plugins --release');
/** Without `web` its screens are those in the build. */
const tasksInBuild = { id: tasks.id, name: tasks.name, version: tasks.version };

const CASES = [
  { name: 'Home, no plugin', path: '/', build: 'run-time', plugins: [], ready: 'main h1, main h2' },
  {
    name: 'Home, Tasks at run time',
    path: '/',
    build: 'run-time',
    plugins: [tasks],
    ready: 'main h1, main h2',
  },
  {
    name: 'Home, Tasks in the build',
    path: '/',
    build: 'built-in',
    plugins: [tasksInBuild],
    ready: 'main h1, main h2',
  },
  {
    name: 'Task list at run time',
    path: '/tasks?view=list',
    build: 'run-time',
    plugins: [tasks],
    ready: 'main [role="row"]:nth-child(3)',
  },
  {
    name: 'Task list in the build',
    path: '/tasks?view=list',
    build: 'built-in',
    plugins: [tasksInBuild],
    ready: 'main [role="row"]:nth-child(3)',
  },
];

interface Load {
  ready: number;
  again: number;
  files: number;
  bytes: number;
}

async function load(
  browser: Browser,
  url: string,
  selector: string,
  speed: keyof typeof SPEEDS,
): Promise<Load> {
  // The service worker would fetch the whole app in the background.
  const context = await browser.newContext({
    viewport: { width: 1440, height: 900 },
    serviceWorkers: 'block',
  });
  const page = await context.newPage();
  const slow = SPEEDS[speed];
  if (slow) {
    const session = await context.newCDPSession(page);
    await session.send('Emulation.setCPUThrottlingRate', { rate: slow.cpu });
    await session.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: slow.latency,
      downloadThroughput: slow.bytesPerSecond,
      uploadThroughput: slow.bytesPerSecond,
    });
  }
  // As text: this file is compiled without the types of a page.
  await page.addInitScript({
    content: `(function look() {
      if (document.querySelector(${JSON.stringify(selector)})) performance.mark('ready');
      else requestAnimationFrame(look);
    })();`,
  });
  const visit = async () => {
    await page.goto(url, { waitUntil: 'commit' });
    await page.waitForSelector(selector, { state: 'attached' });
    return page.evaluate<Omit<Load, 'again'>>(`(() => {
    const ready = performance.getEntriesByName('ready')[0]?.startTime ?? performance.now();
    const files = performance.getEntriesByType('resource')
      .filter((entry) => entry.responseEnd <= ready && !entry.name.includes('/api/'));
    const bytes = files.reduce((sum, entry) => sum + entry.encodedBodySize, 0);
    return { ready, files: files.length, bytes };
  })()`);
  };
  const first = await visit();
  const { ready: again } = await visit();
  await context.close();
  return { ...first, again };
}

const middle = (values: number[]): number => {
  const sorted = values.toSorted((a, b) => a - b);
  return sorted[Math.floor(sorted.length / 2)] ?? Number.NaN;
};

const wrapt = await startMockWrapt();
const browser = await chromium.launch({
  // See `playwright.visual.config.ts`.
  args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'],
});
for (const speed of Object.keys(SPEEDS) as (keyof typeof SPEEDS)[]) {
  const loads = new Map<string, Load[]>(CASES.map(({ name }) => [name, []]));
  const end = performance.now() + seconds * 1000 * CASES.length;
  while (performance.now() < end) {
    for (const { name, path, build, plugins, ready } of CASES) {
      wrapt.serve(build);
      wrapt.install(plugins);
      loads.get(name)?.push(await load(browser, `${wrapt.url}${path}`, ready, speed));
    }
  }
  console.table(
    Object.fromEntries(
      [...loads].map(([name, all]) => [
        name,
        {
          'ready, ms': Math.round(middle(all.map((one) => one.ready))),
          'again, ms': Math.round(middle(all.map((one) => one.again))),
          files: middle(all.map((one) => one.files)),
          'KB packed': Math.round(middle(all.map((one) => one.bytes)) / 1024),
          loads: all.length,
        },
      ]),
    ),
  );
  console.log(speed);
}
await browser.close();
await wrapt.close();
