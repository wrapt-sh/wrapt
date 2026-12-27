import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { mockThreads } from '@/mocks/threads';
import { mockPhone } from '@/test/phone';
import { open, setupThreadsWorld } from './harness';

/* Threads on a phone (OS3e): the list, then the chat, as two steps; no console. */
setupThreadsWorld();

let restore: (() => void) | undefined;
afterEach(() => {
  restore?.();
  restore = undefined;
});

const frame = () => document.querySelector('[data-slot="threads-frame"]');

describe('Threads on a phone', () => {
  it('shows the list alone, then the chat alone with a back control', async () => {
    restore = mockPhone();
    const user = userEvent.setup();
    await open('/threads/TH-1');
    await screen.findByRole('heading', { level: 2 });
    expect(frame()).toHaveAttribute('data-step', 'chat');
    expect(screen.queryByRole('radiogroup', { name: 'View' })).toBeNull();
    expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
    await user.click(screen.getByRole('link', { name: 'Back to threads' }));
    await waitFor(() => {
      expect(frame()).toHaveAttribute('data-step', 'list');
    });
    expect(screen.queryByRole('heading', { level: 2 })).toBeNull();
  });

  it('keeps /threads as the list on a phone instead of opening the latest thread', async () => {
    restore = mockPhone();
    await open('/threads');
    await waitFor(() => {
      expect(frame()).toHaveAttribute('data-step', 'list');
    });
    expect(screen.queryByRole('heading', { level: 2 })).toBeNull();
  });

  it('replaces the console by a note with a Use chat button', async () => {
    restore = mockPhone();
    const user = userEvent.setup();
    // The owner opens where the agent is (OS5c-3 D1); Use chat moves it back.
    const rec = mockThreads.threads.get('TH-1');
    if (rec) rec.thread.driver = 'console';
    await open('/threads/TH-1?mode=console');
    expect(await screen.findByText('Console is on desktop; use chat.')).toBeVisible();
    expect(screen.queryByRole('tabpanel', { name: 'Terminal' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Use chat' }));
    await waitFor(() => {
      expect(screen.queryByText('Console is on desktop; use chat.')).toBeNull();
    });
    expect(
      mockThreads.writes.filter((w) => w.path.endsWith(':switchDriver')).map((w) => w.body),
    ).toEqual([{ to: 'chat' }]);
  });

  it('fills the available height on both steps, without the desktop 240 px list cap', async () => {
    restore = mockPhone();
    await open('/threads');
    const list = await screen.findByRole('navigation', { name: 'Threads' });
    expect(list.className).not.toContain('max-h-60');
    expect(frame()?.className).toContain('h-(--threads-h)');
    expect(frame()?.className).not.toContain('min-[861px]:h-(--threads-h)');
  });

  it('bounds the chat step to the available height so the history scrolls inside', async () => {
    restore = mockPhone();
    await open('/threads/TH-1');
    await screen.findByRole('heading', { level: 2 });
    expect(frame()?.className).toContain('h-(--threads-h)');
    expect(frame()?.className).toContain('grid-rows-[minmax(0,1fr)]');
  });

  it('opens Info in a dialog from ?info=1 and closes it again', async () => {
    restore = mockPhone();
    const user = userEvent.setup();
    await open('/threads/TH-1?info=1');
    const dialog = await screen.findByRole('dialog', { name: 'Thread info' });
    expect(await within(dialog).findByRole('heading', { name: 'Info' })).toBeVisible();
    expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Close info' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Thread info' })).toBeNull();
    });
  });

  it('keeps the list, the conversation and the view switch together on desktop', async () => {
    await open('/threads/TH-1');
    await screen.findByRole('heading', { level: 2 });
    expect(frame()).not.toHaveAttribute('data-step');
    expect(screen.queryByRole('link', { name: 'Back to threads' })).toBeNull();
  });
});
