import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DealCard } from './DealCard';
import { BoardStoryProvider, storyCard, storyNow, storyUnit, storyZone } from './board-story';

const mocks = vi.hoisted(() => ({ tasks: true }));

// The install state of Tasks (PL7): the SDK hook answers from the test.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? mocks.tasks : true),
}));

beforeEach(() => {
  mocks.tasks = true;
});

describe('Deal card with Tasks off (PL7)', () => {
  const clock = { now: storyNow, zone: storyZone, unit: storyUnit };
  const card = storyCard({ meeting_count: 3, task_count: 2 });

  it('shows the next action and the task count while Tasks is enabled', () => {
    render(<DealCard card={card} {...clock} />, { wrapper: BoardStoryProvider });
    expect(screen.getByLabelText('2 tasks')).toBeInTheDocument();
    expect(screen.getByText(/^Meeting · /)).toBeInTheDocument();
  });

  it('hides the next action and the task count, and keeps the meeting count', () => {
    mocks.tasks = false;
    render(<DealCard card={card} {...clock} />, { wrapper: BoardStoryProvider });
    expect(screen.queryByLabelText(/task/)).toBeNull();
    expect(screen.queryByText(/^Meeting · /)).toBeNull();
    expect(screen.getByLabelText('3 meetings')).toBeInTheDocument();
  });
});
