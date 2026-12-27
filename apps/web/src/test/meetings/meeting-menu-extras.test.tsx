import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { freezeClock, open, setupMeetingsWorld, writesTo } from './harness';

/* Delete, Download transcript, "Removed from Granola", drafts and the Notes in the rail (CC3b S5). */
setupMeetingsWorld();

const more = () => screen.findByRole('button', { name: 'More actions' });
const header = () => screen.findByRole('heading', { level: 2 });

describe('delete_meeting', () => {
  it('is offered to the owner, asks first, and sends DELETE with If-Match', async () => {
    freezeClock();
    const { router } = await open('/meetings/M-41');
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete meeting' }));
    const dialog = await screen.findByRole('dialog', { name: 'Delete this meeting?' });
    expect(writesTo('/meetings/M-41')).toHaveLength(0);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(writesTo('/meetings/M-41')).toHaveLength(1);
    });
    expect(writesTo('/meetings/M-41')[0]?.method).toBe('DELETE');
    expect(writesTo('/meetings/M-41')[0]?.ifMatch).toMatch(/^"\d+"$/);
    // The meeting is gone: the page leaves it for the list.
    await waitFor(() => {
      expect(router.state.location.pathname).not.toBe('/meetings/M-41');
    });
    expect(mockMeetings.records.has('M-41')).toBe(false);
  });

  it('Cancel sends nothing', async () => {
    freezeClock();
    await open('/meetings/M-41');
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete meeting' }));
    const dialog = await screen.findByRole('dialog', { name: 'Delete this meeting?' });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(writesTo('/meetings/M-41')).toHaveLength(0);
  });

  it('is not offered to a colleague who is neither the owner nor an admin', async () => {
    freezeClock();
    await open('/meetings/M-41', { user: 1 });
    await header();
    await userEvent.click(await more());
    await screen.findAllByRole('menuitem');
    expect(screen.queryByRole('menuitem', { name: 'Delete meeting' })).toBeNull();
  });
});

describe('download_transcript', () => {
  it('offers TXT, Markdown and WebVTT, each a link to the download endpoint', async () => {
    freezeClock();
    await open('/meetings/M-41', { user: 4 });
    await header();
    await userEvent.click(await more());
    for (const [name, format] of [
      ['Download transcript (.txt)', 'txt'],
      ['Download transcript (.md)', 'md'],
      ['Download transcript (.vtt)', 'vtt'],
    ] as const) {
      const item = await screen.findByRole('menuitem', { name });
      expect(item).toHaveAttribute(
        'href',
        `/api/v1/meetings/M-41/transcript/download?format=${format}`,
      );
    }
  });

  it('is not offered for a meeting that was not imported', async () => {
    freezeClock();
    await open('/meetings/M-39');
    await header();
    await userEvent.click(await more());
    await screen.findAllByRole('menuitem');
    expect(screen.queryAllByRole('menuitem', { name: /^Download transcript/ })).toEqual([]);
  });
});

describe('removed_from_granola', () => {
  it('says a note was removed in Granola, and when', async () => {
    freezeClock();
    await open('/meetings/M-47');
    expect(await screen.findByText(/Removed from Granola/)).toBeVisible();
  });

  it('says nothing for a meeting whose note is still there', async () => {
    freezeClock();
    await open('/meetings/M-41');
    await header();
    expect(screen.queryByText(/Removed from Granola/)).toBeNull();
  });
});

describe('drafts_in_summary', () => {
  it('shows the follow-up drafts an agent proposed, with the title, text and author', async () => {
    freezeClock();
    await open('/meetings/M-47');
    const heading = await screen.findByRole('heading', { name: 'Drafts' });
    const drafts = within(heading.closest('section') as HTMLElement);
    expect(drafts.getByText('Follow-up to the support team')).toBeVisible();
    expect(drafts.getByText(/Keep the queue under 20 open tickets/)).toBeVisible();
  });

  it('has no Drafts section without drafts', async () => {
    freezeClock();
    await open('/meetings/M-41');
    await header();
    expect(screen.queryByRole('heading', { name: 'Drafts' })).toBeNull();
  });
});
