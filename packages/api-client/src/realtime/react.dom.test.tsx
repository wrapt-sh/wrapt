import { act, renderHook } from '@testing-library/react';
import { createElement, type ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RealtimeClient } from './client.ts';
import {
  RealtimeProvider,
  useConnectionState,
  useOptionalRealtimeClient,
  useRealtimeClient,
  useStream,
} from './react.ts';
import {
  chunkFrame,
  createMockRealtimeServer,
  errorFrame,
  gapFrame,
  type MockRealtimeServer,
} from './testing/index.ts';

let server: MockRealtimeServer;
let client: RealtimeClient;
const TOPIC = 'channel:thread:TH-1/output';

function wrapper({ children }: { children: ReactNode }) {
  return createElement(RealtimeProvider, { client }, children);
}

const flush = () => act(() => vi.advanceTimersByTimeAsync(0));

beforeEach(() => {
  vi.useFakeTimers();
  server = createMockRealtimeServer();
  client = new RealtimeClient({
    url: 'ws://x/',
    client: 'web/test',
    WebSocket: server.WebSocket,
    random: () => 0.5,
    onlineTarget: new EventTarget(),
    visibilityTarget: new EventTarget(),
  });
});
afterEach(() => {
  client.stop();
  vi.useRealTimers();
});

describe('useConnectionState', () => {
  it('useOptionalRealtimeClient returns undefined outside a provider', () => {
    expect(renderHook(() => useOptionalRealtimeClient()).result.current).toBeUndefined();
  });

  it('useOptionalRealtimeClient returns the nearest provided client', () => {
    expect(renderHook(() => useOptionalRealtimeClient(), { wrapper }).result.current).toBe(client);
  });

  it('follows the client', async () => {
    const { result } = renderHook(() => useConnectionState(), { wrapper });
    expect(result.current.status).toBe('idle');
    act(() => {
      client.connect();
    });
    expect(result.current.status).toBe('connecting');
    await flush();
    expect(result.current).toEqual({ status: 'open', downSince: null });
    server.refuse();
    act(() => {
      server.close(1006);
    });
    expect(result.current.status).toBe('reconnecting');
    expect(result.current.downSince).not.toBeNull();
  });

  it('subscribes once across re-renders (the bound subscribe is stable per client)', () => {
    const onState = vi.spyOn(client, 'onState');
    const { rerender } = renderHook(() => useConnectionState(), { wrapper });
    rerender();
    rerender();
    expect(onState).toHaveBeenCalledTimes(1);
  });

  it('useRealtimeClient throws outside a provider', () => {
    const spy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    expect(() => renderHook(() => useRealtimeClient())).toThrow(/RealtimeProvider/);
    spy.mockRestore();
  });
});

describe('useStream', () => {
  it('orders and de-duplicates chunks, repairs gaps and unsubscribes on unmount', async () => {
    client.connect();
    await flush();
    const fetchRange = vi.fn(() => Promise.resolve([{ offset: 2, data: 'b' }]));
    const { result, unmount } = renderHook(
      () => useStream<string>(TOPIC, { from: 0, fetchRange }),
      { wrapper },
    );
    await flush();
    expect(server.framesOf('sub')).toEqual([{ t: 'sub', id: 's1', topic: TOPIC, from: 0 }]);
    const sub = server.subId(TOPIC) ?? '';
    act(() => {
      server.emit(chunkFrame({ sub, offset: 3, data: 'c' }));
      server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
      server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
    });
    expect(result.current.chunks.map((c) => c.data)).toEqual(['a', 'c']);
    act(() => {
      server.emit(gapFrame({ sub, from: 2, to: 2 }));
    });
    await flush();
    expect(fetchRange).toHaveBeenCalledWith(2, 2);
    expect(result.current.chunks.map((c) => c.data)).toEqual(['a', 'b', 'c']);
    expect(result.current.status).toBe('live');
    unmount();
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(server.framesOf('unsub')).toHaveLength(1);
  });

  it('B3: surfaces a revoked stream as forbidden with no chunks', async () => {
    client.connect();
    await flush();
    const { result } = renderHook(() => useStream<string>(TOPIC), { wrapper });
    await flush();
    const sub = server.subId(TOPIC) ?? '';
    act(() => {
      server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
    });
    expect(result.current.chunks).toHaveLength(1);
    act(() => {
      server.emit(errorFrame({ sub, code: 'forbidden' }));
    });
    expect(result.current).toEqual({ chunks: [], status: 'forbidden' });
  });

  describe('shared buffer (M3)', () => {
    it('two concurrent consumers of a topic see the same history', async () => {
      client.connect();
      await flush();
      const a = renderHook(() => useStream<string>(TOPIC), { wrapper });
      await flush();
      const sub = server.subId(TOPIC) ?? '';
      act(() => {
        server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
        server.emit(chunkFrame({ sub, offset: 2, data: 'b' }));
      });
      const b = renderHook(() => useStream<string>(TOPIC), { wrapper });
      await flush();
      expect(b.result.current.chunks.map((c) => c.data)).toEqual(['a', 'b']);
      expect(b.result.current.status).toBe('live');
      act(() => {
        server.emit(chunkFrame({ sub, offset: 3, data: 'c' }));
      });
      expect(a.result.current.chunks).toHaveLength(3);
      expect(b.result.current.chunks).toHaveLength(3);
      expect(server.framesOf('sub')).toHaveLength(1);
      a.unmount();
      b.unmount();
    });

    it('a remount within the 30 s linger keeps the history; after it the buffer is dropped', async () => {
      client.connect();
      await flush();
      const first = renderHook(() => useStream<string>(TOPIC), { wrapper });
      await flush();
      const sub = server.subId(TOPIC) ?? '';
      act(() => {
        server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
      });
      first.unmount();
      await act(() => vi.advanceTimersByTimeAsync(20_000));
      act(() => {
        server.emit(chunkFrame({ sub, offset: 2, data: 'b' })); // arrives while nobody is mounted
      });
      const second = renderHook(() => useStream<string>(TOPIC), { wrapper });
      await flush();
      expect(second.result.current.chunks.map((c) => c.data)).toEqual(['a', 'b']);
      expect(server.framesOf('unsub')).toHaveLength(0);
      second.unmount();
      await act(() => vi.advanceTimersByTimeAsync(30_000));
      expect(server.framesOf('unsub')).toHaveLength(1);
      const third = renderHook(() => useStream<string>(TOPIC), { wrapper });
      await flush();
      expect(third.result.current.chunks).toEqual([]);
      third.unmount();
    });

    it('a later consumer asking from earlier than the buffer repairs through its fetchRange', async () => {
      client.connect();
      await flush();
      const a = renderHook(() => useStream<string>(TOPIC, { from: 5 }), { wrapper });
      await flush();
      const sub = server.subId(TOPIC) ?? '';
      act(() => {
        server.emit(chunkFrame({ sub, offset: 6, data: 'f' }));
      });
      const fetchRange = vi.fn(() => Promise.resolve([{ offset: 3, data: 'c' }]));
      const b = renderHook(() => useStream<string>(TOPIC, { from: 3, fetchRange }), { wrapper });
      await flush();
      expect(fetchRange).toHaveBeenCalledWith(3, 5);
      expect(b.result.current.chunks.map((c) => c.data)).toEqual(['c', 'f']);
      a.unmount();
      b.unmount();
    });
  });
});
