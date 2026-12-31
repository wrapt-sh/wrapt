import { defineConfig } from '@playwright/test';

const port = Number(process.env.WRAPT_VISUAL_PORT ?? '4710');
const baseURL = `http://127.0.0.1:${String(port)}`;
/** The build without plugins (`visual/serve.ts core`), for `core.visual.ts`. */
const coreURL = `http://127.0.0.1:${String(port + 1)}`;
const CORE_SPEC = 'core.visual.ts';
/** Two builds against each other, without saved pictures: `playwright.plugins.config.ts`. */
const PLUGIN_SPECS = '**/visual/plugins/**';

/** UI4 D39: generate and compare baselines only in the pinned Linux Playwright image. */
export default defineConfig({
  testDir: 'visual',
  testMatch: '*.visual.ts',
  outputDir: 'test-results/visual',
  snapshotPathTemplate: '{testDir}/__baselines__/{testFilePath}/{arg}{ext}',
  // fullyParallel lets CI's --shard deal single tests rather than whole spec files, so the shards
  // take about the same time (by file they took 7-17 minutes). With workers: 1 one test runs
  // at a time and each test still gets its own page; no spec shares state between its tests.
  fullyParallel: true,
  workers: 1,
  retries: 0,
  timeout: 60_000,
  forbidOnly: process.env.CI !== undefined,
  reporter: [['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]],
  expect: {
    timeout: 10_000,
    toHaveScreenshot: {
      maxDiffPixels: 0,
      animations: 'disabled',
      caret: 'hide',
    },
  },
  use: {
    baseURL,
    viewport: { width: 1440, height: 900 },
    locale: 'en-US',
    timezoneId: 'Europe/Berlin',
    trace: 'retain-on-failure',
    // Playwright's bundled headless Chromium crashes the page on `SpeechRecognition.available()`;
    // this removes the on-device members, so dictation's check (ADR-0127) hides the button. Same
    // flag as the Vitest browser projects (vitest.config.ts).
    launchOptions: { args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'] },
  },
  projects: [
    { name: 'chromium', testIgnore: [CORE_SPEC, PLUGIN_SPECS], use: { browserName: 'chromium' } },
    { name: 'core', testMatch: CORE_SPEC, use: { browserName: 'chromium', baseURL: coreURL } },
  ],
  webServer: [
    { command: 'node visual/serve.ts', url: baseURL },
    { command: 'node visual/serve.ts core', url: coreURL },
  ].map((server) => ({ ...server, cwd: import.meta.dirname, reuseExistingServer: false })),
});
