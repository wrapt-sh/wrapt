import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';
import { playwright } from '@vitest/browser-playwright';
import { fileURLToPath } from 'node:url';
import { defineConfig, mergeConfig } from 'vitest/config';
import viteConfigFor, { CORE_ALIASES } from './vite.config.ts';

const viteConfig = viteConfigFor({ mode: 'test', command: 'serve' });

const configDir = fileURLToPath(new URL('./.storybook', import.meta.url));

/**
 * Playwright's bundled headless Chromium crashes the page on `SpeechRecognition.available()`
 * (Chromium 156; full Chromium and Chrome answer). The flag removes the on-device members, so the
 * composer's dictation check (ADR-0127) hides the button instead of crashing the run. A test that
 * needs dictation installs a fake recognizer.
 */
const NO_ON_DEVICE_SPEECH = '--disable-blink-features=OnDeviceWebSpeechAvailable';

/** A fresh object per project: Vitest writes the instance name into it. */
const browser = () => ({
  enabled: true,
  headless: true,
  // A failed run leaves no __screenshots__ directories behind.
  screenshotFailures: false,
  provider: playwright({ launchOptions: { args: [NO_ON_DEVICE_SPEECH] } }),
  // Desktop size: Vitest's default 414 px would put every journey in the phone layout (OS3e).
  // Phone tests set their own viewport (`page.viewport(390, 844)`) or `mockPhone()`.
  viewport: { width: 1440, height: 900 },
  instances: [{ browser: 'chromium' as const }],
});

/** Dependencies the browser projects import, pre-bundled so Vite does not re-optimize (and reload) mid-run. */
const BROWSER_DEPS = [
  'react/jsx-dev-runtime',
  'lucide-react',
  // The mock worker is imported dynamically by boot in `mock` mode (journey tests).
  'msw',
  'msw/browser',
  // The lazy help sheet imports these on first use; without pre-bundling Vite reloads mid-run.
  ...['dialog', 'switch'].map((part) => `@wrapt/ui > @base-ui/react/${part}`),
  // The palette's virtualised list (inside the Command primitives) loads with the palette chunk.
  '@wrapt/ui > @tanstack/react-virtual',
  // Tasks mounts these lazy packages during the keyboard and creation journeys.
  '@wrapt/ui > @dnd-kit/core',
  '@wrapt/ui > @dnd-kit/sortable',
  '@wrapt/ui > @dnd-kit/utilities',
  '@tanstack/react-virtual',
  'fractional-indexing',
  ...[
    '@tiptap/core',
    '@tiptap/react',
    '@tiptap/extensions',
    '@tiptap/pm/model',
    '@tiptap/pm/state',
    '@tiptap/pm/view',
    'marked',
    'yjs',
    'y-protocols/awareness',
    ...[
      'blockquote',
      'bold',
      'code-block',
      'code',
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
      'table',
      'table/cell',
      'table/header',
      'table/row',
      'text',
      'underline',
      'unique-id',
    ].map((extension) => `@tiptap/extension-${extension}`),
  ].map((dependency) => `@wrapt/editor > ${dependency}`),
  // ProseDiff's word diff loads with the lazy review chunk (UI3b).
  '@wrapt/ui > diff',
];

/** One Vitest project per theme over the same stories; each applies its theme through .storybook/vitest.setup.ts. */
function storyProject(theme: 'light' | 'dark') {
  return {
    // The app's vite.config.ts supplies React, Tailwind and the `@` alias.
    extends: true as const,
    plugins: [storybookTest({ configDir })],
    define: { __STORY_THEME__: JSON.stringify(theme) },
    optimizeDeps: { include: BROWSER_DEPS },
    test: {
      name: `stories-${theme}`,
      browser: browser(),
      setupFiles: ['.storybook/vitest.setup.ts'],
      // Longer than the setup file's wait, so a miss names what was missing.
      testTimeout: 30_000,
    },
  };
}

export default mergeConfig(
  viteConfig,
  defineConfig({
    test: {
      reporters: ['default', ['junit', { outputFile: 'reports/junit.xml' }]],
      projects: [
        {
          extends: true,
          test: {
            name: 'node',
            environment: 'node',
            include: ['scripts/**/*.test.ts'],
            exclude: ['scripts/fixtures/**'],
          },
        },
        {
          extends: true,
          test: {
            name: 'dom',
            environment: 'jsdom',
            include: ['src/**/*.test.{ts,tsx}'],
            // Journey tests run in Chromium (the `browser` project), never in jsdom.
            exclude: ['src/**/*.browser.test.tsx', 'src/**/*.core.test.tsx'],
            setupFiles: ['src/test/setup.ts'],
          },
        },
        {
          extends: true,
          // A Wrapt without plugins, as `build:core` builds it, against the mock server of one.
          define: { __WRAPT_CORE__: 'true' },
          resolve: { alias: CORE_ALIASES },
          test: {
            name: 'core',
            environment: 'jsdom',
            include: ['src/**/*.core.test.tsx'],
            globalSetup: ['scripts/core-global-setup.ts'],
            setupFiles: ['src/test/setup.ts'],
          },
        },
        {
          extends: true,
          // The MSW service worker script (plan D16) is served from the app's `msw/` folder.
          publicDir: 'msw',
          optimizeDeps: { include: BROWSER_DEPS },
          test: {
            name: 'browser',
            include: ['src/**/*.browser.test.tsx'],
            browser: browser(),
            setupFiles: ['src/test/setup.browser.ts'],
            // Longer than a few of the setup file's waits, so a miss names what was missing.
            testTimeout: 60_000,
            // The journeys run after the story projects, not beside them. Each browser project
            // runs one file per spare core, so on a 2-core CI runner a journey shared it with a
            // light and a dark story file, ran two to three times slower and missed its waits
            // (LOOP-FR-01, SHL-FR-60, SHL-FR-32 and the composer journeys on main, 2026-10-29).
            sequence: { groupOrder: 1 },
          },
        },
        storyProject('light'),
        storyProject('dark'),
      ],
    },
  }),
);
