import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { PasskeysRow } from './PasskeysRow';

/** The OS6h seam (plan D8): nothing renders until the passkey method is enabled. */
async function renderRow(enabled?: boolean, count?: number) {
  const root = createRootRoute({
    component: () => (
      <PasskeysRow
        {...(enabled === undefined ? {} : { enabled })}
        {...(count === undefined ? {} : { count })}
      />
    ),
  });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  return render(<RouterProvider router={router} />);
}

describe('PasskeysRow', () => {
  it('renders nothing by default', async () => {
    const { container } = await renderRow();
    expect(container).toBeEmptyDOMElement();
  });

  it('renders nothing when the passkey method is off', async () => {
    const { container } = await renderRow(false);
    expect(container).toBeEmptyDOMElement();
  });

  it('shows a row that links to the passkeys tab when it is on', async () => {
    await renderRow(true);
    expect(await screen.findByText('Passkeys')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Manage passkeys' })).toHaveAttribute(
      'href',
      '/settings/passkeys',
    );
  });

  it('shows how many passkeys are registered', async () => {
    await renderRow(true, 3);
    expect(await screen.findByText('3 passkeys registered')).toBeVisible();
  });

  it('says "1 passkey" for one and offers adding when there is none', async () => {
    const { unmount } = await renderRow(true, 1);
    expect(await screen.findByText('1 passkey registered')).toBeVisible();
    unmount();
    await renderRow(true, 0);
    expect(await screen.findByText('No passkeys yet')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Manage passkeys' })).toBeVisible();
  });
});
