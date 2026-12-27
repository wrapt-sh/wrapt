import {
  errorFrame,
  resyncFrame,
  type MockRealtimeServer,
} from '@wrapt/api-client/realtime/testing';
import type { QueryKey } from '@tanstack/react-query';
import { act, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { mockNotes } from '@/mocks/notes';
import { applyProposedEdit } from '@/mocks/notes';
import { mockReview, submitMockNoteProposal } from '@/mocks/review';
import { http, HttpResponse } from 'msw';
import { open, openAgentEdits, queryClient, server as mswServer, setupNotesWorld } from './harness';
import { announce, connect, setupLive } from './live';

/*
 * The panel's queries as view-scoped dependents of the note's entity (WK2b F1b, D17). The real
 * realtime bridge runs over the mock socket of the API client; the REST side is MSW's, so a test
 * changes the mock server and then announces the change.
 */
setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 8000 });
  vi.setConfig({ testTimeout: 20_000 });
});

setupLive();

async function openPanel() {
  const server = await connect();
  const user = userEvent.setup();
  await open('/notes/N-4');
  await openAgentEdits(user);
  await screen.findByRole('region', { name: 'Proposed edits' });
  return { server, user };
}
const rows = async (name: string) =>
  within(await screen.findByRole('region', { name })).queryAllByRole('article');
const proposalRow = (key: string) => screen.findByRole('article', { name: `Proposal ${key}` });
const dependentKeys = (): QueryKey[] =>
  queryClient
    .getQueryCache()
    .getAll()
    .map((q) => q.queryKey)
    .filter(
      (k) =>
        (k[0] === 'shell' && (k[2] === 'proposals' || k[2] === 'proposal')) ||
        (k[0] === 'notes' && k[2] === 'edits'),
    );

describe('the gate: nothing starts before the entity has been read', () => {
  it('starts nothing while the page itself is still loading, and nothing before the tab opens', async () => {
    mockNotes.delayMs = 250;
    const user = userEvent.setup();
    await open('/notes/N-4');
    expect(screen.queryByRole('button', { name: 'Page menu' })).toBeNull();
    expect(mockReview.requests).toEqual([]);
    await screen.findByRole('button', { name: 'Page menu' });
    expect(mockReview.requests).toEqual([]);
    await openAgentEdits(user);
    await proposalRow('PC-12');
  });

  it('initial race: a proposal made before the dependents’ read is in the panel; one made after arrives through the entity', async () => {
    const server = await connect();
    const user = userEvent.setup();
    await open('/notes/N-4');
    // After the entity's first read, before the dependents' read: no frame is needed.
    submitMockNoteProposal('N-4', { before_md: 'Plans', after_md: 'Pricing plans' });
    await openAgentEdits(user);
    await proposalRow('PC-14');
    expect(await rows('Proposed edits')).toHaveLength(2);
    // After the dependents' read: only the next entity refetch carries it.
    submitMockNoteProposal('N-4', { before_md: 'Next steps', after_md: 'Upcoming steps' });
    expect(await rows('Proposed edits')).toHaveLength(2);
    announce(server, 'review.proposal.submitted');
    await proposalRow('PC-15');
    expect(await rows('Proposed edits')).toHaveLength(3);
  });
});

describe('realtime refreshes the dependents through the entity', () => {
  it('review.proposal.submitted (subject N-4, no version) shows the new proposal', async () => {
    const { server } = await openPanel();
    await proposalRow('PC-12');
    submitMockNoteProposal('N-4', { before_md: 'a', after_md: 'b' });
    announce(server, 'review.proposal.submitted');
    await proposalRow('PC-14');
  });

  it('review.proposal.rejected and applied refetch the list and the applied edits', async () => {
    const { server } = await openPanel();
    await proposalRow('PC-12');
    const p = mockReview.items.get('PC-12');
    if (p) {
      p.state = 'rejected';
      p.version += 1;
    }
    announce(server, 'review.proposal.rejected');
    await waitFor(() => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-12' })).toBeNull();
    });
    const before = (await rows('Applied edits')).length;
    submitMockNoteProposal('N-4', { before_md: 'Plans', after_md: 'Our plans' });
    announce(server, 'review.proposal.submitted');
    await proposalRow('PC-14');
    const q = mockReview.items.get('PC-14');
    if (q) {
      q.state = 'applied';
      q.version += 1;
    }
    applyProposedEdit({
      noteKey: 'N-4',
      proposal: 'PC-14',
      markdown: (mockNotes.notes.get('N-4')?.markdown ?? '').replace('Plans', 'Our plans'),
      sourceRef: 'TH-2',
      userId: q?.created_by ?? '',
    });
    announce(server, 'review.proposal.applied');
    await waitFor(async () => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-14' })).toBeNull();
      expect(await rows('Applied edits')).toHaveLength(before + 1);
    });
  });

  it('notes.note.edited for an agent edit refetches the applied list', async () => {
    const { server } = await openPanel();
    expect(await rows('Applied edits')).toHaveLength(2);
    const note = mockNotes.notes.get('N-4');
    if (!note) throw new Error('fixture');
    note.version += 1;
    mockNotes.edits.push({
      id: '0198f0c0-4000-7000-8000-000000000099',
      noteKey: 'N-4',
      source_ref: 'TH-7',
      created_at: new Date().toISOString(),
      summary: { changed: 2, inserted: 0, deleted: 0 },
      revertable: true,
      reverted_at: null,
    });
    announce(server, 'notes.note.edited', note.version);
    await waitFor(async () => {
      expect(await rows('Applied edits')).toHaveLength(3);
    });
    expect(await screen.findByRole('article', { name: 'Edit by TH-7' })).toBeVisible();
  });

  it('a scoped resync (reconnect, cursor expired) refetches them', async () => {
    const { server } = await openPanel();
    await proposalRow('PC-12');
    submitMockNoteProposal('N-4', { before_md: 'a', after_md: 'b' });
    const sub = server.subId('entity:N-4');
    server.emit(resyncFrame({ reason: 'cursor_expired', subs: sub ? [sub] : [] }));
    await proposalRow('PC-14');
  });

  it('an unscoped resync refetches them too', async () => {
    const { server } = await openPanel();
    await proposalRow('PC-12');
    submitMockNoteProposal('N-4', { before_md: 'a', after_md: 'b' });
    server.emit(resyncFrame({ reason: 'cursor_expired' }));
    await proposalRow('PC-14');
  });
});

