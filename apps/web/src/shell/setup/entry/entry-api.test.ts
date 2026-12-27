import { describe, expect, it } from 'vitest';
import { joinTarget, setupCodeFrom } from './entry-api';

describe('setupCodeFrom', () => {
  it.each([
    ['wsetup_abc', 'wsetup_abc'],
    ['  wsetup_abc \n', 'wsetup_abc'],
    ['wsetup_ab\n  cd', 'wsetup_abcd'],
    ['https://wrapt.example/setup#token=wsetup_abc', 'wsetup_abc'],
    ['http://localhost:7300/setup#token=wsetup_abc&x=1', 'wsetup_abc'],
    ['  /setup#token=wsetup_abc  ', 'wsetup_abc'],
    ['https://wrapt.example/setup#token=wsetup%5Fabc', 'wsetup_abc'],
    ['', ''],
  ])('reads %j as %j', (input, token) => {
    expect(setupCodeFrom(input)).toBe(token);
  });
});

describe('joinTarget', () => {
  const own = 'https://wrapt.example';

  it.each([
    ['https://work.example/invite#abc', 'https://work.example/invite#abc'],
    ['https://work.example', 'https://work.example/'],
    ['  https://work.example/x  ', 'https://work.example/x'],
    ['work.example', 'https://work.example/'],
    ['work.example/invite#abc', 'https://work.example/invite#abc'],
    ['http://localhost:7300/invite#abc', 'http://localhost:7300/invite#abc'],
    ['http://127.0.0.1:8080', 'http://127.0.0.1:8080/'],
    ['http://[::1]:8080/', 'http://[::1]:8080/'],
    ['localhost:7300', 'http://localhost:7300/'],
  ])('sends %j to %j', (value, url) => {
    expect(joinTarget(value, own)).toEqual({ kind: 'go', url });
  });

  it.each([
    'http://work.example/invite',
    'ftp://work.example',
    'javascript:alert(1)',
    'not an address',
    '',
    '   ',
  ])('refuses %j as no address', (value) => {
    expect(joinTarget(value, own)).toEqual({ kind: 'invalid' });
  });

  it("refuses this instance's own origin, with a path, a fragment or a port spelled out", () => {
    expect(joinTarget('https://wrapt.example', own)).toEqual({ kind: 'own' });
    expect(joinTarget('https://wrapt.example/invite#abc', own)).toEqual({ kind: 'own' });
    expect(joinTarget('https://wrapt.example:443/', own)).toEqual({ kind: 'own' });
    expect(joinTarget('wrapt.example', own)).toEqual({ kind: 'own' });
    expect(joinTarget('http://localhost:7300/', 'http://localhost:7300')).toEqual({ kind: 'own' });
  });

  it('does not take another port or host of the same name as this instance', () => {
    expect(joinTarget('https://wrapt.example:8443/', own)).toEqual({
      kind: 'go',
      url: 'https://wrapt.example:8443/',
    });
    expect(joinTarget('https://other.wrapt.example/', own)).toMatchObject({ kind: 'go' });
  });
});
