/**
 * ADR-0020 "Boundaries" on resolved paths. Unlike ESLint this sees relative paths
 * and dynamic import(). Run from apps/web: `pnpm depcruise` (cruises apps/web/src,
 * apps/web/scripts without fixtures, and packages; options.baseDir is the repository root, so
 * paths are repository-relative whatever the working directory).
 *
 * Paths are matched at any depth, so the same rules apply to the fixture tree in
 * scripts/fixtures/boundaries (apps/web/src/..., plugins/...) that boundaries.test.ts cruises.
 * Plugin web code lives in `<repo>/plugins/<id>/web/` (ADR-0115 section 3, PL2); the paths are
 * repository-relative (baseDir), so those patterns are anchored at `^plugins/`.
 */

const path = require('node:path');

const MODULE_DIR = '(?:^|/)src/modules/([^/]+)/';
/** The web folder of a plugin; the same rules as a module's, with its own id as `$1`. */
const PLUGIN_WEB = '^plugins/([^/]+)/web/';

/** @type {import('dependency-cruiser').IConfiguration} */
module.exports = {
  forbidden: [
    {
      name: 'module-allowed-targets',
      severity: 'error',
      comment:
        'A module may reach only its own files, src/shell/sdk, packages/** and npm packages. ' +
        'That excludes other modules, shell internals, routes, the router, main, the query client and the modules barrel.',
      from: { path: MODULE_DIR },
      to: {
        // $1 is the module directory captured in `from`.
        pathNot: [
          '(?:^|/)src/modules/$1/',
          '(?:^|/)src/shell/sdk/',
          '(?:^|/)packages/',
          '(?:^|/)node_modules/',
        ],
        dependencyTypesNot: ['core'],
      },
    },
    {
      name: 'plugin-web-allowed-targets',
      severity: 'error',
      comment:
        'A plugin web folder (plugins/<id>/web) may reach only its own files, src/shell/sdk, packages/** and npm packages: ' +
        'not another plugin, a first-party module, shell internals, routes, the router or the modules barrel (ADR-0115 section 3).',
      from: { path: PLUGIN_WEB },
      to: {
        // $1 is the plugin id captured in `from`.
        pathNot: [
          '^plugins/$1/web/',
          '(?:^|/)src/shell/sdk/',
          '(?:^|/)packages/',
          '(?:^|/)node_modules/',
        ],
        dependencyTypesNot: ['core'],
      },
    },
    {
      name: 'shell-not-into-plugins',
      severity: 'error',
      comment:
        'Only the generated src/modules/index.ts and src/routeTree.gen.ts may reach into plugins/<id>/web/.',
      from: {
        pathNot: [
          '^plugins/[^/]+/web/',
          '(?:^|/)src/modules/index\\.ts$',
          '(?:^|/)src/routeTree\\.gen\\.ts$',
        ],
      },
      to: { path: '^plugins/[^/]+/web/' },
    },
    {
      name: 'shell-not-into-modules',
      severity: 'error',
      comment:
        'Only src/modules/index.ts (the shell entry) and the generated route tree may reach into src/modules/<id>/.',
      from: {
        pathNot: ['(?:^|/)src/modules/', '(?:^|/)src/routeTree\\.gen\\.ts$'],
      },
      to: { path: '(?:^|/)src/modules/[^/]+/' },
    },
    {
      name: 'packages-not-into-app',
      severity: 'error',
      comment: 'packages/** never import apps/** or plugins/**.',
      // baseDir is the repository root, so every reported path is repository-relative.
      from: { path: '^packages/' },
      to: { path: '^(?:apps|plugins)/' },
    },
    {
      name: 'base-ui-only-in-ui',
      severity: 'error',
      comment:
        '@base-ui/* is imported only inside packages/ui (ADR-0022 Decision 4). Matches the resolved pnpm path (.pnpm/@base-ui+react@.../@base-ui/react/...) and the unresolved module name.',
      from: { pathNot: '(?:^|/)packages/ui/' },
      to: { path: '(?:^|/)@base-ui[/+]' },
    },
    {
      name: 'no-tailwind-in-source',
      severity: 'error',
      comment:
        'apps/web/src and packages/*/src (except packages/ui and the plugin build) never reach tailwindcss or @tailwindcss/*. Config files outside src (vite.config.ts) are fine.',
      from: {
        path: '(?:^|/)src/|^plugins/',
        pathNot: '(?:^|/)packages/(?:ui|plugin-web-sdk/src/build)/',
      },
      to: { path: '(?:^|/)@?tailwindcss(?:[/+@]|$)' },
    },
    {
      name: 'modules-ui-entry-only',
      severity: 'error',
      comment:
        'A module or a plugin web folder reaches packages/ui only through its entry, packages/ui/src/index.ts; components and glyphs are not public.',
      from: { path: `${MODULE_DIR}|${PLUGIN_WEB}` },
      to: { path: '(?:^|/)packages/ui/', pathNot: '(?:^|/)packages/ui/src/index\\.ts$' },
    },
    {
      name: 'no-unresolvable',
      severity: 'error',
      comment:
        'An import that cannot be resolved (for example a broken @/ alias) would slip past the path rules above.',
      from: {},
      to: { couldNotResolve: true },
    },
    {
      name: 'no-circular',
      severity: 'warn',
      comment: 'Circular dependencies make boundaries and load order hard to reason about.',
      from: {},
      to: { circular: true },
    },
  ],
  options: {
    // Report repository-relative paths (apps/web/src/..., packages/...) however the CLI is invoked.
    baseDir: path.resolve(__dirname, '../..'),
    // Follow static and dynamic imports, and imports that are erased at compile time.
    tsPreCompilationDeps: true,
    // The '@/' alias comes from compilerOptions.paths in this tsconfig.
    tsConfig: { fileName: 'tsconfig.app.json' },
    doNotFollow: { path: 'node_modules' },
    // Build output of this repository only: packages in node_modules ship a dist/ of their own
    // (tailwindcss/dist/lib.js), and excluding it would hide imports the boundary rules must see.
    exclude: {
      path: [
        '(?:^|/)scripts/fixtures/',
        // An outside plugin: its imports resolve in a packed SDK, not here.
        '(?:^|/)packages/plugin-web-sdk/examples/',
        '^(?!.*node_modules/).*(?:^|/)(dist|coverage|reports|storybook-static)/',
      ],
    },
    enhancedResolveOptions: {
      exportsFields: ['exports'],
      conditionNames: ['import', 'require', 'node', 'default', 'types'],
      mainFields: ['module', 'main', 'types'],
    },
  },
};
