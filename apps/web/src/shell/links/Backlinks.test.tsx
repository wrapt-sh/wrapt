import { auxKey } from '@wrapt/api-client/query';
import { linkChangeFrame, resyncFrame, errorFrame } from '@wrapt/api-client/realtime/testing';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { mockLinkItem, mockLinks, resetMockLinks } from '@/mocks/links';
import { mountComments, setupCommentTests } from '../comments/test-helpers';
import { Backlinks } from './Backlinks';

setupCommentTests();
beforeEach(() => {
  resetMockLinks();
});

const reads = (subject = 'N-4') => mockLinks.requests.filter((r) => r.subject === subject);

function refsIn(region: HTMLElement): string[] {
  return within(region)
    .getAllByRole('link')
    .map((a) => a.getAttribute('href') ?? '');
}

describe('Backlinks', () => {
  it('shows attached first, then mentions, each sorted by entity type, as chips', async () => {
    await mountComments(
      <Backlinks subject="N-4" title="Linked from" emptyText="Nothing links here." />,
    );
    const section = await screen.findByRole('region', { name: 'Linked from' });
    expect(within(section).getByRole('heading', { level: 2, name: 'Linked from' })).toBeTruthy();
    await waitFor(() => {
      expect(refsIn(section)).toEqual(['/r/C-12', '/r/T-205', '/r/T-210', '/r/M-41', '/r/N-7']);
    });
    const kinds = within(section)
      .getAllByRole('heading', { level: 3 })
      .map((h) => h.textContent);
    expect(kinds).toEqual(['Attached', 'Mentions']);
    expect(within(section).getByText('Rollout plan for the pricing page')).toBeTruthy();
  });

  it('flat: one row of chips, attached then mentions, no group sub-headings', async () => {
    await mountComments(
      <Backlinks
        subject="N-4"
        variant="flat"
        title="Linked from"
        emptyText="Nothing links here."
      />,
    );
    const section = await screen.findByRole('region', { name: 'Linked from' });
    await waitFor(() => {
      expect(refsIn(section)).toEqual(['/r/C-12', '/r/T-205', '/r/T-210', '/r/M-41', '/r/N-7']);
    });
    expect(within(section).queryAllByRole('heading', { level: 3 })).toHaveLength(0);
    expect(within(section).getAllByRole('list')).toHaveLength(1);
  });

  it('flat: shows the empty text', async () => {
    await mountComments(
      <Backlinks
        subject="N-99"
        variant="flat"
        title="Linked from"
        emptyText="Nothing links here."
      />,
    );
    expect(await screen.findByText('Nothing links here.')).toBeTruthy();
  });

  it('rows: two lines per link, what it is and its title, with no heading', async () => {
    const gone = mockLinkItem('N-7', 'mentions');
    mockLinks.incoming.set('T-1', [
      mockLinkItem('N-4', 'attached'),
      { ...gone, other: { ...gone.other, state: 'deleted' } },
    ]);
    await mountComments(
      <Backlinks subject="T-1" variant="rows" title="Linked" emptyText="Not shown." />,
    );
    await screen.findAllByRole('listitem');
    const section = screen.getByRole('region', { name: 'Linked' });
    expect(refsIn(section)).toEqual(['/r/N-4', '/r/N-7']);
    expect(within(section).queryByRole('heading')).toBeNull();
    const [first, second] = within(section).getAllByRole('listitem');
    expect(first).toHaveTextContent('Note · N-4 Pricing page copy');
    expect(second).toHaveTextContent('Note · N-7 · deleted N-7');
  });

  it('rows: draws nothing without a link', async () => {
    await mountComments(
      <Backlinks subject="N-99" variant="rows" title="Linked" emptyText="Not shown." />,
    );
    await waitFor(() => {
      expect(reads('N-99').length).toBeGreaterThan(0);
      expect(screen.queryByText('Loading links…')).toBeNull();
    });
    expect(screen.queryByRole('region', { name: 'Linked' })).toBeNull();
    expect(screen.queryByText('Not shown.')).toBeNull();
  });

  it('reads the subject incoming links under the canonical key', async () => {
    const { queryClient } = await mountComments(
      <Backlinks subject="N-4" title="Linked from" emptyText="Nothing links here." />,
    );
    await screen.findByText('Northwind Traders');
    const value = queryClient.getQueryData<{ groups: unknown[]; truncated: boolean }>(
      auxKey('shell', 'links', 'N-4'),
    );
    expect(value?.truncated).toBe(false);
    expect(value?.groups.length).toBeGreaterThan(0);
    expect(auxKey('shell', 'links', 'N-4')).toEqual(['shell', 'aux', 'links', 'N-4']);
    expect(reads()).toHaveLength(1);
    expect(reads()[0]?.query.get('direction')).toBe('in');
    expect(reads()[0]?.query.get('limit')).toBe('200');
  });

  it('makes one request for two views of one subject with different filters', async () => {
    await mountComments(
      <>
        <Backlinks subject="N-4" kinds={['attached']} prefix="T" title="Tasks" emptyText="None." />
        <Backlinks subject="N-4" kinds={['mentions']} title="Mentions" emptyText="None." />
      </>,
    );
    const tasks = await screen.findByRole('region', { name: 'Tasks' });
    const mentions = screen.getByRole('region', { name: 'Mentions' });
    await waitFor(() => {
      expect(refsIn(tasks)).toEqual(['/r/T-205', '/r/T-210']);
    });
    expect(refsIn(mentions)).toEqual(['/r/M-41', '/r/N-7']);
    expect(reads()).toHaveLength(1);
  });

  it('shows the empty text when nothing links or the filters remove everything', async () => {
    await mountComments(
      <>
        <Backlinks subject="N-99" title="Empty" emptyText="Nothing links here." />
        <Backlinks subject="N-4" prefix="L" title="Loops" emptyText="No loops." />
      </>,
    );
    expect(await screen.findByText('Nothing links here.')).toBeTruthy();
    expect(await screen.findByText('No loops.')).toBeTruthy();
  });

  it('shows a loading state first', async () => {
    mockLinks.delayMs = 50;
    await mountComments(<Backlinks subject="N-4" title="Linked from" emptyText="None." />);
    expect(screen.getByRole('status').textContent).toContain('Loading');
    await screen.findByText('Northwind Traders');
  });

  it('follows next_cursor for up to four pages and says when more exist', async () => {
    mockLinks.incoming.set(
      'N-9',
      Array.from({ length: 801 }, (_, i) => mockLinkItem(`T-${String(1000 + i)}`, 'mentions')),
    );
    await mountComments(<Backlinks subject="N-9" title="Linked from" emptyText="None." />);
    expect(await screen.findByText('Showing the first 800 links')).toBeTruthy();
    expect(reads('N-9')).toHaveLength(4);
    expect(reads('N-9').map((r) => r.query.get('cursor'))).toEqual([
      null,
      expect.any(String),
      expect.any(String),
      expect.any(String),
    ]);
    expect(screen.getAllByRole('link')).toHaveLength(800);
  });

  it('does not claim truncation at exactly 800 links', async () => {
    mockLinks.incoming.set(
      'N-9',
      Array.from({ length: 800 }, (_, i) => mockLinkItem(`T-${String(1000 + i)}`, 'mentions')),
    );
    await mountComments(<Backlinks subject="N-9" title="Linked from" emptyText="None." />);
    await waitFor(() => {
      expect(screen.getAllByRole('link')).toHaveLength(800);
    });
    expect(screen.queryByText('Showing the first 800 links')).toBeNull();
    expect(reads('N-9')).toHaveLength(4);
  });

  it('shows an error with Retry, then the links', async () => {
    mockLinks.failWith = 500;
    await mountComments(<Backlinks subject="N-4" title="Linked from" emptyText="None." />, {
      retryNetwork: false,
    });
    expect(await screen.findByText('Could not load links', {}, { timeout: 8000 })).toBeTruthy();
    mockLinks.failWith = undefined;
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('Northwind Traders')).toBeTruthy();
    expect(screen.queryByText('Could not load links')).toBeNull();
  });

  it('refetches on a links change frame and shows the new link', async () => {
    const app = await mountComments(
      <Backlinks subject="N-4" title="Linked from" emptyText="None." />,
      { realtime: true },
    );
    await screen.findByText('Northwind Traders');
    await waitFor(() => {
      expect(app.socket.subId('links:N-4')).toBeDefined();
    });
    await new Promise((r) => setTimeout(r, 50));
    const before = reads().length;
    mockLinks.incoming.set('N-4', [
      mockLinkItem('T-300', 'attached', {
        other: { ...mockLinkItem('T-205', 'x').other, ref: 'T-300', title: 'A brand new task' },
      }),
      ...(mockLinks.incoming.get('N-4') ?? []),
    ]);
    act(() => {
      app.socket.emit(linkChangeFrame({ ref: 'N-4', subs: [app.socket.subId('links:N-4') ?? ''] }));
    });
    expect(await screen.findByText('A brand new task')).toBeTruthy();
    expect(reads().length).toBeGreaterThan(before);
  });

  it.each([
    ['resync acl_changed', (sub: string) => resyncFrame({ reason: 'acl_changed', subs: [sub] })],
    ['error forbidden', (sub: string) => errorFrame({ code: 'forbidden', sub })],
  ])('drops the titles on %s and shows the error when the refetch fails', async (_name, frame) => {
    const app = await mountComments(
      <Backlinks subject="N-4" title="Linked from" emptyText="None." />,
      { realtime: true },
    );
    await screen.findByText('Northwind Traders');
    await waitFor(() => {
      expect(app.socket.subId('links:N-4')).toBeDefined();
    });
    mockLinks.failWith = 403;
    act(() => {
      app.socket.emit(frame(app.socket.subId('links:N-4') ?? ''));
    });
    expect(await screen.findByText('Could not load links', {}, { timeout: 8000 })).toBeTruthy();
    expect(screen.queryByText('Northwind Traders')).toBeNull();
    expect(screen.queryByText('Rollout plan for the pricing page')).toBeNull();
  });
});
