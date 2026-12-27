import { cleanup, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Thread } from './types';

const entity: { data: unknown; isError: boolean } = { data: undefined, isError: false };
const plugins = vi.hoisted(() => ({ tasks: true }));
const DIRECTORY: Record<string, string> = { 'u-maya': 'Maya Lind' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: () => entity,
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? plugins.tasks : true),
  PersonName: ({ userId }: { userId: string }): ReactNode => (
    <span>{DIRECTORY[userId] ?? 'Unknown person'}</span>
  ),
  EntityChip: ({ refId, title }: { refId: string; title?: string }): ReactNode => (
    <span data-testid="chip">{`${refId} ${title ?? ''}`.trim()}</span>
  ),
}));
vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  Link: ({ to, params, children, ...rest }: Record<string, unknown> & { children?: ReactNode }) => (
    <a href={String(to).replace('$key', (params as { key: string }).key)} {...rest}>
      {children}
    </a>
  ),
}));

const { ThreadChipIcon, ThreadHoverCard, ThreadPeek } = await import('./refs');

const THREAD = {
  key: 'TH-1',
  title: 'Quality Check: failing tests',
  goal: 'Pick up T-205: list the failing tests in the Quality Check PR comment.',
  agent: 'claude',
  owner_id: 'u-maya',
  pill: 'running',
  status: 'running',
  task: {
    ref: 'T-205',
    title: 'Quality Check comment',
    state: 'active',
    chip_state: 'in_progress',
  },
  machine: { label: 'vm-7f2c' },
  last_activity_at: '2026-10-25T10:00:00.000Z',
} as unknown as Thread;

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  plugins.tasks = true;
});
afterEach(cleanup);

describe('the thread chip glyph', () => {
  it.each([
    ['running', 'Working'],
    ['idle', 'Idle'],
    ['suspended', 'Suspended'],
    ['queued', 'Queued'],
    ['done', 'Done'],
    ['failed', 'Failed'],
    ['provisioning', 'Starting'],
  ])('names the %s state', (status, label) => {
    render(<ThreadChipIcon status={status} />);
    expect(screen.getByRole('img', { name: label })).toBeTruthy();
  });

  it('renders without a status', () => {
    const { container } = render(<ThreadChipIcon status={null} />);
    expect(container.querySelector('svg')).toBeTruthy();
  });
});

describe('the hover card', () => {
  it('shows the title, pill, agent, owner and task chip', () => {
    entity.data = THREAD;
    render(<ThreadHoverCard refId="TH-1" />);
    expect(screen.getByText('Quality Check: failing tests')).toBeTruthy();
    expect(screen.getByText('Working')).toBeTruthy();
    expect(screen.getAllByText('Claude Code').length).toBeGreaterThan(0);
    expect(screen.getByText('Maya Lind')).toBeTruthy();
    expect(screen.getByTestId('chip').textContent).toBe('T-205 Quality Check comment');
  });

  it('shows the task as plain text, with no chip, while Tasks is not enabled (PL7)', () => {
    plugins.tasks = false;
    entity.data = THREAD;
    render(<ThreadHoverCard refId="TH-1" />);
    expect(screen.queryByTestId('chip')).toBeNull();
    expect(screen.getByText('Quality Check comment')).toBeTruthy();
  });

  it('says it is loading, and when the thread cannot be read', () => {
    const { rerender } = render(<ThreadHoverCard refId="TH-1" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
    entity.isError = true;
    rerender(<ThreadHoverCard refId="TH-1" />);
    expect(screen.getByText('Could not load this thread.')).toBeTruthy();
  });
});

describe('the peek', () => {
  it('shows the goal, machine, last activity and an Open thread link', () => {
    entity.data = THREAD;
    render(<ThreadPeek refId="TH-1" />);
    expect(screen.getByText(/list the failing tests/)).toBeTruthy();
    expect(screen.getByText('vm-7f2c')).toBeTruthy();
    expect(document.querySelector('time')?.getAttribute('datetime')).toBe(
      '2026-10-25T10:00:00.000Z',
    );
    expect(screen.getByRole('link', { name: 'Open thread' }).getAttribute('href')).toBe(
      '/threads/TH-1',
    );
  });

  it('copes with a summary row that lacks the detail fields', () => {
    entity.data = { ...THREAD, goal: undefined, machine: undefined, last_activity_at: undefined };
    render(<ThreadPeek refId="TH-1" />);
    expect(screen.getByText('Quality Check: failing tests')).toBeTruthy();
    expect(screen.queryByText('vm-7f2c')).toBeNull();
  });
});
