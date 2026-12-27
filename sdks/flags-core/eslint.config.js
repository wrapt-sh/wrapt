import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['dist', 'vendor', 'coverage', 'reports', 'test-results', 'playwright-report'],
  extra: [
    {
      files: ['**/*.ts'],
      rules: {
        '@typescript-eslint/restrict-template-expressions': ['error', { allowNumber: true }],
      },
    },
  ],
});
