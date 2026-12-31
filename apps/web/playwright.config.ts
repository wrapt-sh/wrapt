import { defineConfig, devices } from '@playwright/test';

/**
 * With `WRAPT_E2E_CORE=1` the web app and the server have no plugins: the journeys that need none
 * run, and the ones of the core alone (`core.spec.ts`).
 */
const core = process.env.WRAPT_E2E_CORE === '1';
const CORE_ONLY = 'core.spec.ts';

/**
 * End-to-end journeys against the seeded backend (plan KR10b D20). `dev/e2e.sh` starts the server,
 * the worker and the Vite dev server, then runs this. Chromium only, one worker and no retries:
 * the journeys share one database and a flaky gate would hide real regressions.
 */
export default defineConfig({
  testDir: 'e2e',
  ...(core
    ? { testMatch: [CORE_ONLY, 'review.spec.ts', 'sessions.spec.ts', 'admin-threads.spec.ts'] }
    : { testIgnore: CORE_ONLY }),
  outputDir: 'test-results/artifacts',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  forbidOnly: process.env.CI !== undefined,
  globalSetup: './e2e/global-setup.ts',
  reporter: [['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]],
  use: {
    baseURL: process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173',
    locale: 'en-US',
    timezoneId: 'Europe/Berlin',
    trace: 'retain-on-failure',
    // Playwright's bundled headless Chromium crashes the page on `SpeechRecognition.available()`;
    // this removes the on-device members, so dictation's check (ADR-0127) hides the button. Same
    // flag as the Vitest browser projects (vitest.config.ts).
    launchOptions: { args: ['--disable-blink-features=OnDeviceWebSpeechAvailable'] },
  },
  expect: { timeout: 10_000 },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
});
