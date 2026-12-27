import { describe, expect, it } from 'vitest';
import { createDefaultShellServices } from '@/shell/services';
import { renderApp } from './render-app';

describe('router context (plan 4.4)', () => {
  it('carries queryClient and shell on the router', async () => {
    const shell = createDefaultShellServices();
    const { router, queryClient } = await renderApp('/', { routeTree: 'real', services: shell });
    expect(router.options.context.shell).toBe(shell);
    expect(router.options.context.queryClient).toBe(queryClient);
  });

  it('gives every match, from the root down, the shell in its context', async () => {
    const shell = createDefaultShellServices();
    const { router } = await renderApp('/tasks', { routeTree: 'real', services: shell });
    expect(router.state.matches.length).toBeGreaterThan(1);
    for (const match of router.state.matches) expect(match.context).toMatchObject({ shell });
  });
});
