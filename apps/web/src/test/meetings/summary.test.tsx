import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { runAxe } from '../axe';
import { open, queryClient, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

const panel = () => screen.findByRole('tabpanel', { name: 'Summary' });
const SUMMARY = /The annual-billing default leads on checkout starts/;

describe('the Summary tab (CC2b G9.4)', () => {
  it('shows the Granola summary as prose under "From Granola"', async () => {
    await open('/meetings/M-41');
    const summary = within(await panel());
    expect(summary.getByText('From Granola')).toBeVisible();
    expect(await summary.findByText(SUMMARY)).toBeVisible();
  });

  it('shows prose only: the meeting title is not repeated as a heading, one sub-heading is kept', async () => {
    await open('/meetings/M-41');
    const summary = within(await panel());
    await summary.findByText(SUMMARY);
    expect(summary.queryByRole('heading', { name: 'Growth sync' })).toBeNull();
    expect(summary.getByRole('heading', { name: 'Next steps' })).toBeVisible();
  });

  it('renders the summary safely: no script, no javascript: link', async () => {
    const record = mockMeetings.records.get('M-41');
    if (!record?.detail.summary) throw new Error('fixture');
    record.detail.summary.markdown =
      'Plain text <script>window.__pwned = 1</script> [bad](javascript:alert(1)) [good](https://docs.example/plan)';
    await open('/meetings/M-41');
    const summary = within(await panel());
    await summary.findByText(/Plain text/);
    expect(document.querySelector('script[src], .prose script')).toBeNull();
    expect((window as { __pwned?: number }).__pwned).toBeUndefined();
    const hrefs = summary.queryAllByRole('link').map((a) => a.getAttribute('href'));
    expect(hrefs.some((h) => h?.startsWith('javascript:'))).toBe(false);
    expect(hrefs).toContain('https://docs.example/plan');
  });

  it('offers Edit to those who may edit, and saves with the version', async () => {
    await open('/meetings/M-41');
    const summary = within(await panel());
    await userEvent.click(await summary.findByRole('button', { name: 'Edit' }));
    const box = summary.getByRole('textbox', { name: 'Summary' });
    expect((box as HTMLTextAreaElement).value).toContain('annual-billing default');
    await userEvent.clear(box);
    await userEvent.type(box, 'We will extend the pricing test to 21 days.');
    await userEvent.click(summary.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writesTo('/summary')).toHaveLength(1);
    });
    const write = writesTo('/summary')[0];
    expect(write?.body).toEqual({ markdown: 'We will extend the pricing test to 21 days.' });
    expect(write?.ifMatch).toMatch(/^"\d+"$/);
    expect(await summary.findByText('We will extend the pricing test to 21 days.')).toBeVisible();
    expect(summary.queryByRole('textbox')).toBeNull();
    // The edited text is marked, quietly.
    expect(summary.getByText(/^Edited/)).toBeVisible();
    expect(summary.queryByText('From Granola')).toBeNull();
  });

  it('Cancel leaves the summary alone and sends nothing', async () => {
    await open('/meetings/M-41');
    const summary = within(await panel());
    await userEvent.click(await summary.findByRole('button', { name: 'Edit' }));
    await userEvent.type(summary.getByRole('textbox', { name: 'Summary' }), ' more');
    await userEvent.click(summary.getByRole('button', { name: 'Cancel' }));
    expect(summary.queryByRole('textbox')).toBeNull();
    expect(writesTo('/summary')).toHaveLength(0);
    expect(await summary.findByText(SUMMARY)).toBeVisible();
  });

  it('keeps the text on a 412 conflict, says the meeting changed, and saves on the second try', async () => {
    await open('/meetings/M-41');
    const summary = within(await panel());
    await userEvent.click(await summary.findByRole('button', { name: 'Edit' }));
    const box = summary.getByRole('textbox', { name: 'Summary' });
    await userEvent.clear(box);
    await userEvent.type(box, 'My version of the summary.');
    // Someone else changes the meeting first.
    const record = mockMeetings.records.get('M-41');
    if (!record) throw new Error('fixture');
    record.detail.version += 1;
    await userEvent.click(summary.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('This meeting changed');
    expect(summary.getByRole('textbox', { name: 'Summary' })).toHaveValue(
      'My version of the summary.',
    );
    expect(writesTo('/summary')).toHaveLength(1);
    await userEvent.click(summary.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(writesTo('/summary')).toHaveLength(2);
    });
    expect(await summary.findByText('My version of the summary.')).toBeVisible();
  });

  it('starts a fresh summary on another cached meeting: no draft carries over and nothing is written to it', async () => {
    // M-48 is read first, so it is in the cache when the person comes back to it.
    const { router } = await open('/meetings/M-48');
    await screen.findByText('From Granola');
    await router.navigate({ to: '/meetings/$key', params: { key: 'M-41' } });
    const summary = within(await panel());
    await userEvent.click(await summary.findByRole('button', { name: 'Edit' }));
    await userEvent.type(summary.getByRole('textbox', { name: 'Summary' }), ' DRAFT-OF-M41');
    await router.navigate({ to: '/meetings/$key', params: { key: 'M-48' } });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/meetings/M-48');
    });
    await screen.findByText('From Granola');
    expect(screen.queryByRole('textbox', { name: 'Summary' })).toBeNull();
    expect(writesTo('/summary')).toHaveLength(0);
  });

  it(
    'sends the version the draft was based on, so a change that arrives meanwhile is a 412, not an overwrite',
    { timeout: 15000 },
    async () => {
      await open('/meetings/M-41');
      const summary = within(await panel());
      await userEvent.click(await summary.findByRole('button', { name: 'Edit' }));
      const box = summary.getByRole('textbox', { name: 'Summary' });
      const based = mockMeetings.records.get('M-41')?.detail.version ?? 0;
      await userEvent.clear(box);
      await userEvent.type(box, 'My stale draft.');
      // Another person saves; a live refresh puts their version in the cache while this one is open.
      const record = mockMeetings.records.get('M-41');
      if (!record) throw new Error('fixture');
      record.detail.version += 1;
      await queryClient.refetchQueries({ predicate: (q) => q.queryKey[0] === 'meetings' });
      await userEvent.click(summary.getByRole('button', { name: 'Save' }));
      expect(await screen.findByRole('alert')).toHaveTextContent('This meeting changed');
      expect(writesTo('/summary')[0]?.ifMatch).toBe(`"${String(based)}"`);
      expect(summary.getByRole('textbox', { name: 'Summary' })).toHaveValue('My stale draft.');
      // The person has seen the conflict; the second save may use the fresh version.
      await userEvent.click(summary.getByRole('button', { name: 'Save' }));
      await waitFor(() => {
        expect(writesTo('/summary')).toHaveLength(2);
      });
      expect(writesTo('/summary')[1]?.ifMatch).toBe(`"${String(based + 1)}"`);
    },
  );

  it('has no Edit for someone who may not edit', async () => {
    await open('/meetings/M-41', { user: 1 });
    const summary = within(await panel());
    await summary.findByText(SUMMARY);
    expect(summary.queryByRole('button', { name: 'Edit' })).toBeNull();
  });

  it('shows the topics as tags that set the list search', async () => {
    const { router } = await open('/meetings/M-41');
    const summary = within(await panel());
    const tag = await summary.findByRole('button', { name: '#webinar' });
    expect(tag).toHaveAttribute('title', 'Find meetings about webinar');
    expect(summary.getByRole('button', { name: '#trial length' })).toBeVisible();
    await userEvent.click(tag);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ q: 'webinar' });
    });
    expect(screen.getByRole('searchbox', { name: 'Search meetings' })).toHaveValue('webinar');
    // Still on the same meeting and tab.
    expect(router.state.location.pathname).toBe('/meetings/M-41');
  });

  it('lists the chapters with their time, opening the transcript at that moment', async () => {
    await open('/meetings/M-41');
    const chapters = mockMeetings.records.get('M-41')?.detail.chapters ?? [];
    expect(chapters.length).toBeGreaterThan(1);
    const summary = within(await panel());
    expect(await summary.findByRole('heading', { name: 'Chapters' })).toBeVisible();
    const second = chapters[1];
    if (!second) throw new Error('fixture');
    const link = summary.getByRole('link', { name: new RegExp(second.title) });
    const href = new URL(link.getAttribute('href') ?? '', 'http://x.example');
    expect(href.pathname).toBe('/meetings/M-41');
    expect(href.searchParams.get('tab')).toBe('transcript');
    expect(href.searchParams.get('t')).toBe(String(second.start_ms / 1000));
    expect(link).toHaveTextContent(/^\d\d:\d\d/);
  });

  it('opens the Transcript tab from a chapter', async () => {
    const { router } = await open('/meetings/M-41');
    const summary = within(await panel());
    const links = await summary.findAllByRole('link', { name: /^\d\d:\d\d/ });
    await userEvent.click(links[1] as HTMLElement);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'transcript' });
    });
    expect(await screen.findByRole('tabpanel', { name: 'Transcript' })).toBeVisible();
  });

  it('shows what is linked to the meeting', async () => {
    await open('/meetings/M-41');
    const linked = within(await screen.findByRole('region', { name: 'Linked' }));
    expect(linked.getByRole('link', { name: /T-4/ })).toBeVisible();
  });

  it('leaves out the Linked section when nothing is linked', async () => {
    await open('/meetings/M-48');
    await screen.findByRole('tabpanel', { name: 'Summary' });
    await screen.findByText('From Granola');
    expect(screen.queryByRole('region', { name: 'Linked' })).toBeNull();
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/meetings/M-41');
    await within(await panel()).findByText(SUMMARY);
    expect(await runAxe(container)).toEqual([]);
  });
});
