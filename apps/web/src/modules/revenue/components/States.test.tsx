import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { RevenueHidden } from './States';

async function show(admin: boolean) {
  const root = createRootRoute({ component: () => <RevenueHidden admin={admin} /> });
  const grants = createRoute({
    getParentRoute: () => root,
    path: '/admin/$section',
    component: () => null,
  });
  const router = createRouter({
    routeTree: root.addChildren([grants]),
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  render(<RouterProvider router={router} />);
  await screen.findByText('Revenue hidden');
}

describe('Revenue hidden', () => {
  it('tells an admin to grant it in Admin and links to Grants', async () => {
    await show(true);
    expect(
      screen.getByText(/As an admin, you can grant it to yourself in Admin › Grants\./),
    ).toBeVisible();
    expect(screen.getByRole('link', { name: 'Open Grants' })).toHaveAttribute(
      'href',
      '/admin/grants',
    );
  });

  it('tells a member to ask an admin and has no link', async () => {
    await show(false);
    expect(screen.getByText(/Ask an admin to grant it to you\./)).toBeVisible();
    expect(screen.queryByRole('link')).toBeNull();
  });
});
