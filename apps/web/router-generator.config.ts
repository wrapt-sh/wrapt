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
