import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { runAxe } from '../axe';
import { open, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

const tablist = () => screen.findByRole('tablist', { name: 'Meeting' });
const header = () => screen.findByRole('heading', { level: 2, name: 'Growth sync' });

describe('the meeting tabs (CC2b G9.3, D23)', () => {
  it('shows Summary, Transcript and Action items (no Recording in M0) with the counts', async () => {
    await open('/meetings/M-41');
    const tabs = within(await tablist());
    expect(tabs.getAllByRole('tab').map((t) => t.textContent)).toEqual([
      'Summary',
      'Transcript',
      'Action items5',
    ]);
    expect(tabs.queryByRole('tab', { name: /Recording/ })).toBeNull();
    expect(tabs.getByRole('tab', { name: 'Summary' })).toHaveAttribute('aria-selected', 'true');
    expect(tabs.getByRole('tab', { name: 'Transcript' })).toHaveAttribute('aria-selected', 'false');
    // The action items still waiting for a person make the count "hot".
    expect(
      tabs.getByRole('tab', { name: /Action items/ }).querySelector('[data-hot]'),
    ).not.toBeNull();
  });

  it('does not heat the count when no action item is waiting', async () => {
    for (const item of mockMeetings.records.get('M-40')?.detail.action_items ?? [])
      item.state = 'accepted';
    await open('/meetings/M-40');
    const tabs = within(await tablist());
    const tab = await tabs.findByRole('tab', { name: /Action items/ });
    expect(tab.querySelector('[data-hot]')).toBeNull();
  });

  it('shows the number of matching transcript lines while a search is active', async () => {
    await open('/meetings/M-41?q=pricing');
    const lines = mockMeetings.records
      .get('M-41')
      ?.captures.find((c) => c.view.primary)
      ?.transcript.segments.filter((s) => s.text.toLowerCase().includes('pricing')).length;
    expect(lines).toBeGreaterThan(0);
    const tab = await within(await tablist()).findByRole('tab', {
      name: new RegExp(`^Transcript${String(lines)}$`),
    });
    expect(tab.querySelector('[data-hot]')).not.toBeNull();
  });

  it('is driven by ?tab= and by ?t=', async () => {
    await open('/meetings/M-41?tab=actions');
    const tabs = within(await tablist());
    expect(tabs.getByRole('tab', { name: /Action items/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(screen.getByRole('tabpanel', { name: /Action items/ })).toBeVisible();
  });

  it('opens the Transcript when a moment is given without a tab', async () => {
    await open('/meetings/M-41?t=130');
    const tabs = within(await tablist());
    expect(tabs.getByRole('tab', { name: 'Transcript' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('tabpanel', { name: 'Transcript' })).toBeVisible();
  });

  it('switching tabs changes the URL and keeps the list search', async () => {
    const { router } = await open('/meetings/M-41?q=pricing&filter=meet');
    const tabs = within(await tablist());
    await userEvent.click(tabs.getByRole('tab', { name: /Action items/ }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        tab: 'actions',
        q: 'pricing',
        filter: 'meet',
      });
    });
    expect(tabs.getByRole('tab', { name: /Action items/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(screen.getByRole('tabpanel', { name: /Action items/ })).toBeVisible();
    await userEvent.click(tabs.getByRole('tab', { name: 'Summary' }));
    await waitFor(() => {
      expect(tabs.getByRole('tab', { name: 'Summary' })).toHaveAttribute('aria-selected', 'true');
    });
  });

  it('opening the tabs from /meetings goes to the meeting it shows', async () => {
    const { router } = await open('/meetings');
    const tabs = within(await tablist());
    await userEvent.click(tabs.getByRole('tab', { name: 'Transcript' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/meetings\/M-\d+$/);
    });
    expect(router.state.location.search).toMatchObject({ tab: 'transcript' });
  });

  it('moves between tabs with the arrow keys, one tab stop for the strip', async () => {
    await open('/meetings/M-41');
    const tabs = within(await tablist());
    const summary = tabs.getByRole('tab', { name: 'Summary' });
    expect(summary).toHaveAttribute('tabindex', '0');
    expect(tabs.getByRole('tab', { name: 'Transcript' })).toHaveAttribute('tabindex', '-1');
    summary.focus();
    await userEvent.keyboard('{ArrowRight}');
    await waitFor(() => {
      expect(tabs.getByRole('tab', { name: 'Transcript' })).toHaveAttribute(
        'aria-selected',
        'true',
      );
    });
    expect(tabs.getByRole('tab', { name: 'Transcript' })).toHaveFocus();
    await userEvent.keyboard('{End}');
    await waitFor(() => {
      expect(tabs.getByRole('tab', { name: /Action items/ })).toHaveAttribute(
        'aria-selected',
        'true',
      );
    });
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/meetings/M-41');
    await header();
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('the More menu (CC2b G9.3, D23)', () => {
  const more = () => screen.findByRole('button', { name: 'More actions' });
  const items = async () => {
    await userEvent.click(await more());
    return (await screen.findAllByRole('menuitem')).map((i) => i.textContent);
  };

  it('offers the owner and admin what the meeting allows', async () => {
    await open('/meetings/M-41');
    await header();
    expect(await items()).toEqual([
      'Make private',
      "Don't import",
      'Regenerate insights',
      'Download transcript (.txt)',
      'Download transcript (.md)',
      'Download transcript (.vtt)',
      'Delete meeting',
    ]);
  });

  it('offers a colleague who was in the call Don’t import and the transcript, not Delete', async () => {
    await open('/meetings/M-41', { user: 1 });
    await header();
    expect(await items()).toEqual([
      "Don't import",
      'Download transcript (.txt)',
      'Download transcript (.md)',
      'Download transcript (.vtt)',
    ]);
  });

  it('offers someone who only reads the meeting the transcript downloads', async () => {
    await open('/meetings/M-41', { user: 4 });
    await header();
    expect(await items()).toEqual([
      'Download transcript (.txt)',
      'Download transcript (.md)',
      'Download transcript (.vtt)',
    ]);
  });

  it('has no menu for someone who may do nothing: a meeting that was not imported', async () => {
    await open('/meetings/M-39', { user: 4 });
    await screen.findByRole('heading', { level: 2 });
    expect(screen.queryByRole('button', { name: 'More actions' })).toBeNull();
  });

  it('makes a private meeting standard again', async () => {
    await open('/meetings/M-42');
    await screen.findByRole('heading', { level: 2, name: 'Maya and Tom: 1:1' });
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Make standard' }));
    await waitFor(() => {
      expect(writesTo('/meetings/M-42')).toHaveLength(1);
    });
    expect(writesTo('/meetings/M-42')[0]?.body).toEqual({ visibility: 'standard' });
    expect(writesTo('/meetings/M-42')[0]?.ifMatch).toMatch(/^"\d+"$/);
  });

  it('asks before it removes the imported content, and Cancel sends nothing', async () => {
    await open('/meetings/M-41');
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: "Don't import" }));
    const dialog = await screen.findByRole('dialog');
    expect(dialog).toHaveTextContent(/removed/i);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo(':skip')).toHaveLength(0);
  });

  it('Don’t import skips the meeting after the confirmation', async () => {
    await open('/meetings/M-41');
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: "Don't import" }));
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getByRole('button', { name: "Don't import" }));
    await waitFor(() => {
      expect(writesTo(':skip')).toHaveLength(1);
    });
    expect(writesTo(':skip')[0]?.body).toEqual({ reason: 'manual_skip' });
    // The meeting now shows as not imported.
    const detail = await screen.findByRole('article', { name: 'Meeting' });
    expect(await within(detail).findByText('Not imported')).toBeVisible();
  });

  it('a participant who is not the owner objects instead', async () => {
    await open('/meetings/M-41', { user: 1 });
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: "Don't import" }));
    await userEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: "Don't import" }),
    );
    await waitFor(() => {
      expect(writesTo(':skip')).toHaveLength(1);
    });
    expect(writesTo(':skip')[0]?.body).toEqual({ reason: 'objection' });
  });

  it('regenerates the insights', async () => {
    await open('/meetings/M-41');
    await header();
    await userEvent.click(await more());
    await userEvent.click(await screen.findByRole('menuitem', { name: 'Regenerate insights' }));
    await waitFor(() => {
      expect(writesTo(':regenerate')).toHaveLength(1);
    });
  });
});
