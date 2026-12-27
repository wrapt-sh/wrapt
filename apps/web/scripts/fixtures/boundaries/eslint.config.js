import { wraptEslint } from '@wrapt/config/eslint';
import { boundaryRules } from '../../../eslint.boundaries.js';

// Same preset and boundary rules as the app, rooted at the fixture tree.
// packages/ui is linted with eslint.ui.config.js (the allowBaseUi opt-out), like the real package.
export default wraptEslint({
  tsconfigRootDir: import.meta.dirname,
  ignores: ['packages/ui/**'],
  extra: boundaryRules,
});
