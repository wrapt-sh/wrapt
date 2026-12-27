import { describe, expect, it } from 'vitest';
import { inboxRowHeight } from './row-height';

describe('Inbox row height (OS3e)', () => {
  it('is 40 px on desktop and 48 px on a phone, where buttons are 44 px tall', () => {
    expect(inboxRowHeight(false)).toBe(40);
    expect(inboxRowHeight(true)).toBe(48);
  });
});
