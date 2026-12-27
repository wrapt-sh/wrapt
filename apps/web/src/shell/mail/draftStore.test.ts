import { beforeEach, describe, expect, it, vi } from 'vitest';
import { clearClientState, sessionStore } from '@/data/session';
import {
  allowedReturnTo,
  clearDraft,
  consumeDraft,
  DRAFT_MAX_AGE_MS,
  draftKey,
  hasDraft,
  peekDraft,
  peekReviewEdit,
  saveReviewEdit,
  saveDraft,
  type StoredDraft,
} from './draftStore';

const DRAFT: StoredDraft = {
  to: [{ name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' }],
  cc: 'sam@driftwood.example',
  subject: 'Next steps',
  body: 'Hi Jonas,\n\n**Two things**.',
};

beforeEach(() => {
  sessionStorage.clear();
  vi.restoreAllMocks();
});

describe('draftStore', () => {
  it('restores what was saved and consumes it once', () => {
    expect(saveDraft('/crm/people/P-1', DRAFT)).toBe(true);
    expect(hasDraft('/crm/people/P-1')).toBe(true);
    expect(consumeDraft('/crm/people/P-1')).toEqual(DRAFT);
    expect(consumeDraft('/crm/people/P-1')).toBeUndefined();
    expect(hasDraft('/crm/people/P-1')).toBe(false);
  });

  it('is keyed by the return path, so another page does not see it', () => {
    saveDraft('/campaigns/MC-1?partner=2', DRAFT);
    expect(consumeDraft('/campaigns/MC-1?partner=1')).toBeUndefined();
    expect(consumeDraft('/campaigns/MC-1?partner=2')).toEqual(DRAFT);
  });

  it('ignores the OAuth return params and the order of the others when matching', () => {
    saveDraft('/campaigns/MC-1?b=2&partner=2', DRAFT);
    expect(draftKey('/campaigns/MC-1?partner=2&b=2&oauth=connected&email=enabled')).toBe(
      draftKey('/campaigns/MC-1?b=2&partner=2'),
    );
    expect(consumeDraft('/campaigns/MC-1?partner=2&b=2&email=declined&oauth=connected')).toEqual(
      DRAFT,
    );
  });

  it('drops a draft the person did not come back for', () => {
    saveDraft('/crm/people/P-1', DRAFT, 1_000);
    expect(consumeDraft('/crm/people/P-1', 1_000 + DRAFT_MAX_AGE_MS + 1)).toBeUndefined();
    expect(hasDraft('/crm/people/P-1')).toBe(false);
  });

  it('ignores a stored value that is not a draft', () => {
    sessionStorage.setItem(draftKey('/x'), '{"savedAt":1,"draft":{"to":"nobody"}}');
    expect(consumeDraft('/x', 2)).toBeUndefined();
    sessionStorage.setItem(draftKey('/x'), 'not json');
    expect(consumeDraft('/x')).toBeUndefined();
  });

  it('clears a draft', () => {
    saveDraft('/x', DRAFT);
    clearDraft('/x');
    expect(hasDraft('/x')).toBe(false);
  });

  it('never throws when storage is blocked', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    expect(saveDraft('/x', DRAFT)).toBe(false);
    expect(consumeDraft('/x')).toBeUndefined();
    expect(hasDraft('/x')).toBe(false);
    expect(() => {
      clearDraft('/x');
    }).not.toThrow();
  });
});

describe('allowedReturnTo', () => {
  it.each([
    '/settings/connections',
    '/settings/connections?x=1',
    '/crm/people/P-12',
    '/campaigns/MC-1?tab=partners&partner=p-1',
    '/review/PC-48',
    '/welcome',
    '/inbox/review',
    '/inbox/review?item=PC-48',
    '/r/PC-48',
  ])('keeps %s', (path) => {
    expect(allowedReturnTo(path)).toBe(path);
  });

  it.each(['/tasks/T-1', '//evil.example/crm/', 'https://x.example/crm/'])(
    'falls back to Settings for %s',
    (path) => {
      expect(allowedReturnTo(path)).toBe('/settings/connections');
    },
  );
});

describe('draftStore owner binding', () => {
  const signIn = (userId: string) => {
    sessionStore.getState().setSession({ csrfToken: 'csrf', userId, role: 'member' });
  };

  beforeEach(() => {
    sessionStore.getState().reset();
  });

  it("does not restore user A's draft for user B on the same page", () => {
    signIn('user-a');
    expect(saveDraft('/crm/people/P-1', DRAFT)).toBe(true);
    expect(hasDraft('/crm/people/P-1')).toBe(true);

    signIn('user-b');
    expect(hasDraft('/crm/people/P-1')).toBe(false);
    expect(peekDraft('/crm/people/P-1')).toBeUndefined();
    expect(consumeDraft('/crm/people/P-1')).toBeUndefined();
  });

  it('still restores the draft for its own user', () => {
    signIn('user-a');
    saveDraft('/crm/people/P-1', DRAFT);
    expect(peekDraft('/crm/people/P-1')).toEqual(DRAFT);
  });

  it('clearClientState() clears every kept draft', async () => {
    signIn('user-a');
    saveDraft('/crm/people/P-1', DRAFT);
    saveDraft('/campaigns/partners/p-2', DRAFT);

    await clearClientState();

    signIn('user-a');
    expect(hasDraft('/crm/people/P-1')).toBe(false);
    expect(hasDraft('/campaigns/partners/p-2')).toBe(false);
    expect(sessionStorage.length).toBe(0);
  });
});

describe('review edit kept across the Google redirect', () => {
  const EDIT = {
    version: 3,
    mail: { to: 'ravi@x.example', cc: '', subject: 'Hello', text: 'Body' },
    note: 'because',
  };

  beforeEach(() => {
    sessionStorage.clear();
    sessionStore.getState().setSession({ csrfToken: 'csrf', userId: 'user-a', role: 'member' });
  });

  it('restores the fields with the proposal version, for the same user only', () => {
    expect(saveReviewEdit('PC-48', EDIT)).toBe(true);
    expect(peekReviewEdit('PC-48')).toEqual(EDIT);
    sessionStore.getState().setSession({ csrfToken: 'csrf', userId: 'user-b', role: 'member' });
    expect(peekReviewEdit('PC-48')).toBeUndefined();
  });

  it('drops an old edit and is cleared with the client state', async () => {
    saveReviewEdit('PC-48', EDIT, Date.now() - DRAFT_MAX_AGE_MS - 1);
    expect(peekReviewEdit('PC-48')).toBeUndefined();
    saveReviewEdit('PC-48', EDIT);
    await clearClientState();
    sessionStore.getState().setSession({ csrfToken: 'csrf', userId: 'user-a', role: 'member' });
    expect(peekReviewEdit('PC-48')).toBeUndefined();
  });
});
