import { wraptEslint } from './eslint.js';

export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['node_modules'],
});
