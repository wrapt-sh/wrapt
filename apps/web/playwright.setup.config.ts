import { defineConfig, devices } from '@playwright/test';

/**
 * The first-run setup journey (plan OV1b E1). `dev/e2e-setup.sh` starts an empty, isolated server
 * and its own Vite, then runs this. No global setup: nobody is signed in, the journey creates the
 * local owner itself. One worker, no retries.
 */
export default defineConfig({
  testDir: 'e2e-setup',
  testMatch: '*.journey.ts',
  outputDir: 'test-results/setup-artifacts',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  forbidOnly: process.env.CI !== undefined,
  reporter: [['list'], ['html', { outputFolder: 'playwright-report-setup', open: 'never' }]],
  use: {
    baseURL: process.env.WRAPT_E2E_SETUP_BASE_URL ?? 'http://localhost:15174',
    locale: 'en-US',
    timezoneId: 'Europe/Berlin',
    trace: 'retain-on-failure',
    // As in playwright.config.ts: headless Chromium crashes on the check for dictation.
    launchOptions: { args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'] },
  },
  expect: { timeout: 15_000 },
  timeout: 240_000,
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
});
