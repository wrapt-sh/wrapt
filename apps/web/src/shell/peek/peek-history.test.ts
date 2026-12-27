import { describe, expect, it } from 'vitest';
import { decideClose, decideOpen } from './peek-history';

describe('decideOpen (SHL-FR-23)', () => {
  it('pushes an entry, marked as pushed, when no peek is open', () => {
    expect(decideOpen({ open: false, pushed: false })).toEqual({
      mode: 'push',
      pushed: true,
      keepInvoker: false,
    });
  });

  it('replaces the entry when a peek is open, keeping the original invoker', () => {
    expect(decideOpen({ open: true, pushed: true })).toEqual({
      mode: 'replace',
      pushed: true,
      keepInvoker: true,
    });
  });

  it('replaces a deep-linked peek without claiming it was pushed', () => {
    expect(decideOpen({ open: true, pushed: false })).toEqual({
      mode: 'replace',
      pushed: false,
      keepInvoker: true,
    });
  });

  it('ignores a stale pushed flag when no peek is open', () => {
    expect(decideOpen({ open: false, pushed: true }).mode).toBe('push');
  });
});

describe('decideClose (SHL-FR-23)', () => {
  it('goes back when the shell pushed the entry', () => {
    expect(decideClose({ open: true, pushed: true })).toEqual({ mode: 'back' });
  });

  it('replaces the URL without peek when the peek came in on a deep link', () => {
    expect(decideClose({ open: true, pushed: false })).toEqual({ mode: 'replace' });
  });

  it('does nothing when no peek is open', () => {
    expect(decideClose({ open: false, pushed: true })).toEqual({ mode: 'none' });
  });
});
