import { afterEach, describe, expect, it, vi } from 'vitest';
import { computerWord, computerWordOf } from './computer';

describe('computerWordOf', () => {
  it.each([
    ['macOS', 'Mac'],
    ['MacIntel', 'Mac'],
    ['Windows', 'PC'],
    ['Win32', 'PC'],
    ['Linux x86_64', 'computer'],
    ['Android', 'computer'],
    ['', 'computer'],
  ])('reads %s as %s', (platform, word) => {
    expect(computerWordOf(platform)).toBe(word);
  });
});

describe('computerWord', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('prefers userAgentData.platform over navigator.platform', () => {
    vi.stubGlobal('navigator', { userAgentData: { platform: 'macOS' }, platform: 'Win32' });
    expect(computerWord()).toBe('Mac');
  });

  it('falls back to navigator.platform when there is no userAgentData', () => {
    vi.stubGlobal('navigator', { platform: 'Win32' });
    expect(computerWord()).toBe('PC');
  });

  it('says computer for anything else', () => {
    vi.stubGlobal('navigator', { platform: 'Linux x86_64' });
    expect(computerWord()).toBe('computer');
  });
});
