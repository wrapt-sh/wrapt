import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { openCore, setupCoreTests } from './core-app';

setupCoreTests();

const PAGES = FIRST_PARTY_PLUGINS.flatMap((plugin) =>
  plugin.path === null ? [] : [[plugin.path, plugin.name] as const],
);

describe('an old link to a plugin that is not installed', () => {
  it.each(PAGES)('%s says that %s is not installed', async (path, name) => {
    await openCore(`${path}/anything`);
    expect(await screen.findByRole('heading', { name: `${name} is not installed` })).toBeVisible();
  });

  it('leads an administrator to Admin, Plugins', async () => {
    const { router } = await openCore('/tasks');
    await userEvent.click(await screen.findByRole('button', { name: 'Open Plugins' }));
    expect(await screen.findByText('No plugins installed')).toBeVisible();
    expect(router.state.location.pathname).toBe('/admin/plugins');
  });

  it('tells a member whom to ask, and shows no way they may not take', async () => {
    await openCore('/crm', 'member');
    expect(await screen.findByText(/Ask a workspace admin to add it\./)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Open Plugins' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Go to Home' })).toBeVisible();
  });

  it.each([
    ['T-12', 'Tasks'],
    ['C-3', 'Directory'],
    ['AB-14', 'A/B Tests'],
  ])('the short link of %s names %s', async (ref, name) => {
    await openCore(`/r/${ref}`);
    expect(await screen.findByRole('heading', { name: `${name} is not installed` })).toBeVisible();
  });

  it('says it in the drawer of a page', async () => {
    await openCore('/?peek=T-12');
    const drawer = await screen.findByRole('dialog');
    expect(within(drawer).getByText('Tasks is not installed')).toBeVisible();
  });

  it('keeps "Not found" for an address that no plugin has', async () => {
    await openCore('/nowhere');
    expect(await screen.findAllByText(/not found/i)).not.toHaveLength(0);
    expect(screen.queryByText(/is not installed/)).toBeNull();
  });
});
