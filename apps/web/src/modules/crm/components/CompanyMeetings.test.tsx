import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { CompanyMeetings } from './CompanyMeetings';
import { DealCard } from './DealCard';
import { BoardStoryProvider, storyCard, storyNow, storyUnit, storyZone } from './board-story';

const mocks = vi.hoisted(() => ({ asked: [] as string[], meetings: true }));

// The install state of Meetings (PL5): the SDK hook answers from the test, and records what it
// was asked, so the call sites are proven to gate on the `meetings` plugin and nothing else.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => {
    mocks.asked.push(plugin);
    return plugin === 'meetings' ? mocks.meetings : true;
  },
}));

beforeEach(() => {
  mocks.asked = [];
  mocks.meetings = true;
});

describe('Company meetings panel with Meetings off (PL5)', () => {
  it('shows the section while Meetings is enabled', () => {
    render(<CompanyMeetings company="C-1" />);
    expect(screen.getByText('Meetings')).toBeInTheDocument();
    expect(screen.getByText(/No calls yet/)).toBeInTheDocument();
    expect(mocks.asked).toContain('meetings');
  });

  it('draws nothing and links to nothing while Meetings is not enabled', () => {
    mocks.meetings = false;
    const { container } = render(<CompanyMeetings company="C-1" />);
    expect(container).toBeEmptyDOMElement();
    expect(screen.queryByText('Meetings')).toBeNull();
  });
});

describe('Deal card meeting count with Meetings off (PL5)', () => {
  const clock = { now: storyNow, zone: storyZone, unit: storyUnit };
  const card = storyCard({ meeting_count: 3, task_count: 2 });

  it('shows the meeting count while Meetings is enabled', () => {
    render(<DealCard card={card} {...clock} />, { wrapper: BoardStoryProvider });
    expect(screen.getByLabelText('3 meetings')).toBeInTheDocument();
  });

  it('hides the meeting count and keeps the task count while Meetings is not enabled', () => {
    mocks.meetings = false;
    render(<DealCard card={card} {...clock} />, { wrapper: BoardStoryProvider });
    expect(screen.queryByLabelText(/meeting/)).toBeNull();
    expect(screen.getByLabelText('2 tasks')).toBeInTheDocument();
  });
});
