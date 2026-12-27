import { describe, expect, it } from 'vitest';
import { linkTarget, pasteNeedsConfirmation } from './security';

describe('untrusted terminal links', () => {
  it('accepts the app host and its subdomains; other hosts need confirmation', () => {
    expect(linkTarget('https://wrapt.example/docs', 'https://wrapt.example')).toEqual({
      url: 'https://wrapt.example/docs',
      external: false,
    });
    expect(linkTarget('https://docs.wrapt.example/a', 'https://wrapt.example')?.external).toBe(
      false,
    );
    expect(
      linkTarget('https://wrapt.example.attacker.example/a', 'https://wrapt.example')?.external,
    ).toBe(true);
    expect(linkTarget('https://other.example/path', 'https://wrapt.example')?.external).toBe(true);
  });
  it.each(['javascript:alert(1)', 'data:text/plain,hello', 'file:///etc/hosts', 'not a URL'])(
    'refuses %s',
    (url) => {
      expect(linkTarget(url, 'https://wrapt.example')).toBeUndefined();
    },
  );
});
describe('paste confirmation', () => {
  it('allows up to five lines and tabs; asks for six lines or control characters', () => {
    expect(pasteNeedsConfirmation('a\tb\nc\nd\ne\nf')).toBe(false);
    expect(pasteNeedsConfirmation('1\n2\n3\n4\n5\n6')).toBe(true);
    expect(pasteNeedsConfirmation('1\r\n2\r\n3\r\n4\r\n5')).toBe(false);
    for (const code of [0, 7, 8, 13, 27, 31, 127, 159]) {
      expect(pasteNeedsConfirmation(`echo${String.fromCharCode(code)}danger`)).toBe(true);
    }
  });
});
