import { describe, expect, it } from 'vitest';
import { isThreadsRefreshTarget } from './refresh';

const live = { streamLive: true };
const down = { streamLive: false };

describe('isThreadsRefreshTarget', () => {
  it('leaves the chat history alone while the realtime stream is live', () => {
    expect(
      isThreadsRefreshTarget({ queryKey: ['threads', 'aux', 'chat.history', 'TH-1'] }, live),
    ).toBe(false);
  });

  it('refreshes the chat history when the stream is not live', () => {
    expect(
      isThreadsRefreshTarget({ queryKey: ['threads', 'aux', 'chat.history', 'TH-1'] }, down),
    ).toBe(true);
  });

  it('still matches the other threads queries', () => {
    for (const state of [live, down]) {
      expect(isThreadsRefreshTarget({ queryKey: ['threads', 'entity', 'TH-1'] }, state)).toBe(true);
      expect(isThreadsRefreshTarget({ queryKey: ['threads', 'list', {}] }, state)).toBe(true);
      expect(
        isThreadsRefreshTarget({ queryKey: ['threads', 'aux', 'approvals', 'TH-1'] }, state),
      ).toBe(true);
    }
  });

  it('ignores other modules', () => {
    expect(isThreadsRefreshTarget({ queryKey: ['tasks', 'entity', 'T-1'] }, down)).toBe(false);
  });
});
