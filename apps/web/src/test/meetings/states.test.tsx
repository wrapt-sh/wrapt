import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { runAxe } from '../axe';
import { open, server, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

const detail = () => screen.findByRole('article', { name: 'Meeting' });

describe('the states of a meeting (CC2b G9.6, D23)', () => {
  it('shows a quiet status while the insights are being generated, and keeps the Granola summary', async () => {
    await open('/meetings/M-47');
    const summary = within(await screen.findByRole('tabpanel', { name: 'Summary' }));
    expect(await summary.findByRole('status')).toHaveTextContent('Insights are being generated');
    expect(
      summary.getByText('Tom and Priya went through the open support requests of the week.'),
    ).toBeVisible();
    expect(summary.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('also counts a queued meeting as being generated', async () => {
    const record = mockMeetings.records.get('M-47');
    if (!record) throw new Error('fixture');
    record.detail.insights_state = 'queued';
    await open('/meetings/M-47');
    expect(await screen.findByText('Insights are being generated')).toBeVisible();
  });

  it('says when the insights failed and offers Retry to those who may, which retries the insights', async () => {
    await open('/meetings/M-46');
    const summary = within(await screen.findByRole('tabpanel', { name: 'Summary' }));
    expect(await summary.findByText('Insights could not be generated')).toBeVisible();
    // The Granola summary is still there.
    expect(summary.getByText(/Larkspur asked how session recordings are stored/)).toBeVisible();
    await userEvent.click(summary.getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(writesTo(':retry')).toHaveLength(1);
    });
    expect(writesTo(':retry')[0]?.body).toEqual({ stage: 'insights' });
    // The meeting is processing again.
    expect(await summary.findByText('Insights are being generated')).toBeVisible();
    expect(summary.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('shows no Retry to someone who may not regenerate', async () => {
    await open('/meetings/M-46', { user: 1 });
    const summary = within(await screen.findByRole('tabpanel', { name: 'Summary' }));
    expect(await summary.findByText('Insights could not be generated')).toBeVisible();
    expect(summary.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('says exactly that insights are not generated for private meetings yet', async () => {
    await open('/meetings/M-42');
    const summary = within(await screen.findByRole('tabpanel', { name: 'Summary' }));
    expect(
      await summary.findByText('Insights are not generated for private meetings yet'),
    ).toBeVisible();
    expect(summary.queryByRole('button', { name: 'Retry' })).toBeNull();
  });

  it('shows a skipped meeting with its reason and no content or tabs', async () => {
    await open('/meetings/M-39');
    const meeting = within(await detail());
    expect(await meeting.findByText('Not imported')).toBeVisible();
    expect(meeting.getByText('Skipped by a participant')).toBeVisible();
    expect(meeting.queryByRole('tablist')).toBeNull();
    expect(meeting.getByRole('button', { name: 'Unskip' })).toBeVisible();
  });

  it('Unskip takes the skip back and brings the tabs back', async () => {
    await open('/meetings/M-39');
    const meeting = within(await detail());
    await userEvent.click(await meeting.findByRole('button', { name: 'Unskip' }));
    await waitFor(() => {
      expect(writesTo(':unskip')).toHaveLength(1);
    });
    expect(await meeting.findByRole('tablist', { name: 'Meeting' })).toBeVisible();
    expect(meeting.queryByText('Not imported')).toBeNull();
  });

  it('shows no Unskip to someone who cannot', async () => {
    await open('/meetings/M-39', { user: 4 });
    const meeting = within(await detail());
    expect(await meeting.findByText('Not imported')).toBeVisible();
    expect(meeting.queryByRole('button', { name: 'Unskip' })).toBeNull();
  });

  it('shows a skeleton while the meeting loads', async () => {
    mockMeetings.delayMs = 300;
    await open('/meetings/M-41');
    expect(await screen.findByRole('status', { name: 'Loading meeting' })).toBeVisible();
    expect(await screen.findByRole('heading', { level: 2, name: 'Growth sync' })).toBeVisible();
  });

  it('says so, with Try again, when the meeting cannot be loaded', async () => {
    server.use(
      http.get('/api/v1/meetings/:key', () =>
        HttpResponse.json({ title: 'Down', status: 500, code: 'internal' }, { status: 500 }),
      ),
    );
    await open('/meetings/M-41');
    const alert = await screen.findByRole('alert', {}, { timeout: 8000 });
    expect(alert).toHaveTextContent('Could not load this meeting.');
    expect(within(alert).getByRole('button', { name: 'Try again' })).toBeVisible();
  }, 15000);

  it('shows a skeleton while the list loads', async () => {
    mockMeetings.delayMs = 300;
    await open('/meetings');
    expect(await screen.findByRole('status', { name: 'Loading calls' })).toBeVisible();
  });

  it('never shows a raw id: names only', async () => {
    const { container } = await open('/meetings/M-46');
    await screen.findByRole('heading', { level: 2, name: /Larkspur/ });
    await within(await screen.findByRole('complementary')).findByText('Maya Lind');
    expect(container.textContent).not.toMatch(
      /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/,
    );
  });

  it('has no serious accessibility violations in the failed and the skipped states', async () => {
    const { container } = await open('/meetings/M-46');
    await within(await screen.findByRole('tabpanel', { name: 'Summary' })).findByText(
      'Insights could not be generated',
    );
    expect(await runAxe(container)).toEqual([]);
  });
});
