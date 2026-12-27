import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['dist', 'src/generated', 'coverage', 'reports'],
});
