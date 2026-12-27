import { defineConfig, devices } from '@playwright/test';

/**
 * Browser matrix of the flags module (DT9): Chromium, Firefox and WebKit
 * against the prebuilt `dist/` (run `pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/flags-web build` first). CI runs all
 * three inside mcr.microsoft.com/playwright:v1.64.1-noble; locally only Chromium is installed.
 */
const ci = process.env.CI !== undefined && process.env.CI !== '';

export default defineConfig({
  testDir: 'test/browser',
  outputDir: 'test-results',
  fullyParallel: false,
  workers: ci ? 2 : 1,
  retries: 0, // a browser difference is fixed or skipped with a documented reason, never retried
  forbidOnly: ci,
  reporter: [['list'], ['html', { outputFolder: 'playwright-report', open: 'never' }]],
  timeout: 30_000,
  expect: { timeout: 10_000 },
  use: { locale: 'en-US', trace: 'retain-on-failure' },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'firefox', use: { ...devices['Desktop Firefox'] } },
    { name: 'webkit', use: { ...devices['Desktop Safari'] } },
  ],
});
