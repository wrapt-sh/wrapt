import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createLocalPrefs, RECENT_KEY, SINGLE_KEY_KEY } from './prefs';

const member = { id: 'u-1', role: 'member' as const };
const guest = { id: 'u-g', role: 'guest' as const };

beforeEach(() => {
  localStorage.clear();
});

describe('LocalPrefs', () => {
  it('uses the two documented keys', () => {
    expect(SINGLE_KEY_KEY).toBe('wrapt.shortcuts.single-key');
    expect(RECENT_KEY).toBe('wrapt.palette.recent');
  });

  describe('single-key shortcuts', () => {
    it('defaults to on and persists the off switch as "off"', () => {
      const prefs = createLocalPrefs({ user: member });
      expect(prefs.singleKeyShortcuts()).toBe(true);
      prefs.setSingleKeyShortcuts(false);
      expect(localStorage.getItem(SINGLE_KEY_KEY)).toBe('off');
      expect(createLocalPrefs({ user: member }).singleKeyShortcuts()).toBe(false);
      prefs.setSingleKeyShortcuts(true);
      expect(localStorage.getItem(SINGLE_KEY_KEY)).toBeNull();
    });

    it('is kept for guests too (an accessibility setting)', () => {
      const prefs = createLocalPrefs({ user: guest });
      prefs.setSingleKeyShortcuts(false);
      expect(createLocalPrefs({ user: guest }).singleKeyShortcuts()).toBe(false);
    });
  });

  describe('legacy recent refs (read once, then moved to the server)', () => {
    const keep = (user: string, refs: unknown) => {
      localStorage.setItem(RECENT_KEY, JSON.stringify({ user, refs }));
    };

    it('reads refs only, newest first, at most 10', () => {
      keep(
        member.id,
        Array.from({ length: 12 }, (_, i) => `T-${String(12 - i)}`),
      );
      const refs = createLocalPrefs({ user: member }).recentRefs();
      expect(refs).toHaveLength(10);
      expect(refs.slice(0, 3)).toEqual(['T-12', 'T-11', 'T-10']);
    });

    it('reads nothing for a guest', () => {
      keep(guest.id, ['T-205']);
      expect(createLocalPrefs({ user: guest }).recentRefs()).toEqual([]);
    });

    it("drops another user's recents (keyed by user id)", () => {
      keep(member.id, ['T-205']);
      const other = createLocalPrefs({ user: { id: 'u-2', role: 'member' } });
      expect(other.recentRefs()).toEqual([]);
      expect(localStorage.getItem(RECENT_KEY)).toBeNull();
      expect(createLocalPrefs({ user: member }).recentRefs()).toEqual([]);
    });

    it('survives corrupt stored data', () => {
      localStorage.setItem(RECENT_KEY, '{nope');
      expect(createLocalPrefs({ user: member }).recentRefs()).toEqual([]);
      keep('u-1', [1, 'T-1', {}]);
      expect(createLocalPrefs({ user: member }).recentRefs()).toEqual(['T-1']);
    });

    it('can be cleared', () => {
      keep(member.id, ['T-1']);
      const prefs = createLocalPrefs({ user: member });
      prefs.clearRecentRefs();
      expect(prefs.recentRefs()).toEqual([]);
      expect(localStorage.getItem(RECENT_KEY)).toBeNull();
    });
  });

  describe('a throwing localStorage', () => {
    it('falls back to defaults and never throws', () => {
      const boom = () => {
        throw new Error('blocked');
      };
      vi.spyOn(Storage.prototype, 'getItem').mockImplementation(boom);
      vi.spyOn(Storage.prototype, 'setItem').mockImplementation(boom);
      vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(boom);
      const prefs = createLocalPrefs({ user: member });
      expect(prefs.singleKeyShortcuts()).toBe(true);
      expect(prefs.recentRefs()).toEqual([]);
      expect(() => {
        prefs.setSingleKeyShortcuts(false);
        prefs.clearRecentRefs();
      }).not.toThrow();
      vi.restoreAllMocks();
    });

    it('works when localStorage itself is unavailable', () => {
      const prefs = createLocalPrefs({ user: member, storage: null });
      prefs.clearRecentRefs();
      expect(prefs.recentRefs()).toEqual([]);
      expect(prefs.singleKeyShortcuts()).toBe(true);
    });
  });
});
