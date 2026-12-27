import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { setMockSeriesOrganiser } from '@/mocks/meetings';
import { meetingId } from '@/mocks/meetings-fixtures';
import { freezeClock, open, setupMeetingsWorld, writesTo } from './harness';

/* Series in the rail and the follow-ups in the Summary (CC3b S4, M2). */
setupMeetingsWorld();

const SERIES = meetingId(900);
const rail = () => screen.findByRole('complementary', { name: 'Meeting details' });
const section = async (name: string | RegExp) => {
  const aside = await rail();
  return within(
    (await within(aside).findByRole('heading', { name })).closest('section') as HTMLElement,
  );
};
const settings = async () => {
  const series = await section('Series');
  await userEvent.click(await series.findByRole('button', { name: 'Series settings' }));
  return screen;
};
const seriesWrites = () => writesTo('/meetings/series/' + SERIES);

describe('rail_shows_the_series', () => {
  it('names the series of a recurring meeting, with a settings menu', async () => {
    freezeClock();
    await open('/meetings/M-48');
    const series = await section('Series');
    expect(await series.findByText('Weekly planning')).toBeVisible();
    expect(series.getByRole('button', { name: 'Series settings' })).toBeVisible();
  });

  it('has no Series section for a meeting outside a series', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const aside = within(await rail());
    await aside.findByText('Team meeting');
    expect(aside.queryByRole('heading', { name: 'Series' })).toBeNull();
  });
});

describe('series_settings_menu', () => {
  it('shows the current settings: default import, the others off', async () => {
    freezeClock();
    await open('/meetings/M-48');
    await settings();
    expect(await screen.findByRole('menuitemradio', { name: 'Import as usual' })).toBeChecked();
    expect(screen.getByRole('menuitemradio', { name: 'Import as private' })).not.toBeChecked();
    expect(screen.getByRole('menuitemradio', { name: "Don't import" })).not.toBeChecked();
    expect(screen.getByRole('menuitemcheckbox', { name: '1:1 as standard' })).not.toBeChecked();
    expect(
      screen.getByRole('menuitemcheckbox', { name: 'Create tasks automatically' }),
    ).not.toBeChecked();
  });

  it('PATCHes the import mode with If-Match, and the menu shows the new mode', async () => {
    freezeClock();
    await open('/meetings/M-48');
    await settings();
    await userEvent.click(await screen.findByRole('menuitemradio', { name: 'Import as private' }));
    await waitFor(() => {
      expect(seriesWrites()).toHaveLength(1);
    });
    expect(seriesWrites()[0]?.method).toBe('PATCH');
    expect(seriesWrites()[0]?.body).toEqual({ import_mode: 'private' });
    expect(seriesWrites()[0]?.ifMatch).toMatch(/^"\d+"$/);
    await settings();
    expect(await screen.findByRole('menuitemradio', { name: 'Import as private' })).toBeChecked();
  });

  it('PATCHes "1:1 as standard" and "Create tasks automatically"', async () => {
    freezeClock();
    await open('/meetings/M-48');
    await settings();
    await userEvent.click(await screen.findByRole('menuitemcheckbox', { name: '1:1 as standard' }));
    await waitFor(() => {
      expect(seriesWrites()).toHaveLength(1);
    });
    expect(seriesWrites()[0]?.body).toEqual({ one_on_one_standard: true });
    await settings();
    await userEvent.click(
      await screen.findByRole('menuitemcheckbox', { name: 'Create tasks automatically' }),
    );
    await waitFor(() => {
      expect(seriesWrites()).toHaveLength(2);
    });
    expect(seriesWrites()[1]?.body).toEqual({ auto_create_tasks: true });
  });

  it('lets an admin who is not the organiser change the import, not the automatic tasks', async () => {
    freezeClock();
    // Tom organises the series; Maya is an admin.
    setMockSeriesOrganiser(SERIES, MOCK_USERS[1]?.user.id ?? '');
    await open('/meetings/M-48', { user: 0 });
    await settings();
    expect(await screen.findByRole('menuitemradio', { name: 'Import as private' })).toBeEnabled();
    const auto = screen.getByRole('menuitemcheckbox', { name: 'Create tasks automatically' });
    expect(auto).toHaveAttribute('aria-disabled', 'true');
    expect(auto).toHaveAccessibleDescription(/organiser/i);
  });

  it('lets an attendee only make the import stricter', async () => {
    freezeClock();
    // Tom attends the weekly planning; Maya organises it.
    await open('/meetings/M-48', { user: 1 });
    await settings();
    expect(await screen.findByRole('menuitemradio', { name: 'Import as private' })).toBeEnabled();
    expect(screen.getByRole('menuitemradio', { name: "Don't import" })).toBeEnabled();
    const one = screen.getByRole('menuitemcheckbox', { name: '1:1 as standard' });
    expect(one).toHaveAttribute('aria-disabled', 'true');
    expect(one).toHaveAccessibleDescription(/organiser or an admin/i);
  });
});

describe('follow_ups_from_last_time', () => {
  it('lists last time’s open items in the Summary, with the task and its state', async () => {
    freezeClock();
    await open('/meetings/M-48');
    const heading = await screen.findByRole('heading', { name: 'Follow-ups from last time' });
    const list = within(heading.closest('section') as HTMLElement);
    expect(list.getByText('Share the pricing test proposal with finance')).toBeVisible();
    expect(list.getByText('Book the second webinar date')).toBeVisible();
    // The first still has an open task; the second is done.
    expect(list.getByText('Still open')).toBeVisible();
    expect(list.getByText('Done')).toBeVisible();
    expect(list.getByRole('link', { name: /T-21|Pricing/ })).toBeVisible();
  });

  it('is not there for a meeting without follow-ups', async () => {
    freezeClock();
    await open('/meetings/M-41');
    await screen.findByRole('heading', { level: 2, name: /./ });
    await screen.findByRole('tab', { name: /Summary/ });
    expect(screen.queryByRole('heading', { name: 'Follow-ups from last time' })).toBeNull();
  });
});
