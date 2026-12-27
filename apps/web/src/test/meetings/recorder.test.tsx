import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { mockMeetings } from '@/mocks/meetings';
import { mockState } from '@/mocks/state';
import { runAxe } from '../axe';
import { freezeClock, open, server, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

const TOM = { user: 1 };
const OMAR = { user: 4 };
const panel = (name: string) => screen.findByRole('region', { name });
const setting = (key: string) => {
  const s = mockState.system.settings.find((x) => x.key === key);
  if (!s) throw new Error(`no setting ${key}`);
  return s;
};
const HOSTED = 'meetings.rules.import_hosted_by_others';
const MARKERS = 'meetings.rules.opt_out_markers';
const ACTION = 'meetings.rules.opt_out_action';

describe('the Recorder: Connected and Imports (CC2b G10.2)', () => {
  it('shows the four panels of the mockup, with Imports in place of Storage', async () => {
    await open('/meetings/recorder');
    for (const name of ['Connected', 'Next meetings', 'Imports', 'Rules'])
      expect(await panel(name)).toBeVisible();
    expect(screen.queryByRole('region', { name: 'Storage' })).toBeNull();
  });

  it('lists Granola and Google Calendar with what they are for and their state', async () => {
    await open('/meetings/recorder');
    const rows = within(await panel('Connected'));
    const granola = within(rows.getByRole('listitem', { name: 'Granola' }));
    expect(granola.getByText(/meeting notes/i)).toBeVisible();
    expect(granola.getByText('Connected')).toBeVisible();
    const google = within(rows.getByRole('listitem', { name: 'Google Calendar' }));
    expect(google.getByText('Connected')).toBeVisible();
  });

  it('says when a connection is missing or needs attention, with a link to where it is fixed', async () => {
    mockMeetings.recorder.connections = [
      { provider: 'granola', status: 'attention' },
      { provider: 'google', status: 'not_connected' },
    ];
    await open('/meetings/recorder');
    const rows = within(await panel('Connected'));
    const granola = within(await rows.findByRole('listitem', { name: 'Granola' }));
    expect(granola.getByText('Needs attention')).toBeVisible();
    expect(granola.getByRole('link', { name: 'Reconnect' })).toHaveAttribute(
      'href',
      '/admin/integrations',
    );
    const google = within(rows.getByRole('listitem', { name: 'Google Calendar' }));
    expect(google.getByText('Not connected')).toBeVisible();
    expect(google.getByRole('link', { name: 'Connect' })).toHaveAttribute(
      'href',
      '/settings/connections',
    );
  });

  it('gives a member no link to the admin integrations', async () => {
    mockMeetings.recorder.connections = [
      { provider: 'granola', status: 'attention' },
      { provider: 'google', status: 'connected' },
    ];
    await open('/meetings/recorder', TOM);
    const granola = within((await panel('Connected')).querySelector('li') as HTMLElement);
    expect(await granola.findByText('Needs attention')).toBeVisible();
    expect(granola.queryByRole('link')).toBeNull();
  });

  it('counts what was imported, what failed and what was not imported in 30 days', async () => {
    await open('/meetings/recorder');
    const imports = within(await panel('Imports'));
    expect(await imports.findByText('Imported (30 days)')).toBeVisible();
    const recorder = mockMeetings.recorder;
    expect(imports.getByText('Imported (30 days)').nextElementSibling).toHaveTextContent(
      String(recorder.imported_30d),
    );
    expect(imports.getByText('Failed').nextElementSibling).toHaveTextContent(
      String(recorder.failed_30d),
    );
    expect(imports.getByText('Not imported').nextElementSibling).toHaveTextContent(
      String(recorder.skipped_30d),
    );
  });
});

describe('the Recorder: Next meetings (CC2b G10.2)', () => {
  it('lists the upcoming meetings by start with the day, title, platform and decision', async () => {
    freezeClock();
    await open('/meetings/recorder');
    const rows = within(await panel('Next meetings'));
    const items = await rows.findAllByRole('listitem');
    expect(items.map((r) => r.textContent)).toEqual([
      expect.stringContaining('Kestrel Robotics: intro call'),
      expect.stringContaining('All-hands'),
    ]);
    const first = within(items[0] as HTMLElement);
    expect(first.getByText('Tomorrow 11:00')).toBeVisible();
    expect(first.getByText('Google Meet')).toBeVisible();
    expect(first.getByText('Will import')).toBeVisible();
    // The upcoming meetings are not in the Calls list, so the rows are not links.
    expect(first.queryByRole('link')).toBeNull();
  });

  it('skips a meeting with the switch and takes the skip back', async () => {
    freezeClock();
    await open('/meetings/recorder', TOM);
    const row = async () =>
      within(
        (await within(await panel('Next meetings')).findAllByRole('listitem'))[0] as HTMLElement,
      );
    const toggle = await (
      await row()
    ).findByRole('switch', {
      name: "Don't import Kestrel Robotics: intro call",
    });
    await waitFor(() => {
      expect(toggle).not.toHaveAttribute('aria-disabled', 'true');
    });
    expect(toggle).not.toBeChecked();
    await userEvent.click(toggle);
    await waitFor(() => {
      expect(writesTo(':skip')).toHaveLength(1);
    });
    expect(writesTo(':skip')[0]?.body).toEqual({ reason: 'manual_skip' });
    expect(writesTo(':skip')[0]?.ifMatch).toMatch(/^"\d+"$/);
    expect(await (await row()).findByText(/^Not imported/)).toBeVisible();
    expect(
      await (await row()).findByRole('switch', { name: /Don't import Kestrel/ }),
    ).toBeChecked();
    await userEvent.click(await (await row()).findByRole('switch', { name: /Don't import/ }));
    await waitFor(() => {
      expect(writesTo(':unskip')).toHaveLength(1);
    });
    expect(await (await row()).findByText('Will import')).toBeVisible();
  });

  it('disables the switch for someone who may not skip the meeting, and says why', async () => {
    freezeClock();
    await open('/meetings/recorder', OMAR);
    const toggle = await within(await panel('Next meetings')).findAllByRole('switch');
    await waitFor(() => {
      expect(toggle[0]).toHaveAttribute('aria-disabled', 'true');
    });
    expect(toggle[0]).toHaveAttribute('title', expect.stringMatching(/owner or an invited/i));
  });

  it('says why the switch of a meeting the rules skipped is disabled', async () => {
    freezeClock();
    for (const r of mockMeetings.records.values())
      if (r.detail.import.status === 'scheduled')
        r.detail.import = { ...r.detail.import, decision: 'skip', reason: 'declined' };
    await open('/meetings/recorder', TOM);
    const toggles = await within(await panel('Next meetings')).findAllByRole('switch');
    for (const toggle of toggles) {
      await waitFor(() => {
        expect(toggle).toHaveAttribute('aria-disabled', 'true');
      });
      expect(toggle).toHaveAttribute('title', expect.stringMatching(/cannot be undone here/i));
    }
  });

  it('says quietly that there is nothing coming', async () => {
    for (const [key, r] of mockMeetings.records)
      if (r.detail.import.status === 'scheduled') mockMeetings.records.delete(key);
    await open('/meetings/recorder');
    expect(
      await within(await panel('Next meetings')).findByText(
        'No upcoming meetings with a video link.',
      ),
    ).toBeVisible();
  });
});

describe('the Recorder: Rules (CC2b G10.2)', () => {
  it('shows the M0 rules: the editable ones with their state, the fixed ones on and locked', async () => {
    await open('/meetings/recorder');
    const rules = within(await panel('Rules'));
    const hosted = await rules.findByRole('switch', {
      name: 'Import meetings hosted by others',
    });
    expect(hosted).toBeChecked();
    expect(hosted).not.toHaveAttribute('aria-disabled', 'true');
    for (const name of [
      'Private calendar events are imported as private',
      'Internal 1:1s are imported as private',
      'Meetings every internal invitee declined are not imported',
    ]) {
      const fixed = rules.getByRole('switch', { name });
      expect(fixed).toBeChecked();
      expect(fixed).toHaveAttribute('aria-disabled', 'true');
    }
    // The mockup's `.switch` (26 x 15 px) and a divider above every rule, the first included.
    expect(hosted).toHaveClass('w-6.5', 'h-3.75');
    expect(hosted.closest('.border-t')).not.toHaveClass('first:border-t-0');
    for (const name of ['Internal 1:1s are imported as private'])
      expect(rules.getByRole('switch', { name })).toHaveAttribute(
        'title',
        expect.stringMatching(/always on/i),
      );
    expect(rules.getByText('[no-record]')).toBeVisible();
    expect(rules.getByRole('button', { name: 'Make private' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(rules.getByRole('button', { name: "Don't import" })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('saves a switch through the admin settings with its version, at once on screen', async () => {
    await open('/meetings/recorder');
    const rules = within(await panel('Rules'));
    const hosted = await rules.findByRole('switch', { name: 'Import meetings hosted by others' });
    await userEvent.click(hosted);
    // Optimistic: the switch is off before the answer.
    expect(hosted).not.toBeChecked();
    await waitFor(() => {
      expect(setting(HOSTED).effective).toBe(false);
    });
    expect(setting(HOSTED).version).toBe(2);
    expect(
      await rules.findByRole('switch', { name: 'Import meetings hosted by others' }),
    ).not.toBeChecked();
  });

  it('saves the markers and the action', async () => {
    await open('/meetings/recorder');
    const rules = within(await panel('Rules'));
    await userEvent.type(
      await rules.findByRole('textbox', { name: 'Add a marker' }),
      'private{Enter}',
    );
    await waitFor(() => {
      expect(setting(MARKERS).effective).toEqual(['[no-record]', 'private']);
    });
    expect(await rules.findByText('private')).toBeVisible();
    await userEvent.click(rules.getByRole('button', { name: 'Remove [no-record]' }));
    await waitFor(() => {
      expect(setting(MARKERS).effective).toEqual(['private']);
    });
    await userEvent.click(rules.getByRole('button', { name: "Don't import" }));
    await waitFor(() => {
      expect(setting(ACTION).effective).toBe('skip');
    });
    expect(await rules.findByRole('button', { name: "Don't import" })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('puts the switch back and says so when the save fails', async () => {
    server.use(
      http.patch('/api/v1/admin/settings/:key', () =>
        HttpResponse.json({ code: 'internal', title: 'Down' }, { status: 500 }),
      ),
    );
    await open('/meetings/recorder');
    const rules = within(await panel('Rules'));
    const hosted = await rules.findByRole('switch', { name: 'Import meetings hosted by others' });
    takeNotifications();
    await userEvent.click(hosted);
    await waitFor(() => {
      expect(takeNotifications().map((n) => n.title)).toContain('Could not save the rule');
    });
    await waitFor(() => {
      expect(hosted).toBeChecked();
    });
    expect(setting(HOSTED).effective).toBe(true);
  });

  it('shows the rules to a member, but does not let them change them', async () => {
    await open('/meetings/recorder', TOM);
    const rules = within(await panel('Rules'));
    const hosted = await rules.findByRole('switch', { name: 'Import meetings hosted by others' });
    expect(hosted).toBeChecked();
    expect(hosted).toHaveAttribute('aria-disabled', 'true');
    expect(hosted).toHaveAttribute('title', 'Only an admin can change the rules');
    expect(rules.queryByRole('textbox', { name: 'Add a marker' })).toBeNull();
    expect(rules.queryByRole('button', { name: 'Remove [no-record]' })).toBeNull();
    expect(rules.getByRole('button', { name: 'Make private' })).toBeDisabled();
  });

  it('has no accessibility violations', async () => {
    freezeClock();
    const { container } = await open('/meetings/recorder');
    await within(await panel('Next meetings')).findAllByRole('listitem');
    expect(await runAxe(container)).toEqual([]);
  });
});
