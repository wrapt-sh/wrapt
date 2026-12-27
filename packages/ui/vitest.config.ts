import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';
import { playwright } from '@vitest/browser-playwright';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

const configDir = fileURLToPath(new URL('./.storybook', import.meta.url));

/** Dependencies the stories import, pre-bundled so Vite does not re-optimize (and reload) mid-run. */
const STORY_DEPS = [
  'react/jsx-dev-runtime',
  'class-variance-authority',
  'lucide-react',
  'diff',
  '@tanstack/react-virtual',
  '@pierre/diffs',
  '@pierre/diffs/react',
  ...[
    'button',
    'input',
    'tabs',
    'tooltip',
    'popover',
    'select',
    'combobox',
    'switch',
    'menu',
    'dialog',
    'drawer',
    'toast',
    'use-render',
  ].map((part) => `@base-ui/react/${part}`),
];

/** One Vitest project per theme over the same stories; each applies its theme through .storybook/vitest.setup.ts. */
function storyProject(theme: 'light' | 'dark') {
  return {
    plugins: [storybookTest({ configDir })],
    define: { __STORY_THEME__: JSON.stringify(theme) },
    optimizeDeps: { include: STORY_DEPS },
    test: {
      name: `stories-${theme}`,
      browser: {
        enabled: true,
        headless: true,
        // A failed run leaves no __screenshots__ directories behind.
        screenshotFailures: false,
        provider: playwright(),
        instances: [{ browser: 'chromium' as const }],
      },
      setupFiles: ['.storybook/vitest.setup.ts'],
    },
  };
}

export default defineConfig({
  test: {
    reporters: ['default', ['junit', { outputFile: 'reports/junit.xml' }]],
    projects: [
      {
        test: {
          name: 'unit',
          // `?raw` imports of tokens.css must return the text, not an empty stub.
          css: { include: [/\.css(\?.*)?$/] },
          environment: 'node',
          include: ['scripts/**/*.test.ts', 'src/tokens/**/*.test.ts'],
          exclude: ['scripts/fixtures/**'],
        },
      },
      {
        test: {
          name: 'dom',
          environment: 'jsdom',
          include: ['src/**/*.test.{ts,tsx}'],
          exclude: ['src/tokens/**', 'src/**/*.browser.test.tsx'],
          setupFiles: ['src/test/setup.ts'],
        },
      },
      {
        // Real Chromium without Storybook: tests that need a real viewport (media queries).
        plugins: [tailwindcss()],
        esbuild: { jsx: 'automatic' as const },
        optimizeDeps: { include: STORY_DEPS },
        test: {
          name: 'browser',
          include: ['src/**/*.browser.test.tsx'],
          setupFiles: ['src/test/setup.browser.ts'],
          browser: {
            enabled: true,
            headless: true,
            screenshotFailures: false,
            provider: playwright(),
            instances: [{ browser: 'chromium' as const }],
          },
        },
      },
      storyProject('light'),
      storyProject('dark'),
    ],
  },
});
