import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { raiseMockItem } from '@/mocks/inbox';
import { inboxUser, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
import { createFixtureServices } from '@/test/fixtures/services';
import { mockPhone } from '@/test/phone';
import { renderApp } from '@/test/render-app';

let restore: () => void;
beforeEach(() => {
  localStorage.clear();
  restore = mockPhone();
});
afterEach(() => {
  restore();
});

const bar = () => screen.getByRole('navigation', { name: 'Primary' });
const moreTab = () => within(bar()).getByRole('button', { name: 'More' });

describe('phone frame: top bar and tab bar @SHL-FR-01', () => {
  it('has a Primary navigation with Home, Inbox, Tasks, Threads and More, and no Modules rail', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const names = within(bar())
      .getAllByRole('link')
      .map((a) => a.textContent);
    expect(names).toEqual(['Home', 'Inbox', 'Tasks', 'Threads']);
    expect(moreTab()).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Modules' })).toBeNull();
    // The one banner is the top bar, with Search and the account control.
    const top = within(screen.getByRole('banner'));
    expect(top.getByRole('button', { name: 'Search' })).toBeVisible();
    expect(top.getByRole('button', { name: /^Account menu/ })).toBeVisible();
  });

  it('marks the current tab with aria-current="page"', async () => {
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    const current = within(bar())
      .getAllByRole('link')
      .filter((a) => a.getAttribute('aria-current') === 'page')
      .map((a) => a.textContent);
    expect(current).toEqual(['Tasks']);
    expect(moreTab()).not.toHaveAttribute('aria-current');
  });

  it('highlights More when the current module is one of its modules', async () => {
    await renderApp('/meetings', { services: createFixtureServices({ role: 'admin' }) });
    expect(moreTab()).toHaveAttribute('aria-current', 'page');
    expect(
      within(bar())
        .getAllByRole('link')
        .some((a) => a.getAttribute('aria-current') === 'page'),
    ).toBe(false);
  });

  it('keeps every tab target at least 44 px tall', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const targets = [...within(bar()).getAllByRole('link'), moreTab()];
    expect(targets).toHaveLength(5);
    for (const target of targets) expect(target).toHaveClass('min-h-11');
  });
});

describe('phone frame: the Inbox count @SHL-FR-01', () => {
  setupInboxTests();

  it('puts the unread count into the Inbox tab name', async () => {
    seedInbox(0);
    for (let i = 0; i < 3; i++) {
      raiseMockItem(inboxUser.id, {
        type_id: 'review.request',
        class: 'review_request',
        source_ref: `PC-${String(i + 11)}`,
      });
    }
    await openInbox('/inbox/review');
    const inbox = await within(bar()).findByRole('link', { name: 'Inbox, 3 unread' });
    expect(inbox).toHaveAttribute('aria-current', 'page');
  });
});

describe('phone frame: the More sheet @SHL-FR-01', () => {
  it('opens a dialog with the other modules, Search, Settings, Admin and Sign out', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await userEvent.click(moreTab());
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    expect(moreTab()).toHaveAttribute('aria-expanded', 'true');
    expect(within(sheet).getByRole('link', { name: 'Meetings' })).toHaveAttribute(
      'href',
      '/meetings',
    );
    expect(within(sheet).getByRole('button', { name: 'Search' })).toBeVisible();
    expect(within(sheet).getByRole('link', { name: 'Settings' })).toBeVisible();
    expect(within(sheet).getByRole('link', { name: 'Admin' })).toBeVisible();
    expect(within(sheet).getByRole('button', { name: 'Light or dark' })).toBeVisible();
    expect(within(sheet).getByRole('button', { name: 'Sign out' })).toBeVisible();
    // The tab modules are not repeated in the sheet.
    expect(within(sheet).queryByRole('link', { name: 'Tasks' })).toBeNull();
  });

  it('offers no Admin row to a member', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'member' }) });
    await userEvent.click(moreTab());
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    expect(within(sheet).queryByRole('link', { name: 'Admin' })).toBeNull();
  });

  it('closes and navigates when a module is chosen', async () => {
    const { router } = await renderApp('/', {
      services: createFixtureServices({ role: 'admin' }),
    });
    await userEvent.click(moreTab());
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    await userEvent.click(within(sheet).getByRole('link', { name: 'Meetings' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/meetings');
    });
    expect(screen.queryByRole('dialog', { name: 'More' })).toBeNull();
  });

  it('closes on Escape and returns focus to the More tab', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await userEvent.click(moreTab());
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    await waitFor(() => {
      expect(sheet.contains(document.activeElement)).toBe(true);
    });
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'More' })).toBeNull();
    });
    expect(moreTab()).toHaveFocus();
  });

  it('keeps Tab inside the sheet', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await userEvent.click(moreTab());
    const sheet = await screen.findByRole('dialog', { name: 'More' });
    await waitFor(() => {
      expect(sheet.contains(document.activeElement)).toBe(true);
    });
    await userEvent.tab({ shift: true });
    expect(sheet.contains(document.activeElement)).toBe(true);
    expect(within(sheet).getByRole('button', { name: 'Sign out' })).toHaveFocus();
  });
});
