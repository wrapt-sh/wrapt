import { screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { mockLinkItem, mockLinks } from '@/mocks/links';
import { mockMeetings } from '@/mocks/meetings';
import { mockTasks } from '@/mocks/tasks';
import { runAxe } from '../axe';
import { freezeClock, open, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

const rail = () => screen.findByRole('complementary', { name: 'Meeting details' });
const section = async (name: string) => {
  const aside = await rail();
  return within(
    (await within(aside).findByRole('heading', { name })).closest('section') as HTMLElement,
  );
};

describe('the details rail (CC2b G9.5, D23)', () => {
  it('has the mockup sections for an internal meeting', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const aside = within(await rail());
    await aside.findByText('Team meeting');
    const names = aside.getAllByRole('heading').map((h) => h.textContent);
    expect(names).toEqual([
      'Meeting type',
      'Platform',
      'Date and time',
      expect.stringMatching(/^Participants/),
      'Decisions',
      expect.stringMatching(/^Tasks/),
    ]);
    expect(aside.queryByRole('heading', { name: 'Customer' })).toBeNull();
  });

  it('says the type, the platform, the date, the time and the length', async () => {
    freezeClock();
    await open('/meetings/M-41');
    expect(await (await section('Meeting type')).findByText('Team meeting')).toBeVisible();
    expect((await section('Meeting type')).getByText('Internal')).toBeVisible();
    expect((await section('Platform')).getByText('Google Meet')).toBeVisible();
    const when = await section('Date and time');
    expect(when.getByText('Tue, Oct 20, 2026')).toBeVisible();
    expect(when.queryByText(/today/)).toBeNull();
    expect(when.getByText(/^\d\d:\d\d–\d\d:\d\d/)).toBeVisible();
    expect(when.getByText('· 42 min')).toBeVisible();
  });

  it('calls a meeting with people outside a customer call, external', async () => {
    freezeClock();
    await open('/meetings/M-46');
    const type = await section('Meeting type');
    expect(await type.findByText('Customer call')).toBeVisible();
    expect(type.getByText('External')).toBeVisible();
  });

  it('adds "today" to the date of a call from today', async () => {
    freezeClock();
    await open('/meetings/M-48');
    expect(await (await section('Date and time')).findByText(/· today/)).toBeVisible();
  });

  it('lists the participants by name with their count, and the domain of outside people', async () => {
    freezeClock();
    await open('/meetings/M-46');
    const people = await section('Participants 3');
    expect(await people.findByText('Maya Lind')).toBeVisible();
    expect(people.getByText('Tom Becker')).toBeVisible();
    expect(people.getByText('larkspur.example')).toBeVisible();
    expect(people.queryByText(/[0-9a-f]{8}-[0-9a-f]{4}/)).toBeNull();
  });

  it('lists the decisions and leaves out the dismissed one', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const decisions = await section('Decisions');
    expect(
      await decisions.findByText('Extend the pricing test to 21 days; no early call'),
    ).toBeVisible();
    expect(decisions.getAllByRole('listitem')).toHaveLength(3);
    expect(decisions.queryByText('Skip the second webinar date')).toBeNull();
  });

  it('says "None recorded" when there are no decisions', async () => {
    freezeClock();
    await open('/meetings/M-47');
    expect(await (await section('Decisions')).findByText('None recorded')).toBeVisible();
  });

  it('shows the tasks of the action items with their count, title and status', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const tasks = await section('Tasks 2');
    const chip = await tasks.findByRole('link', { name: /T-21/ });
    expect(chip).toBeVisible();
    // Each row carries the status of the task, quietly.
    await vi.waitFor(() => {
      expect(
        tasks.getAllByText(/^(Backlog|To do|In progress|In review|Done|Canceled|Suggested)$/),
      ).toHaveLength(2);
    });
  });

  it('never shows a bare task key: a task that cannot be read shows the action item text', async () => {
    freezeClock();
    mockTasks.items.delete('T-22');
    await open('/meetings/M-41');
    const tasks = await section('Tasks 2');
    const chip = await tasks.findByRole('link', { name: /T-22/ });
    await vi.waitFor(() => {
      expect(chip).toHaveTextContent(/Write the trial-length test proposal/);
    });
  });

  it('shows the notes that link to the meeting, and leaves out empty Tasks and Notes', async () => {
    freezeClock();
    mockLinks.incoming.set('M-41', [mockLinkItem('N-4', 'mentions')]);
    await open('/meetings/M-41');
    const notes = await section('Notes 1');
    expect(await notes.findByRole('link', { name: /N-4/ })).toBeVisible();
  });

  it('has no Tasks or Notes section when there are none', async () => {
    freezeClock();
    await open('/meetings/M-47');
    const aside = within(await rail());
    await aside.findByText('None recorded');
    expect(aside.queryByRole('heading', { name: /^Tasks/ })).toBeNull();
    expect(aside.queryByRole('heading', { name: /^Notes/ })).toBeNull();
  });

  it('shows the same rail for a meeting that was not imported, without content', async () => {
    freezeClock();
    expect(mockMeetings.records.get('M-39')?.detail.import.decision).toBe('skip');
    await open('/meetings/M-39');
    const people = await section('Participants 3');
    expect(await people.findByText('Maya Lind')).toBeVisible();
    expect((await section('Decisions')).getByText('None recorded')).toBeVisible();
  });

  it('has no serious accessibility violations', async () => {
    freezeClock();
    const { container } = await open('/meetings/M-41');
    await (
      await section('Decisions')
    ).findByText('Extend the pricing test to 21 days; no early call');
    expect(await runAxe(container)).toEqual([]);
  });
});
