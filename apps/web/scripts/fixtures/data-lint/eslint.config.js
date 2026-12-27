import { wraptEslint } from '@wrapt/config/eslint';
import { dataRules } from '../../../eslint.data.js';

// Same preset and data rules as the app, rooted at the fixture tree.
export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  extra: dataRules,
});
