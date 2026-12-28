import { defineConfig, devices } from '@playwright/test';

/**
 * The setups of Web and Product analytics on a server that has the analytics parts (ADR-0133).
 * `dev/e2e-analytics.sh` starts the server with its collector, a database of its own and Vite, then
 * runs this. One worker, no retries.
 */
export default defineConfig({
  testDir: 'e2e-analytics',
  testMatch: '*.journey.ts',
  outputDir: 'test-results/analytics-artifacts',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  forbidOnly: process.env.CI !== undefined,
  globalSetup: './e2e/global-setup.ts',
  reporter: [['list'], ['html', { outputFolder: 'playwright-report/analytics', open: 'never' }]],
  use: {
    baseURL: process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15175',
    locale: 'en-US',
    timezoneId: 'Europe/Berlin',
    trace: 'retain-on-failure',
    // As in playwright.config.ts: bundled Chromium crashes the page on on-device speech.
    launchOptions: { args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'] },
  },
  expect: { timeout: 15_000 },
  timeout: 120_000,
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
});
