import js from '@eslint/js';
import prettier from 'eslint-config-prettier';
import jsxA11y from 'eslint-plugin-jsx-a11y';
import reactHooks from 'eslint-plugin-react-hooks';
import globals from 'globals';
import tseslint from 'typescript-eslint';

/**
 * Flat-config factory shared by all workspace packages.
 * `allowBaseUi` (default false, "forbid") opts a package out of the rule that keeps
 * `@base-ui/*` and Tailwind imports out of `src/` (ADR-0022 Decision 4). Only `packages/ui`
 * sets it. Config files outside `src/` (vite.config.ts, .storybook/*) stay allowed.
 * @param {{ tsconfigRootDir: string, ignores?: string[], extra?: import('eslint').Linter.Config[], allowBaseUi?: boolean }} options
 * @returns {import('eslint').Linter.Config[]}
 */
export function wraptEslint({ tsconfigRootDir, ignores = [], extra = [], allowBaseUi = false }) {
  return tseslint.config(
    { ignores },
    js.configs.recommended,
    {
      files: ['**/*.{ts,tsx,mts,cts}'],
      extends: [tseslint.configs.strictTypeChecked],
      languageOptions: {
        parserOptions: { projectService: true, tsconfigRootDir },
      },
      rules: {
        // typescript-eslint 8.73 added this rule to `strictTypeChecked` in a minor release. It flags
        // Tiptap extensions built by `Node.create()`/`extend()` and test stubs. Adopting it is a
        // separate decision, not part of a dependency bump.
        '@typescript-eslint/no-unsafe-class-instance-assignment': 'off',
      },
    },
    {
      files: ['**/*.{ts,tsx,js,jsx}'],
      languageOptions: { globals: { ...globals.browser, ...globals.es2025 } },
    },
    {
      files: ['**/*.{js,mjs,cjs}'],
      extends: [tseslint.configs.disableTypeChecked],
      languageOptions: { globals: globals.node },
    },
    {
      files: ['**/*.{ts,tsx,jsx}'],
      ...reactHooks.configs.flat.recommended,
    },
    {
      files: ['**/*.{ts,tsx,jsx}'],
      ...jsxA11y.flatConfigs.recommended,
    },
    {
      // ADR-0020: packages/* never import apps/web. Applied to every workspace member.
      rules: {
        'no-restricted-imports': [
          'error',
          {
            patterns: [
              {
                group: ['web', 'web/**', 'apps', 'apps/**', '**/apps/**'],
                message:
                  'Packages must not import apps/web or any apps/ path (ADR-0020 Boundaries).',
              },
            ],
          },
        ],
      },
    },
    // ADR-0022 Decision 4. A separate rule id from the packages-never-import-apps rule above,
    // because two configs setting `no-restricted-imports` on the same file replace each other
    // (the module rules in apps/web/eslint.boundaries.js do exactly that).
    ...(allowBaseUi
      ? []
      : [
          {
            files: ['**/src/**/*.{ts,tsx,js,jsx}'],
            rules: {
              '@typescript-eslint/no-restricted-imports': [
                'error',
                {
                  patterns: [
                    {
                      regex: '^(@base-ui(/.*)?|tailwindcss(/.*)?|@tailwindcss/.*)$',
                      message:
                        '@base-ui/* and Tailwind are imported only inside packages/ui (ADR-0022 Decision 4). Use @wrapt/ui.',
                    },
                  ],
                },
              ],
            },
          },
        ]),
    ...extra,
    prettier,
  );
}
