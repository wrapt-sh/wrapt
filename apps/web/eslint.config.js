import { wraptEslint } from '@wrapt/config/eslint';
import { boundaryRules } from './eslint.boundaries.js';
import { dataRules } from './eslint.data.js';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: [
    'dist',
    'dist-core',
    'dist-visual',
    'dist-visual-core',
    // Built plugins (`visual:build:plugins`).
    'dist-plugins',
    'dist-visual-plugins',
    'coverage',
    'reports',
    // Playwright output (the HTML report bundles minified scripts).
    'playwright-report',
    'test-results',
    'storybook-static',
    '.vitest-attachments',
    '**/*.gen.ts',
    'scripts/fixtures/**',
    // The vendored MSW service worker (`msw init`), kept identical to the installed package.
    'msw',
  ],
  extra: [...boundaryRules, ...dataRules],
});
