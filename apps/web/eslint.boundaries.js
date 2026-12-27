// ADR-0020 "Boundaries", fast feedback in the editor and in `pnpm lint`.
// ESLint cannot see dynamic import(); dependency-cruiser (.dependency-cruiser.cjs) does.
// Patterns are written against any directory depth so the fixtures in
// scripts/fixtures/boundaries (apps/web/src/..., plugins/...) are covered by the same rules.
// A plugin's web folder (plugins/<id>/web, ADR-0115 section 3, PL2) follows the module rules.

const MODULE_MESSAGE =
  'Modules and plugin web folders may import only their own files, @/shell/sdk, @workplace/* packages and npm packages (ADR-0020 Boundaries, ADR-0115).';

const SETUP_MESSAGE =
  'The setup questions and their look import only each other, react, @wrapt/ui and lucide-react: the desktop app bundles them without a server (ADR-0130 section 3).';

/** Files of setup/plan, setup/look and setup/app. `up` is the relative way from the file to setup/. */
const setupQuestions = (files, up) => ({
  files,
  ignores: ['**/*.test.{ts,tsx}', '**/*.stories.tsx'],
  rules: {
    'no-restricted-imports': [
      'error',
      {
        patterns: [
          { regex: '^(?!(\\.|(react|lucide-react|@wrapt/ui)$)).*$', message: SETUP_MESSAGE },
          { regex: `^${up}(?!(plan|look)/)`, message: SETUP_MESSAGE },
        ],
      },
    ],
  },
});

/** @type {import('eslint').Linter.Config[]} */
export const boundaryRules = [
  setupQuestions(['**/src/shell/setup/{plan,look}/*.{ts,tsx}'], '\\.\\./'),
  setupQuestions(['**/src/shell/setup/plan/screens/*.{ts,tsx}'], '\\.\\./\\.\\./'),
  // The app's own layer on top of them; its entry alone mounts React and loads the styles.
  {
    ...setupQuestions(['**/src/shell/setup/app/*.{ts,tsx}'], '\\.\\./'),
    ignores: ['**/*.test.{ts,tsx}', '**/*.stories.tsx', '**/src/shell/setup/app/main.tsx'],
  },
  {
    files: ['**/src/modules/**/*.{ts,tsx}', '**/plugins/*/web/**/*.{ts,tsx}'],
    rules: {
      'no-restricted-imports': [
        'error',
        {
          paths: [
            { name: '@/router', message: MODULE_MESSAGE },
            { name: '@/main', message: MODULE_MESSAGE },
            { name: '@/query-client', message: MODULE_MESSAGE },
          ],
          patterns: [
            // @/shell and everything under it, except @/shell/sdk.
            { regex: '^@/shell(/(?!sdk($|/)).*)?$', message: MODULE_MESSAGE },
            { regex: '^@/routes(/.*)?$', message: MODULE_MESSAGE },
            { regex: '^@/modules(/.*)?$', message: 'Modules import their own files relatively.' },
            {
              // Only the @wrapt/ui entry; the shell alone imports @wrapt/ui/styles.css.
              regex: '^@wrapt/ui/.+$',
              message:
                'Modules import @wrapt/ui only through its entry, never a subpath (ADR-0022 Decision 4).',
            },
          ],
        },
      ],
    },
  },
  {
    files: ['**/src/modules/*/manifest.ts', '**/plugins/*/web/manifest.ts'],
    rules: {
      '@typescript-eslint/no-restricted-imports': [
        'error',
        {
          patterns: [
            {
              // Everything except react, @/shell/sdk, ./api and @wrapt/ui[/*].
              regex: '^(?!(react|@/shell/sdk|\\./api|@wrapt/ui(/.*)?)$).*$',
              allowTypeImports: true,
              message:
                'manifest.ts takes type imports only; value imports are limited to react, @/shell/sdk, ./api and @wrapt/ui. Load components with lazy(() => import(...)).',
            },
          ],
        },
      ],
    },
  },
];
