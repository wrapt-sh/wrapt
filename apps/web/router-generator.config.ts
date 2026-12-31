import type { Config } from '@tanstack/router-generator';

/**
 * Route generator options, shared by the Vite plugin (vite.config.ts) and the programmatic
 * generator (scripts/route-gen.ts) so both produce the same src/routeTree.gen.ts.
 */
export const routerGeneratorOptions = {
  target: 'react',
  autoCodeSplitting: true,
  routesDirectory: './src/routes',
  generatedRouteTree: './src/routeTree.gen.ts',
  virtualRouteConfig: './src/routes/route-config.ts',
} as const satisfies Partial<Config>;

/**
 * The same generator for the core build (`WRAPT_WEB_CORE=1`): the modules of a Wrapt without
 * plugins. The files are in `.core/`, written by `scripts/route-gen.ts --core` and not committed.
 */
export const coreRouterGeneratorOptions = {
  ...routerGeneratorOptions,
  generatedRouteTree: './.core/routeTree.gen.ts',
  virtualRouteConfig: './.core/route-config.gen.ts',
} as const satisfies Partial<Config>;
