import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { PHONE_QUERY, usePhoneLayout } from './use-phone-layout';

const original = window.matchMedia.bind(window);

afterEach(() => {
  window.matchMedia = original;
});

/** A controllable matchMedia: tracks the listeners and lets a test flip `matches`. */
function fakeMedia(initial: boolean) {
  const listeners = new Set<() => void>();
  const queries: string[] = [];
  const state = { matches: initial };
  window.matchMedia = (query: string) => {
    queries.push(query);
    return {
      get matches() {
        return state.matches;
      },
      media: query,
      addEventListener: (_type: string, listener: () => void) => listeners.add(listener),
      removeEventListener: (_type: string, listener: () => void) => listeners.delete(listener),
    } as unknown as MediaQueryList;
  };
  return {
    listeners,
    queries,
    set(next: boolean) {
      state.matches = next;
      for (const listener of [...listeners]) listener();
    },
  };
}

describe('usePhoneLayout @SHL-FR-01', () => {
  it('is false when the query does not match (the jsdom default)', () => {
    expect(renderHook(() => usePhoneLayout()).result.current).toBe(false);
  });

  it('is true when the query matches, and asks for the 767 px query', () => {
    const media = fakeMedia(true);
    expect(renderHook(() => usePhoneLayout()).result.current).toBe(true);
    expect(media.queries).toContain(PHONE_QUERY);
    expect(PHONE_QUERY).toBe('(max-width: 767px)');
  });

  it('updates on a change event', () => {
    const media = fakeMedia(false);
    const { result } = renderHook(() => usePhoneLayout());
    expect(result.current).toBe(false);
    act(() => {
      media.set(true);
    });
    expect(result.current).toBe(true);
    act(() => {
      media.set(false);
    });
    expect(result.current).toBe(false);
  });

  it('unsubscribes on unmount', () => {
    const media = fakeMedia(false);
    const { unmount } = renderHook(() => usePhoneLayout());
    expect(media.listeners.size).toBe(1);
    unmount();
    expect(media.listeners.size).toBe(0);
  });

  it('is false when matchMedia is absent', () => {
    (window as { matchMedia?: unknown }).matchMedia = undefined;
    expect(renderHook(() => usePhoneLayout()).result.current).toBe(false);
  });
});
