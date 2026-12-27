import { screen, within } from '@testing-library/react';
import { describe, expect, it, onTestFinished } from 'vitest';
import { renderApp } from '../render-app';
import { mockMeetings } from '@/mocks/meetings';
import { open, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

describe('meetings routes (CC2b G8.2, D22)', () => {
  it('mounts the four module routes in the generated tree', async () => {
    const { router } = await renderApp('/', { routeTree: 'real' });
    const paths = Object.keys(router.routesByPath);
    for (const expected of [
      '/meetings',
      '/meetings/$key',
      '/meetings/actions',
      '/meetings/recorder',
    ]) {
      expect(paths).toContain(expected);
    }
  });

  it('/meetings: the Meetings bar with Calls, Action items (N new) and Recorder', async () => {
    await open('/meetings');
    expect(await screen.findByRole('heading', { level: 1, name: 'Meetings' })).toBeVisible();
    const tabs = screen.getByRole('navigation', { name: 'Meetings sections' });
    const links = within(tabs).getAllByRole('link');
    expect(links.map((l) => l.getAttribute('href'))).toEqual([
      '/meetings',
      '/meetings/actions',
      '/meetings/recorder',
    ]);
    expect(links[0]).toHaveAttribute('aria-current', 'page');
    expect(await within(tabs).findByRole('link', { name: 'Action items 4 new' })).toBeVisible();
    expect(
      await screen.findByText('8 recorded · Granola and Google Calendar connected'),
    ).toBeVisible();
    expect(screen.getByRole('region', { name: 'Calls' })).toBeVisible();
  });

  it('the header pill says what M0 does and opens the Recorder', async () => {
    await open('/meetings');
    const pill = await screen.findByRole('link', { name: 'Importing from Granola' });
    expect(pill).toHaveAttribute('href', '/meetings/recorder');
  });

  it('the header pill is on Calls only (CC2b G10b.1)', async () => {
    await open('/meetings/actions');
    await screen.findByRole('region', { name: 'Action items from recorded calls' });
    expect(screen.queryByRole('link', { name: 'Importing from Granola' })).toBeNull();
    expect(screen.queryByRole('link', { name: 'Granola not connected' })).toBeNull();
  });

  it('no header pill on the Recorder tab (CC2b G10b.1)', async () => {
    await open('/meetings/recorder');
    await screen.findByRole('region', { name: 'Connected' });
    expect(screen.queryByRole('link', { name: 'Importing from Granola' })).toBeNull();
  });

  it('the pill follows the Granola connection: not connected is neutral, still opens the Recorder (CC2b G10b.1)', async () => {
    const before = mockMeetings.recorder.connections;
    onTestFinished(() => {
      mockMeetings.recorder.connections = before;
    });
    mockMeetings.recorder.connections = [
      { provider: 'granola', status: 'not_connected' },
      { provider: 'google', status: 'not_connected' },
    ];
    await open('/meetings');
    const pill = await screen.findByRole('link', { name: 'Granola not connected' });
    expect(pill).toHaveAttribute('href', '/meetings/recorder');
    expect(screen.queryByRole('link', { name: 'Importing from Granola' })).toBeNull();
    expect(screen.getByText('Nothing connected yet', { exact: false })).toBeVisible();
  });

  it('/meetings/actions: its own sub line, and not the meeting page', async () => {
    await open('/meetings/actions');
    expect(
      await screen.findByRole('region', { name: 'Action items from recorded calls' }),
    ).toBeVisible();
    expect(screen.getByText('Every action item from every recorded call')).toBeVisible();
    const tabs = screen.getByRole('navigation', { name: 'Meetings sections' });
    expect(within(tabs).getByRole('link', { name: /^Action items/ })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('/meetings/recorder: the connections in the sub line', async () => {
    await open('/meetings/recorder');
    expect(await screen.findByRole('region', { name: 'Connected' })).toBeVisible();
    expect(await screen.findByText('Granola and Google Calendar connected')).toBeVisible();
  });

  it('/meetings/$key loads the meeting and shows its title, under the Calls tab', async () => {
    await open('/meetings/M-41');
    expect(await screen.findByRole('heading', { level: 2, name: 'Growth sync' })).toBeVisible();
    const tabs = screen.getByRole('navigation', { name: 'Meetings sections' });
    expect(within(tabs).getByRole('link', { name: 'Calls' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('takes the tab, the moment and the capture from the URL and never fails on a bad one', async () => {
    const { router } = await open('/meetings/M-41?tab=bogus&t=soon');
    expect(await screen.findByRole('heading', { level: 2, name: 'Growth sync' })).toBeVisible();
    expect(router.state.location.pathname).toBe('/meetings/M-41');
    await router.navigate({
      to: '/meetings/$key',
      params: { key: 'M-41' },
      search: { tab: 'transcript', t: 130 },
    });
    expect(router.state.matches.at(-1)?.search).toEqual({ tab: 'transcript', t: 130 });
  });

  it('says so when the meeting does not exist or is private to others', async () => {
    await open('/meetings/M-999');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This meeting does not exist, or you cannot see it.',
    );
  });

  it('keeps a private meeting from someone who was not in it', async () => {
    await open('/meetings/M-42', { user: 4 });
    expect(await screen.findByRole('alert')).toHaveTextContent('does not exist');
  });

  it('adds Meetings to the module rail after Tasks', async () => {
    await open('/meetings');
    const menu = await screen.findByRole('navigation', { name: 'Modules' });
    const names = within(menu)
      .getAllByRole('link')
      .map((l) => l.textContent);
    expect(names.indexOf('Meetings')).toBe(names.indexOf('Tasks') + 1);
  });
});
