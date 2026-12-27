import { screen, waitFor, within } from '@testing-library/react';
import axe from 'axe-core';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { MOCK_USERS } from '@/mocks/fixtures';
import { extractHandles, mockComments, resetMockComments } from '@/mocks/comments';
import { mockInbox, resetMockInbox } from '@/mocks/inbox';
import { resetMockTasks } from '@/mocks/tasks';
import { startMockSession } from '@/mocks/state';
import { clearClientState } from '@/data/session';
import { MAYA, resetWorld, startApp, stopAllApps } from './widget-app';

beforeEach(async () => {
  await resetWorld();
  resetMockTasks();
  resetMockInbox();
  resetMockComments();
});
afterEach(() => {
  stopAllApps();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllEnvs());

describe('people mentions through the MSW worker in Chromium', () => {
  it('@SHL-FR-32 chooses Tom by keyboard, disables Tomasz and delivers a mention from Maya to Tom’s Inbox', async () => {
    const errors = vi.spyOn(console, 'error');
    const tom = required(MOCK_USERS.find((person) => person.user.handle === '@tom')).user.id;
    const tomasz = required(MOCK_USERS.find((person) => person.user.handle === '@tom_')).user.id;
    const mayaApp = await startApp('/tasks/T-1');
    await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
    const composer = () =>
      required(
        screen
          .getByRole('group', { name: 'Comment' })
          .querySelector<HTMLElement>('[contenteditable="true"]'),
      );
    await waitFor(() => expect(composer()).toHaveFocus());
    await userEvent.keyboard('Please check @to');
    const list = await screen.findByRole('listbox', { name: 'People' });
    const disabled = await within(list).findByRole('option', { name: /Tomasz Nowak @tom_/ });
    expect(disabled).toHaveAttribute('aria-disabled', 'true');
    expect(disabled).toHaveAccessibleDescription("Can't be mentioned: the handle ends with ‘_’");
    expect((await axe.run(list)).violations).toEqual([]);
    await userEvent.keyboard('{ArrowDown}{Enter}');
    expect(composer()).toHaveTextContent('Please check @to');
    expect(composer().querySelector('[data-type="mention"]')).toBeNull();
    await userEvent.keyboard('{ArrowUp}{Enter}');
    expect(composer().querySelector('[data-type="mention"][data-handle="tom"]')).not.toBeNull();
    expect(screen.queryByRole('listbox', { name: 'People' })).toBeNull();
    const mod = /Mac/.test(navigator.platform) ? 'Meta' : 'Control';
    await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
    await waitFor(() => {
      expect(
        mockComments.requests.find((request) => request.method === 'POST')?.body,
      ).toMatchObject({ body_md: 'Please check @tom\n' });
    });
    await waitFor(() => {
      const posted = [...(mockComments.items.get('T-1')?.values() ?? [])].find(
        (comment) => comment.body_md === 'Please check @tom\n',
      );
      expect(posted).toBeDefined();
      const article = document.querySelector<HTMLElement>(
        `[data-comment-id="${posted?.id ?? ''}"]`,
      );
      expect(article).not.toBeNull();
      expect(within(required(article)).getByText('@Tom Becker')).toBeVisible();
    });
    expect([...(mockInbox.items.get(tom)?.values() ?? [])]).toEqual([
      expect.objectContaining({
        type_id: 'comments.mention',
        state: 'open',
        actor_user_id: MAYA,
        subject_ref: 'T-1',
      }),
    ]);
    expect([...(mockInbox.items.get(tomasz)?.values() ?? [])]).toEqual([]);
    expect(extractHandles('@tom_ @tom. @tom-')).toEqual(['tom']);
    mayaApp.unmount();
    await clearClientState();
    startMockSession(tom);
    await startApp('/inbox');
    const grid = await screen.findByRole('grid', { name: 'Inbox items' });
    expect(await within(grid).findByText('Maya Lind')).toBeVisible();
    expect(within(grid).getByText('You were mentioned in a comment on T-1')).toBeVisible();
    expect(errors.mock.calls.flat().join(' ')).not.toContain('Cannot update a component');
  }, 30_000);
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing mention journey fixture');
  return value;
}
