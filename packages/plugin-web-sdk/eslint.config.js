import { wraptEslint } from '@wrapt/config/eslint';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  // `examples/` imports the packed SDK, whose types are not here.
  ignores: ['dist', 'examples', 'coverage', 'reports'],
});
