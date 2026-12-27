import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { raiseMockItem, seedMockMeetingInbox } from '@/mocks/inbox';
import { runAxe } from '../axe';
import { open, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

const me = MOCK_USERS[0]?.user.id ?? '';

describe('the Inbox renderers of Meetings (CC2b G10.4)', () => {
  it('names the meeting by its title, says the insights step failed and opens the meeting', async () => {
    seedMockMeetingInbox();
    await open('/inbox/all');
    const open_ = await screen.findByRole('link', { name: 'Open meeting' });
    expect(open_).toHaveAttribute('href', '/meetings/M-46');
    const line = within(open_.parentElement as HTMLElement);
    expect(await line.findByRole('link', { name: /Larkspur Bank: security review/ })).toBeVisible();
    expect(line.getByText('The insights step failed')).toBeVisible();
  });

  it('says the import failed when the import is what failed', async () => {
    raiseMockItem(me, {
      type_id: 'meetings.recording_failed',
      class: 'alert',
      severity: 'warn',
      title: 'Importing the recording of [[M-41]] failed',
      body_md: '',
      subject_ref: 'M-41',
      primary_action: 'open',
    });
    await open('/inbox/all');
    const open_ = await screen.findByRole('link', { name: 'Open meeting' });
    const line = within(open_.parentElement as HTMLElement);
    expect(await line.findByRole('link', { name: /Growth sync/ })).toBeVisible();
    expect(line.getByText('The import failed')).toBeVisible();
  });

  it('asks to connect Google Calendar with a link to My connections', async () => {
    raiseMockItem(me, {
      type_id: 'meetings.connect_calendar',
      class: 'action_item',
      severity: 'info',
      title: 'Connect your Google Calendar',
      body_md: '',
      subject_ref: null,
      primary_action: 'open',
    });
    await open('/inbox/all');
    expect(await screen.findByText('Connect your Google Calendar')).toBeVisible();
    const link = await screen.findByRole('link', { name: 'Connect Google Calendar' });
    expect(link).toHaveAttribute('href', '/settings/connections');
  });

  it('has no accessibility violations', async () => {
    seedMockMeetingInbox();
    const { container } = await open('/inbox/all');
    await screen.findByRole('link', { name: 'Open meeting' });
    expect(await runAxe(container)).toEqual([]);
  });
});
