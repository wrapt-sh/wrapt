import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { useHelpStore } from '@/shell/keyboard/help-store';
import { usePaletteStore } from '@/shell/palette/store';
import { mockPhone } from '../phone';
import { openCore, setupCoreTests } from './core-app';

setupCoreTests();

let restorePhone: (() => void) | undefined;
afterEach(() => {
  usePaletteStore.getState().closePalette();
  useHelpStore.setState(useHelpStore.getInitialState(), true);
  restorePhone?.();
  restorePhone = undefined;
});

const links = (root: HTMLElement) =>
  within(root)
    .getAllByRole('link')
    .map((link) => link.textContent.trim() || link.getAttribute('aria-label'));

describe('the shell of a Wrapt without plugins', () => {
  it('has Home, Threads and Loops in the menu', async () => {
    await openCore('/');
    const menu = await screen.findByRole('navigation', { name: 'Modules' });
    expect(links(menu)).toEqual(['Home', 'Threads', 'Loops']);
  });

  it('has a tab for Threads on a phone, and Loops under More', async () => {
    restorePhone = mockPhone();
    await openCore('/');
    const tabs = await screen.findByRole('navigation', { name: 'Primary' });
    expect(links(tabs)).toEqual(['Home', expect.stringContaining('Inbox'), 'Threads']);
    await userEvent.click(within(tabs).getByRole('button', { name: 'More' }));
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    expect(within(sheet).getByRole('link', { name: 'Loops' })).toBeVisible();
  });

  it('offers threads and loops, and no plugin, in search', async () => {
    await openCore('/');
    await screen.findByRole('navigation', { name: 'Modules' });
    await userEvent.keyboard('{Control>}k{/Control}');
    const palette = await screen.findByRole('dialog');
    const options = await within(palette).findAllByRole('option');
    const labels = options.map((option) => option.textContent).join('\n');
    expect(labels).toMatch(/Threads/);
    expect(labels).toMatch(/Loops/);
    expect(labels).not.toMatch(/Tasks|Notes|Meetings|CRM|Boards|Campaigns|Analytics|A\/B/);
  });

  it('lists the shortcuts of Threads and Loops only', async () => {
    await openCore('/');
    await screen.findByRole('navigation', { name: 'Modules' });
    await userEvent.keyboard('?');
    const help = await screen.findByRole('dialog', { name: /shortcuts/i });
    expect(within(help).getByText('Go to Threads')).toBeVisible();
    expect(within(help).getByText('Go to Loops')).toBeVisible();
    expect(within(help).queryByText(/Go to (Tasks|My tasks|Notes|CRM|Meetings)/)).toBeNull();
  });

  it('filters the Inbox by the modules it has', async () => {
    await openCore('/inbox');
    await userEvent.click(await screen.findByRole('button', { name: 'Module' }));
    const items = await screen.findAllByRole('menuitemcheckbox');
    expect(items.map((item) => item.textContent)).toEqual([
      'Shell',
      'Comments',
      'Review',
      'Metering',
      'Threads',
      'Loops',
    ]);
  });

  it('limits a token to Threads and Loops', async () => {
    await openCore('/settings/tokens');
    await userEvent.click(await screen.findByRole('button', { name: 'Create token' }));
    await userEvent.click(await screen.findByRole('switch', { name: 'Limit scopes' }));
    const switches = await screen.findAllByRole('switch', { name: /:(read|write)$/ });
    expect(switches.map((item) => item.getAttribute('aria-label'))).toEqual([
      'threads:read',
      'threads:write',
      'loops:read',
      'loops:write',
    ]);
  });

  it('has no Admin section of a plugin', async () => {
    await openCore('/admin');
    const menu = await screen.findByRole('navigation', { name: 'Admin sections' });
    expect(links(menu).join('\n')).not.toMatch(
      /CRM|Campaigns|Analytics|Notes|Meetings|Tasks|Mail\b/,
    );
    expect(links(menu)).toEqual(expect.arrayContaining(['Threads', 'Loops', 'Manage plugins']));
  });

  it('shows one switch for each of the two modules of a project', async () => {
    await openCore('/admin/projects');
    await userEvent.click(await screen.findByRole('button', { name: 'Open Default' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Modules' }));
    expect(await screen.findByText(/^2 of 2 on\./)).toBeVisible();
    expect(screen.getByRole('switch', { name: /Threads/ })).toBeVisible();
    expect(screen.getByRole('switch', { name: /Loops/ })).toBeVisible();
  });
});

describe('Admin, Plugins without a plugin', () => {
  it('says so and leads to the marketplaces', async () => {
    await openCore('/admin/plugins');
    expect(await screen.findByText('No plugins installed')).toBeVisible();
    expect(screen.queryByRole('table', { name: 'Plugins' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Open Marketplaces' }));
    expect(await screen.findByRole('button', { name: /Add marketplace/ })).toBeVisible();
    expect(screen.getByText('Installed 0')).toBeVisible();
  });
});
