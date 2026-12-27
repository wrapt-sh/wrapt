import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { Conversation } from './ConversationView';
import type { Timeline, TimelineRow } from './timeline';
import type { Thread } from '../types';

/*
 * A long conversation in real Chromium (ADR-0020: lists over 200 rows are virtualised): only a
 * window of rows is in the DOM, the view follows new rows at the bottom, stays put when the reader
 * has scrolled up, and rows holding a draft stay mounted. Fictional data only.
 */

const thread = {
  key: 'TH-1',
  status: 'running',
  agent: 'claude',
  failure: null,
  steps: [],
} as unknown as Thread;

// The app's utilities may not be generated for a test file: the scroller's own layout is stated here.
const LAYOUT = `
[data-testid="conversation-scroll"] { display: flex; flex-direction: column; gap: 14px; overflow-y: auto; flex: 1 1 0; min-height: 0; padding: 18px 22px; }
`;

const note = (n: number): TimelineRow => ({
  kind: 'system',
  id: `row-${String(n)}`,
  seq: n,
  at: '2026-12-01T10:00:00Z',
  origin: 'chat',
  inConsole: false,
  code: 'note',
  text: `Note ${String(n)}`,
  card: 'note',
  repo: undefined,
  number: undefined,
  url: undefined,
  prState: undefined,
  port: undefined,
});

const approval = (n: number): TimelineRow => ({
  kind: 'approval',
  id: `row-${String(n)}`,
  seq: n,
  at: '2026-12-01T10:00:00Z',
  origin: 'chat',
  inConsole: false,
  approvalId: `ap-${String(n)}`,
  approvalKind: 'tool',
  callId: undefined,
  tool: 'Bash',
  details: { command: 'git push origin docs/example' },
  status: 'pending',
  decision: undefined,
  decidedBy: undefined,
  message: undefined,
});

/** `count` notes; the rows at `approvals` are pending approvals instead. */
function timeline(count: number, approvals: readonly number[] = []): Timeline {
  const rows: TimelineRow[] = [];
  for (let n = 0; n < count; n += 1) rows.push(approvals.includes(n) ? approval(n) : note(n));
  return { rows, plan: null };
}

function tree(value: Timeline, footer?: ReactNode) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <style>{LAYOUT}</style>
      <div style={{ height: 400, display: 'flex', flexDirection: 'column' }}>
        <Conversation thread={thread} timeline={value} canAnswer footer={footer} />
      </div>
    </QueryClientProvider>
  );
}

const scroller = () => screen.getByTestId('conversation-scroll');
const mountedNotes = () => screen.queryAllByText(/^Note \d+$/);

/** The element is inside the scroller's visible box. */
function inView(element: HTMLElement): boolean {
  const box = scroller().getBoundingClientRect();
  const rect = element.getBoundingClientRect();
  return rect.top >= box.top - 1 && rect.bottom <= box.bottom + 1;
}

describe('a long conversation', () => {
  it('mounts a window of 1,000 rows, not all of them', async () => {
    render(tree(timeline(1000)));
    await screen.findByText('Note 999');
    expect(mountedNotes().length).toBeGreaterThan(0);
    expect(mountedNotes().length).toBeLessThan(200);
  });

  it('keeps the newest row in view when a row arrives at the bottom', async () => {
    const view = render(tree(timeline(1000)));
    await screen.findByText('Note 999');
    view.rerender(tree(timeline(1001)));
    const newest = await screen.findByText('Note 1000');
    await waitFor(() => {
      expect(inView(newest)).toBe(true);
    });
    expect(mountedNotes().length).toBeLessThan(200);
  });

  it('does not move the view when a row arrives while the reader is up, and the pill returns', async () => {
    const view = render(tree(timeline(1000)));
    await screen.findByText('Note 999');
    scroller().scrollTop = 3000;
    await waitFor(() => {
      expect(screen.queryByText('Note 999')).toBeNull();
    });
    const before = scroller().scrollTop;
    view.rerender(tree(timeline(1001)));
    await screen.findByRole('button', { name: 'New messages' });
    expect(scroller().scrollTop).toBe(before);
    expect(mountedNotes().length).toBeLessThan(200);
    await userEvent.click(screen.getByRole('button', { name: 'New messages' }));
    const newest = await screen.findByText('Note 1000');
    await waitFor(() => {
      expect(inView(newest)).toBe(true);
    });
    expect(screen.queryByRole('button', { name: 'New messages' })).toBeNull();
  });

  it('keeps a pending approval and its denial draft mounted after scrolling away', async () => {
    render(tree(timeline(1000, [10])));
    await screen.findByText('Note 999');
    scroller().scrollTop = 0;
    const deny = await screen.findByRole('button', { name: 'Deny…' });
    await userEvent.click(deny);
    await userEvent.type(screen.getByRole('textbox', { name: 'Message for the agent' }), 'not now');
    scroller().scrollTop = scroller().scrollHeight;
    await waitFor(() => {
      expect(screen.queryByText('Note 20')).toBeNull();
    });
    const draft = screen.getByRole<HTMLTextAreaElement>('textbox', {
      name: 'Message for the agent',
    });
    expect(draft.value).toBe('not now');
    expect(mountedNotes().length).toBeLessThan(200);
  });
});

describe("the window in the scroller's flex column", () => {
  it('keeps the full scroll range and puts the footer after the last row', async () => {
    const footer = (
      <div data-testid="footer" style={{ height: 50 }}>
        Footer
      </div>
    );
    render(tree(timeline(1000), footer));
    await screen.findByText('Note 999');
    const box = screen.getByText('Note 999').closest('[data-index]')?.parentElement;
    if (!box) throw new Error('no window box');
    const total = parseFloat(box.style.height);
    expect(total).toBeGreaterThan(1000);
    expect(box.getBoundingClientRect().height).toBeCloseTo(total, 0);
    expect(scroller().scrollHeight).toBeGreaterThanOrEqual(total);
    scroller().scrollTop = scroller().scrollHeight;
    await waitFor(() => {
      expect(inView(screen.getByTestId('footer'))).toBe(true);
    });
    expect(screen.getByTestId('footer').getBoundingClientRect().top).toBeGreaterThanOrEqual(
      box.getBoundingClientRect().bottom - 1,
    );
  });
});

describe('crossing the virtual threshold', () => {
  it('keeps a pending approval and its denial draft when rows go from 200 to 201', async () => {
    const view = render(tree(timeline(200, [10])));
    await userEvent.click(await screen.findByRole('button', { name: 'Deny…' }));
    await userEvent.type(screen.getByRole('textbox', { name: 'Message for the agent' }), 'not now');
    const before = screen.getByRole<HTMLTextAreaElement>('textbox', {
      name: 'Message for the agent',
    });
    view.rerender(tree(timeline(201, [10])));
    await waitFor(() => {
      expect(mountedNotes().length).toBeLessThan(200);
    });
    const after = screen.getByRole<HTMLTextAreaElement>('textbox', {
      name: 'Message for the agent',
    });
    expect(after).toBe(before);
    expect(after.value).toBe('not now');
    scroller().scrollTop = 0;
    scroller().scrollTop = scroller().scrollHeight;
    await waitFor(() => {
      expect(screen.queryByText('Note 20')).toBeNull();
    });
    expect(
      screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'Message for the agent' }),
    ).toBe(before);
  });
});
