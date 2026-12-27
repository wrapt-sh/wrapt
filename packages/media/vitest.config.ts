import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';
import { playwright } from '@vitest/browser-playwright';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

const configDir = fileURLToPath(new URL('./.storybook', import.meta.url));
const STORY_DEPS = [
  'react',
  'react-dom',
  'react-dom/client',
  'react/jsx-dev-runtime',
  'lucide-react',
  '@xterm/xterm',
  '@xterm/addon-fit',
  '@xterm/addon-webgl',
  '@xterm/addon-web-links',
  '@xterm/addon-search',
  '@xterm/addon-unicode11',
  '@xterm/addon-serialize',
  'msw',
  'msw/ws',
  'msw/browser',
  'msw/experimental',
];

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
          environment: 'node',
          include: ['src/**/*.test.ts'],
          exclude: ['src/**/*.dom.test.ts', 'src/**/*.browser.test.tsx'],
        },
      },
      {
        test: {
          name: 'dom',
          environment: 'jsdom',
          include: ['src/**/*.dom.test.{ts,tsx}'],
          setupFiles: ['src/test/setup.ts'],
        },
      },
      {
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
