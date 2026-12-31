import { defineConfig } from '@playwright/test';

const port = Number(process.env.WRAPT_VISUAL_PORT ?? '4710') + 2;
const at = (n: number) => `http://127.0.0.1:${String(n)}`;

/**
 * Plugins that the page loads, against the same screens in the build (`visual/plugins/`). The two
 * are drawn by the same browser and compared with each other, so it runs on any computer:
 * `pnpm visual:build:plugins && pnpm visual:plugins`.
 */
export default defineConfig({
  testDir: 'visual/plugins',
  testMatch: '*.visual.ts',
  outputDir: 'test-results/plugins',
  fullyParallel: true,
  ...(process.env.CI === undefined ? {} : { workers: 1 }),
  timeout: 60_000,
  forbidOnly: process.env.CI !== undefined,
  reporter: [['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]],
  expect: { timeout: 10_000 },
  use: {
    baseURL: at(port),
    browserName: 'chromium',
    viewport: { width: 1440, height: 900 },
    locale: 'en-US',
    timezoneId: 'Europe/Berlin',
    trace: 'retain-on-failure',
    launchOptions: {
      args: [
        // See `playwright.visual.config.ts`.
        '--disable-blink-features=OnDeviceWebSpeechAvailable',
        // Without it a page drawn twice differs in a few pixels at the edges of letters.
        '--disable-partial-raster',
      ],
    },
  },
  webServer: ['plugins/run-time', 'plugins/built-in'].map((build, i) => ({
    command: `node visual/serve.ts ${build}`,
    url: at(port + i),
    cwd: import.meta.dirname,
    reuseExistingServer: false,
  })),
});