describe('read epochs', () => {
  it('a refresh during the panel’s first edits read is not lost to its stale response', async () => {
    const mocked = await connect();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    mswServer.use(
      http.get('/api/v1/notes/:key/edits', async () => {
        calls += 1;
        // The first answer is computed now and delivered late: it never holds the new edit.
        const items = mockNotes.edits
          .filter((e) => e.noteKey === 'N-4')
          .sort((a, b) => (a.created_at < b.created_at ? 1 : -1));
        if (calls === 1) await gate;
        return HttpResponse.json({ items });
      }),
    );
    const user = userEvent.setup();
    await open('/notes/N-4');
    await openAgentEdits(user);
    await waitFor(() => {
      expect(calls).toBe(1);
    });
    const note = mockNotes.notes.get('N-4');
    if (!note) throw new Error('fixture');
    note.version += 1;
    mockNotes.edits.push({
      id: '0198f0c0-4000-7000-8000-000000000098',
      noteKey: 'N-4',
      source_ref: 'TH-8',
      created_at: new Date().toISOString(),
      summary: { changed: 1, inserted: 0, deleted: 0 },
      revertable: true,
      reverted_at: null,
    });
    // The entity refetch succeeds while the first edits read is out.
    announce(mocked, 'notes.note.edited', note.version);
    await waitFor(() => {
      expect(
        queryClient.getQueryState(['notes', 'entity', 'N-4'])?.dataUpdatedAt ?? 0,
      ).toBeGreaterThan(0);
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 300));
    });
    release();
    expect(await screen.findByRole('article', { name: 'Edit by TH-8' })).toBeVisible();
  });
});

describe('revocation closes the gate', () => {
  async function revoked(how: (server: MockRealtimeServer) => void) {
    const { server } = await openPanel();
    await proposalRow('PC-12');
    expect(dependentKeys().length).toBeGreaterThan(0);
    // From now on the page is unreadable: the refetch of the entity fails with 404.
    mockNotes.notes.delete('N-4');
    how(server);
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Proposed edits' })).toBeNull();
    });
    return server;
  }

  it('a scoped resync acl_changed removes the panel and its queries; the failed refetch shows nothing of it', async () => {
    await revoked((server) => {
      const sub = server.subId('entity:N-4');
      server.emit(resyncFrame({ reason: 'acl_changed', subs: sub ? [sub] : [] }));
    });
    await waitFor(() => {
      expect(dependentKeys()).toEqual([]);
    });
    expect(screen.queryByText(/confirmed by Tom/)).toBeNull();
    expect(screen.queryByRole('article', { name: 'Proposal PC-12' })).toBeNull();
  });

  it('error forbidden for the page does the same', async () => {
    await revoked((server) => {
      const sub = server.subId('entity:N-4');
      server.emit(errorFrame({ code: 'forbidden', ...(sub ? { sub } : {}) }));
    });
    await waitFor(() => {
      expect(dependentKeys()).toEqual([]);
    });
    expect(screen.queryByText(/confirmed by Tom/)).toBeNull();
  });

  it('an unscoped resync acl_changed does the same', async () => {
    await revoked((server) => {
      server.emit(resyncFrame({ reason: 'acl_changed' }));
    });
    await waitFor(() => {
      expect(dependentKeys()).toEqual([]);
    });
  });

  it('drops a proposal detail that arrives after the revocation', async () => {
    let release!: () => void;
    mockReview.holdDetail = new Promise<void>((resolve) => {
      release = resolve;
    });
    const server = await connect();
    const user = userEvent.setup();
    await open('/notes/N-4');
    await openAgentEdits(user);
    const row = await proposalRow('PC-12');
    expect(await within(row).findByText('Loading the change…')).toBeVisible();
    mockNotes.notes.delete('N-4');
    const sub = server.subId('entity:N-4');
    server.emit(resyncFrame({ reason: 'acl_changed', subs: sub ? [sub] : [] }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Proposed edits' })).toBeNull();
    });
    release();
    await new Promise((r) => setTimeout(r, 100));
    expect(screen.queryByText(/confirmed by Tom/)).toBeNull();
    expect(dependentKeys()).toEqual([]);
  });
});

describe('nothing outlives the view', () => {
  it('leaves no panel query in the cache after the tab is closed', async () => {
    const { user } = await openPanel();
    await proposalRow('PC-12');
    expect(dependentKeys().length).toBeGreaterThan(0);
    await user.click(screen.getByRole('button', { name: 'Close panel' }));
    await waitFor(() => {
      expect(dependentKeys()).toEqual([]);
    });
  });
});
