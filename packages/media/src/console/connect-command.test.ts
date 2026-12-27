import { describe, expect, it } from 'vitest';
import { connectCommand } from './connect-command';

describe('connectCommand', () => {
  it('builds the ssh command for a thread key', () => {
    expect(connectCommand('TH-1')).toBe('wrapt thread ssh TH-1');
  });
});
