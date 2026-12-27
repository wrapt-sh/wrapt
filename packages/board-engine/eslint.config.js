import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['dist', 'coverage', 'reports', 'fixtures'],
  extra: [
    {
      files: ['**/*.ts'],
      rules: {
        '@typescript-eslint/restrict-template-expressions': ['error', { allowNumber: true }],
      },
    },
  ],
});
