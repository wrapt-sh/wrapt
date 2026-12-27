import { cleanup, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

interface Answer {
  data: unknown;
  isError: boolean;
  isPlaceholderData: boolean;
}
const answers = new Map<string, Answer>();
const requests: string[] = [];
const DIRECTORY: Record<string, string> = { 'u-maya': 'Maya Lind', 'u-tom': 'Tom Becker' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: (ref: string) => {
    requests.push(ref);
    return answers.get(ref) ?? { data: undefined, isError: false, isPlaceholderData: false };
  },
  PersonName: ({ userId }: { userId: string }): ReactNode => (
    <span>{DIRECTORY[userId] ?? 'Unknown person'}</span>
  ),
}));

const { LoopChipIcon, LoopHoverCard } = await import('./refs');

const LOOP = {
  ref: 'L-3',
  key: 'L-3',
  name: 'Weekly product digest',
  status: 'active',
  owner_id: 'u-maya',
  last_run: { status: 'needs_review', at: '2026-10-20T09:14:00Z' },
  detail: {
    current: {
      definition: { triggers: [{ kind: 'cron', cron: '0 11 * * 1', timezone: 'UTC' }] },
    },
    draft: null,
    next_fires: ['2099-01-05T11:00:00Z'],
  },
};

const RUN = {
  ref: 'L-3/run-42',
  version: 0,
  run: {
    ref: 'L-3/run-42',
    loop_key: 'L-3',
    number: 42,
    status: 'failed',
    queued_at: '2026-10-20T09:14:00Z',
    started_at: '2026-10-20T09:14:05Z',
    finished_at: '2026-10-20T09:16:45Z',
  },
  outputs: [],
};

const answer = (ref: string, data: unknown, extra: Partial<Answer> = {}): void => {
  answers.set(ref, { data, isError: false, isPlaceholderData: false, ...extra });
};

beforeEach(() => {
  answers.clear();
  requests.length = 0;
});
afterEach(cleanup);

describe('the chip icon (AG7b F1)', () => {
  it.each([
    'draft',
    'active',
    'paused',
    'archived',
    'queued',
    'running',
    'succeeded',
    'needs_review',
    'failed',
    'timed_out',
    'skipped',
    'cancelled',
    'test',
  ])('draws a glyph for %s that carries its status', (status) => {
    const { container } = render(<LoopChipIcon status={status} />);
    expect(container.querySelector('svg')).not.toBeNull();
    expect(container.querySelector(`[data-status="${status}"]`)).not.toBeNull();
  });

  it('draws a neutral glyph without a status', () => {
    const { container } = render(<LoopChipIcon status={null} />);
    expect(container.querySelector('svg')).not.toBeNull();
  });

  it('tells a loop glyph from a run glyph', () => {
    const loop = render(<LoopChipIcon status="active" />).container.innerHTML;
    cleanup();
    const run = render(<LoopChipIcon status="succeeded" />).container.innerHTML;
    expect(loop).not.toBe(run);
  });
});

describe('the loop hover card (AG7b F1)', () => {
  it('shows a loading line first and an error line when the read fails', () => {
    const { unmount } = render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
    unmount();
    answers.set('L-3', { data: undefined, isError: true, isPlaceholderData: false });
    render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText(/could not load this loop/i)).toBeTruthy();
  });

  it('waits for the full loop while only a list row is cached', () => {
    answer('L-3', { ref: 'L-3', name: 'Weekly product digest' }, { isPlaceholderData: true });
    render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
  });

  it('shows the name, status, trigger, owner and last run', () => {
    answer('L-3', LOOP);
    render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText('Weekly product digest')).toBeTruthy();
    expect(screen.getByText('Active')).toBeTruthy();
    expect(screen.getByText(/Mondays at 11:00/)).toBeTruthy();
    expect(screen.getByText('Maya Lind')).toBeTruthy();
    expect(screen.getByText(/Last run/).textContent).toMatch(/Needs review/);
    expect(screen.queryByText(/u-maya/)).toBeNull();
  });

  it('says a draft or a never-run loop has no run yet', () => {
    answer('L-3', { ...LOOP, status: 'draft', last_run: null });
    render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText('Draft')).toBeTruthy();
    expect(screen.getByText(/No runs yet/)).toBeTruthy();
  });

  it('says a loop without a schedule runs when started', () => {
    answer('L-3', {
      ...LOOP,
      detail: { ...LOOP.detail, current: { definition: { triggers: [{ kind: 'manual' }] } } },
    });
    render(<LoopHoverCard refId="L-3" />);
    expect(screen.getByText('Runs when started')).toBeTruthy();
  });
});

describe('the run hover card (AG7b F1)', () => {
  it('shows "Run of <name>", the status, the time and how long it took', () => {
    answer('L-3/run-42', RUN);
    answer('L-3', LOOP);
    render(<LoopHoverCard refId="L-3/run-42" />);
    expect(screen.getByText('Run of Weekly product digest')).toBeTruthy();
    expect(screen.getByText('Failed')).toBeTruthy();
    expect(screen.getByText(/Oct 20/)).toBeTruthy();
    expect(screen.getByText(/Took 2m 40s/)).toBeTruthy();
  });

  it('falls back to the loop key while the loop is not loaded', () => {
    answer('L-3/run-42', RUN);
    render(<LoopHoverCard refId="L-3/run-42" />);
    expect(screen.getByText('Run of L-3')).toBeTruthy();
  });

  it('shows no duration for a run that has not finished', () => {
    answer('L-3/run-42', {
      ...RUN,
      run: { ...RUN.run, status: 'running', finished_at: null },
    });
    answer('L-3', LOOP);
    render(<LoopHoverCard refId="L-3/run-42" />);
    expect(screen.getByText('Running')).toBeTruthy();
    expect(screen.queryByText(/Took/)).toBeNull();
  });
});
