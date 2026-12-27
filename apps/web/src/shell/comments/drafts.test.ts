import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { clearClientState, sessionStore } from '@/data/session';
import { COMMENT_DRAFTS_KEY } from '@/shell/prefs';
import { createCommentDrafts } from './drafts';

describe('comment drafts @SHL-FR-32', () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStore.getState().setSession({ csrfToken: 'test', userId: 'maya', role: 'member' });
  });
  afterEach(() => {
    sessionStore.getState().reset();
  });
  const user = { id: 'maya', role: 'member' as const };
  it('@SHL-FR-32 refuses a draft from an older session epoch even after the same user signs in again', async () => {
    const oldDrafts = createCommentDrafts(user);
    oldDrafts.write('new:T-1', 'Before sign-out');
    await clearClientState();
    sessionStore
      .getState()
      .setSession({ csrfToken: 'new-session', userId: user.id, role: user.role });
    oldDrafts.write('new:T-1', 'Late private draft');
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
    const currentDrafts = createCommentDrafts(user);
    currentDrafts.write('new:T-1', 'Current draft');
    expect(currentDrafts.read('new:T-1')).toBe('Current draft');
    oldDrafts.remove('new:T-1');
    expect(currentDrafts.read('new:T-1')).toBe('Current draft');
  });
  it('@SHL-FR-32 refuses writes without a signed-in user', () => {
    sessionStore.getState().reset();
    createCommentDrafts(user).write('new:T-1', 'Signed-out draft');
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
  });
  it('restores drafts and removes only the submitted or cancelled edit', () => {
    const drafts = createCommentDrafts(user);
    drafts.write('new:T-1', 'new draft');
    drafts.write('reply:T-1:root', 'reply draft');
    drafts.write('edit:one', 'edit draft');
    expect(createCommentDrafts(user).read('edit:one')).toBe('edit draft');
    drafts.remove('edit:one');
    expect(drafts.read('new:T-1')).toBe('new draft');
    expect(drafts.read('reply:T-1:root')).toBe('reply draft');
    expect(drafts.read('edit:one')).toBe('');
  });
  it('ignores another user’s drafts and never accesses storage for guests', () => {
    createCommentDrafts(user).write('new:T-1', 'private');
    expect(createCommentDrafts({ ...user, id: 'tom' }).read('new:T-1')).toBe('');
    const get = vi.spyOn(Storage.prototype, 'getItem'),
      set = vi.spyOn(Storage.prototype, 'setItem'),
      remove = vi.spyOn(Storage.prototype, 'removeItem');
    const guest = createCommentDrafts({ id: 'guest', role: 'guest' });
    expect(guest.read('new:T-1')).toBe('');
    guest.write('new:T-1', 'no');
    guest.remove('new:T-1');
    expect(get).not.toHaveBeenCalled();
    expect(set).not.toHaveBeenCalled();
    expect(remove).not.toHaveBeenCalled();
    vi.restoreAllMocks();
  });
  it('survives invalid JSON and every throwing storage operation', () => {
    localStorage.setItem(COMMENT_DRAFTS_KEY, '{');
    expect(createCommentDrafts(user).read('new:T-1')).toBe('');
    const storage = {
      getItem() {
        throw new Error('blocked');
      },
      setItem() {
        throw new Error('blocked');
      },
      removeItem() {
        throw new Error('blocked');
      },
    };
    const drafts = createCommentDrafts(user, storage);
    expect(drafts.read('one')).toBe('');
    expect(() => {
      drafts.write('one', 'text');
      drafts.remove('one');
    }).not.toThrow();
  });
});
