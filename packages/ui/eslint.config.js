import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: [
    'dist',
    'coverage',
    'reports',
    'storybook-static',
    '**/*.gen.css',
    'scripts/fixtures/**',
  ],
  // @base-ui/react and Tailwind are imported here, and only here (ADR-0022 Decision 4).
  allowBaseUi: true,
});
