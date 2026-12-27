import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['dist', 'coverage', 'reports', 'storybook-static', 'fixtures'],
});
