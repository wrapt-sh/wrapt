import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen } from '@testing-library/react';
import type { AnchorHTMLAttributes, ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ThreadSummary } from '../types';
import { ThreadList } from './ThreadList';
import { ThreadRow } from './ThreadRow';

const avatars = vi.hoisted(() => ({ count: 0 }));
let open: ThreadSummary[] = [];
let finished: ThreadSummary[] = [];
const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

vi.mock('@/shell/sdk', () => ({
  useWriteState: () => ({ disabled: false, label: null }),
  useCurrentUser: () => ({ id: '0190a000-0000-7000-8000-000000000001' }),
  useCurrentProject: () => undefined,
  usePhoneLayout: () => false,
  PersonAvatar: (): ReactNode => {
    avatars.count += 1;
    return null;
  },
}));
// jsdom has no layout, so the window is fixed here: thirty rows above the threshold, all below it.
vi.mock('@wrapt/ui', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@wrapt/ui')>()),
  useVirtualRows: ({ count }: { count: number }) => ({
    virtual: count > 200,
    items: Array.from({ length: Math.min(count, 30) }, (_, index) => ({
      index,
      key: index,
      start: index * 62,
      size: 62,
    })),
    totalSize: count * 62,
    scrollToIndex: () => undefined,
    measureElement: () => undefined,
  }),
}));
vi.mock('../hooks/use-new-thread', () => ({ useNewThread: () => () => undefined }));
vi.mock('../hooks/use-thread-search', () => ({ useThreadSearch: () => ({}) }));
vi.mock('../api', () => ({
  optionsQuery: () => ({
    queryKey: ['threads', 'aux', 'options'],
    queryFn: () => Promise.resolve({ agents: [] }),
  }),
  countsQuery: () => ({
    queryKey: ['threads', 'aux', 'counts'],
    queryFn: () => Promise.resolve({ open: open.length, finished: finished.length }),
  }),
  threadListQuery: (params: { group: string; cursor?: string }) => ({
    queryKey: ['threads', 'list', params],
    queryFn: () =>
      Promise.resolve({
        items: params.group === 'open' ? open : finished,
        next_cursor: null,
      }),
  }),
}));
vi.mock('@tanstack/react-router', () => ({
  useParams: () => ({}),
  useSearch: () => ({}),
  useNavigate: () => () => undefined,
  Link: ({
    to,
    params,
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    search: _search,
    children,
    ...props
  }: AnchorHTMLAttributes<HTMLAnchorElement> & {
    to: string;
    params?: { key: string };
    search?: unknown;
  }) => (
    <a {...props} href={to.replace('$key', params?.key ?? '')}>
      {children}
    </a>
  ),
}));

function thread(n: number): ThreadSummary {
  return {
    id: `0190b000-0000-7000-8000-${String(n).padStart(12, '0')}`,
    key: `TH-${String(n)}`,
    version: 1,
    kind: 'interactive',
    title: `Thread number ${String(n)}`,
    status: 'running',
    pill: 'running',
    pending_approvals: 0,
    waiting_reason: null,
    queue_position: null,
    queue_estimate: null,
    agent: 'claude',
    owner_id: '0190a000-0000-7000-8000-000000000001',
    task: null,
    loop_run: null,
    capacity_resumes_at: null,
    bucket_label: 'claude-pool-02',
    result: null,
    failure: null,
    created_at: '2026-10-25T10:00:00.000Z',
    updated_at: '2026-10-25T10:00:00.000Z',
    finished_at: null,
  };
}
const threads = (from: number, count: number) =>
  Array.from({ length: count }, (_, n) => thread(from + n));
const rowLinks = () =>
  screen
    .queryAllByRole('link')
    .filter((link) => link.getAttribute('href')?.startsWith('/threads/'));

afterEach(() => {
  client.clear();
  sessionStorage.clear();
});

function renderList() {
  return render(
    <QueryClientProvider client={client}>
      <ThreadList />
    </QueryClientProvider>,
  );
}

describe('ThreadList rows (PF-31)', () => {
  it('mounts fewer rows than threads above 200 threads', async () => {
    open = threads(1, 200);
    finished = threads(1000, 20);
    // With Done open the list is above 200 rows and windows.
    sessionStorage.setItem('threads.done-open', '1');
    renderList();
    await screen.findByRole('navigation', { name: 'Threads' });
    await vi.waitFor(() => {
      expect(rowLinks().length).toBeGreaterThan(0);
    });
    expect(rowLinks().length).toBeLessThanOrEqual(30);
  });

  it('renders the open rows, with Done collapsed and its count', async () => {
    open = threads(1, 5);
    finished = threads(1000, 3);
    renderList();
    await screen.findByRole('group', { name: 'Threads' });
    await vi.waitFor(() => {
      expect(rowLinks()).toHaveLength(5);
    });
    const done = await screen.findByRole('button', { name: /^Done\s*3$/ });
    expect(done).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByRole('group', { name: 'Done' })).toBeInTheDocument();
  });

  it('opens Done to its rows and keeps it open on a remount', async () => {
    open = threads(1, 2);
    finished = threads(1000, 3);
    const first = renderList();
    fireEvent.click(await screen.findByRole('button', { name: /^Done/ }));
    await vi.waitFor(() => {
      expect(rowLinks()).toHaveLength(5);
    });
    first.unmount();
    renderList();
    await vi.waitFor(() => {
      expect(rowLinks()).toHaveLength(5);
    });
    expect(screen.getByRole('button', { name: /^Done/ })).toHaveAttribute('aria-expanded', 'true');
  });
});

describe('ThreadRow (PF-31)', () => {
  it('re-renders only the rows whose selected flag changes', () => {
    const rows = threads(1, 50);
    const view = (current: string) => (
      <>
        {rows.map((row) => (
          <ThreadRow key={row.key} thread={row} selected={row.key === current} />
        ))}
      </>
    );
    const { rerender } = render(view('TH-1'));
    avatars.count = 0;
    act(() => {
      rerender(view('TH-2'));
    });
    expect(avatars.count).toBe(2);
  });
});
