// ADR-0021 §1 (plan D5): query keys come from the key helpers (`entityKey`, `listKey`,
// `auxKey`) through the factories in `src/data/queries.ts`, never from an inline array, because
// the realtime mapping and the persistence allow-list depend on the key convention.

const MESSAGE =
  'Do not write a queryKey array inline. Build keys with entityKey, listKey or auxKey (@wrapt/api-client/query) through the option factories in src/data/queries.ts (ADR-0021 §1).';

/** @type {import('eslint').Linter.Config[]} */
export const dataRules = [
  {
    files: ['**/src/**/*.{ts,tsx}'],
    ignores: [
      '**/src/data/queries.ts',
      '**/*.test.{ts,tsx}',
      '**/src/test/**',
      '**/*.stories.{ts,tsx}',
    ],
    rules: {
      'no-restricted-syntax': [
        'error',
        // An array literal, also under `as const`, `as T` or `satisfies T`.
        {
          selector: "Property[key.name='queryKey'] > ArrayExpression.value",
          message: MESSAGE,
        },
        {
          selector: "Property[key.name='queryKey'] > TSAsExpression.value > ArrayExpression",
          message: MESSAGE,
        },
        {
          selector: "Property[key.name='queryKey'] > TSSatisfiesExpression.value > ArrayExpression",
          message: MESSAGE,
        },
      ],
    },
  },
];
