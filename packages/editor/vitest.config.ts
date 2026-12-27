import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';
import { playwright } from '@vitest/browser-playwright';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

const configDir = fileURLToPath(new URL('./.storybook', import.meta.url));

/** Dependencies the stories import, pre-bundled so Vite does not re-optimize (and reload) mid-run. */
const STORY_DEPS = [
  'react',
  'react-dom',
  'react-dom/client',
  'react/jsx-dev-runtime',
  'lucide-react',
  'marked',
  'yjs',
  'y-protocols/awareness',
  '@tiptap/core',
  '@tiptap/react',
  '@tiptap/extensions',
  '@tiptap/y-tiptap',
  '@tiptap/pm/state',
  '@tiptap/pm/model',
  '@tiptap/pm/view',
  '@tiptap/pm/transform',
  '@tiptap/pm/tables',
  ...[
    'blockquote',
    'bold',
    'code',
    'code-block',
    'collaboration',
    'collaboration-caret',
    'details',
    'document',
    'hard-break',
    'heading',
    'highlight',
    'horizontal-rule',
    'italic',
    'list',
    'paragraph',
    'strike',
    'text',
    'underline',
    'unique-id',
    'table/cell',
    'table/header',
    'table/row',
  ].map((name) => `@tiptap/extension-${name}`),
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
          environment: 'node',
          include: ['src/**/*.test.ts', 'scripts/**/*.test.ts'],
          exclude: ['src/**/*.dom.test.ts', 'src/react/**', 'src/**/*.browser.test.tsx'],
        },
      },
      {
        test: {
          name: 'dom',
          environment: 'jsdom',
          include: ['src/**/*.dom.test.{ts,tsx}', 'src/react/**/*.test.tsx'],
          exclude: ['src/**/*.browser.test.tsx'],
          setupFiles: ['src/test/setup.ts'],
        },
      },
      {
        // Real Chromium without Storybook: tests that need a real browser (selection, layout).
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
