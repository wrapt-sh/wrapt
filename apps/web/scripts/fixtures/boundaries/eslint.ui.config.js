import { wraptEslint } from '@wrapt/config/eslint';

// Mirrors packages/ui/eslint.config.js.
export default wraptEslint({ tsconfigRootDir: import.meta.dirname, allowBaseUi: true });
