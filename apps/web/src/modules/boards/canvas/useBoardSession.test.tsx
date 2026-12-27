import { createItem, getItems } from '@wrapt/board-engine';
import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';
import { createCollabTestServer, type CollabTestServer } from '@wrapt/editor/testing';
import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { useRebuildingBoardSession } from './useBoardSession';

/*
 * The rebuild of a rejected session: an editor downgraded before its change was
 * sent keeps nothing the server will never hold, and gets nothing uploaded on promotion.
 */

const BOARD = '0198f0c0-3000-7000-8000-000000000002';
const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };

let server: CollabTestServer;
let client: CollabClient;

beforeEach(() => {
  server = createCollabTestServer({ acks: 'auto', flushMs: 20 });
  server.seed(BOARD);
  client = createCollabClient({
    url: 'ws://boards.example/api/v1/boards/collab',
    WebSocket: server.socketFactory(maya.id),
  });
});
afterEach(() => {
  client.close();
  server.dispose();
});

describe('useRebuildingBoardSession', () => {
  it('drops an unsent item after a downgrade and uploads nothing on promotion', async () => {
    const { result } = renderHook(() =>
      useRebuildingBoardSession(BOARD, maya, { client: () => client }),
    );
    await waitFor(() => {
      expect(result.current.session?.provider.synced).toBe(true);
    });
    const first = result.current.session;
    if (!first) throw new Error('no session');
    expect(result.current.rejected).toBe(false);

    // A local item that waits to be sent when the role drops to viewer.
    act(() => {
      createItem(first.store, 'sticky', { x: 0, y: 0, text: 'doomed' });
      server.setRole(BOARD, maya.id, 'viewer');
    });
    await waitFor(
      () => {
        expect(result.current.rejected).toBe(true);
        expect(result.current.session).not.toBe(first);
        expect(result.current.session?.provider.synced).toBe(true);
      },
      { timeout: 4000 },
    );
    const second = result.current.session;
    if (!second) throw new Error('no rebuilt session');
    // The rebuilt board shows what the server holds: no item, and nothing waiting to be saved.
    expect(second.store.sortedItems()).toHaveLength(0);
    expect(second.provider.unpersisted).toBe(false);

    // Promotion: the new session has nothing to upload.
    act(() => {
      server.setRole(BOARD, maya.id, 'editor');
    });
    await waitFor(() => {
      expect(second.provider.access?.readOnly).toBe(false);
    });
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(getItems(server.doc(BOARD)).size).toBe(0);
    expect(second.store.sortedItems()).toHaveLength(0);
  });

  it('discards a change the leader keeps refusing with closed{resync}: no loop, a notice, editing goes on', async () => {
    const { result } = renderHook(() =>
      useRebuildingBoardSession(BOARD, maya, { client: () => client }),
    );
    await waitFor(() => {
      expect(result.current.session?.provider.synced).toBe(true);
    });
    const first = result.current.session;
    if (!first) throw new Error('no session');
    expect(result.current.tooLarge).toBe(false);

    // The leader refuses the Update and then the rejoin's SyncStep2 that carries the same state:
    // the item is over a limit. Without the fix the provider sends it again after every backoff.
    server.refuseNextFrame(maya.id, 2);
    act(() => {
      createItem(first.store, 'sticky', { x: 0, y: 0, text: 'far too long' });
    });
    await waitFor(
      () => {
        expect(result.current.tooLarge).toBe(true);
        expect(result.current.session).not.toBe(first);
        expect(result.current.session?.provider.synced).toBe(true);
      },
      { timeout: 4000 },
    );
    const second = result.current.session;
    if (!second) throw new Error('no rebuilt session');
    // The board shows what the server holds, and nothing waits to be saved.
    expect(second.store.sortedItems()).toHaveLength(0);
    expect(second.provider.unpersisted).toBe(false);
    expect(getItems(server.doc(BOARD)).size).toBe(0);

    // The refused state is not sent again, not even after the provider's backoff (500 ms).
    const frames = () =>
      server.received.filter((f) => f.userId === maya.id && f.kind === 'sync' && f.sync !== 'step1')
        .length;
    const before = frames();
    await new Promise((resolve) => setTimeout(resolve, 900));
    expect(frames()).toBe(before);
    expect(getItems(server.doc(BOARD)).size).toBe(0);

    // Further edits still work.
    act(() => {
      createItem(second.store, 'sticky', { x: 10, y: 10, text: 'fits' });
    });
    await waitFor(() => {
      expect(getItems(server.doc(BOARD)).size).toBe(1);
    });
  });
});
