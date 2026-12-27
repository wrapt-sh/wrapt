import { screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

const evaluated = vi.hoisted(() => ({ count: 0 }));

vi.mock('./PeekDrawer', () => {
  evaluated.count += 1;
  return { default: () => <div role="dialog" aria-label="stub drawer" /> };
});

describe('PeekHost loads the drawer lazily', () => {
  it('@SHL-FR-23 does not import PeekDrawer until a peek is requested', async () => {
    const { router } = await renderApp('/tasks', {
      services: createFixtureServices({ role: 'admin' }),
    });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(evaluated.count).toBe(0);
    await router.navigate({ to: '/tasks', search: { peek: 'T-205' } } as never);
    expect(await screen.findByRole('dialog', { name: 'stub drawer' })).toBeVisible();
    expect(evaluated.count).toBe(1);
  });
});
