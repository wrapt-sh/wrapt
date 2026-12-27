import { afterEach, describe, expect, it, vi } from 'vitest';
import { COMMENT_DRAFTS_KEY, RECENT_KEY, SINGLE_KEY_KEY } from '@/shell/prefs';
import { clearClientState, createSessionStore, registerClearHook, sessionStore } from './session';

afterEach(() => {
  localStorage.clear();
  sessionStore.getState().reset();
});

describe('session store', () => {
  it('holds the csrf token, user id and role, and resets', () => {
    const store = createSessionStore();
    store.getState().setSession({ csrfToken: 'tok', userId: 'u1', role: 'admin' });
    expect(store.getState()).toMatchObject({ csrfToken: 'tok', userId: 'u1', role: 'admin' });
    store.getState().reset();
    expect(store.getState()).toMatchObject({
      csrfToken: undefined,
      userId: undefined,
      role: undefined,
    });
  });
});

describe('clearClientState', () => {
  it('@SHL-FR-32 removes per-user comment drafts at sign-out', async () => {
    expect(COMMENT_DRAFTS_KEY).toBe('wrapt.comments.drafts');
    localStorage.setItem(COMMENT_DRAFTS_KEY, '{"user":"u1","new:T-1":"Unsent"}');
    await clearClientState();
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
  });

  it('empties the session, the shell local stores and runs the registered hooks', async () => {
    localStorage.setItem(RECENT_KEY, '{"user":"u1","refs":["T-1"]}');
    localStorage.setItem(SINGLE_KEY_KEY, 'off');
    localStorage.setItem('wrapt.theme', 'dark');
    sessionStore.getState().setSession({ csrfToken: 'tok', userId: 'u1', role: 'member' });
    const hook = vi.fn();
    const off = registerClearHook(hook);
    await clearClientState();
    expect(localStorage.getItem(RECENT_KEY)).toBeNull();
    expect(localStorage.getItem(SINGLE_KEY_KEY)).toBeNull();
    expect(localStorage.getItem('wrapt.theme')).toBe('dark');
    expect(sessionStore.getState().csrfToken).toBeUndefined();
    expect(hook).toHaveBeenCalledOnce();
    off();
    await clearClientState();
    expect(hook).toHaveBeenCalledOnce();
  });

  it('keeps going when a hook fails or storage throws', async () => {
    const bad = registerClearHook(() => Promise.reject(new Error('idb down')));
    const good = vi.fn();
    const off = registerClearHook(good);
    await expect(
      clearClientState({
        storage: {
          removeItem: () => {
            throw new Error('blocked');
          },
        },
      }),
    ).resolves.toBeUndefined();
    expect(good).toHaveBeenCalledOnce();
    bad();
    off();
  });
});
