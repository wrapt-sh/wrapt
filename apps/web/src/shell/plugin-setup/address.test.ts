import { describe, expect, it } from 'vitest';
import { cookieDomainOf, freeName, hostOf, slugOf } from './address';

describe('hostOf', () => {
  it.each([
    ['acme.example', 'acme.example'],
    ['  https://ACME.example/pricing?x=1 ', 'acme.example'],
    ['http://www.acme.example', 'www.acme.example'],
    ['acme.example.', 'acme.example'],
    ['bücher.example', 'xn--bcher-kva.example'],
    ['localhost', 'localhost'],
    ['192.0.2.10', '192.0.2.10'],
    // Visits are matched by the host alone, so a port is not part of it.
    ['http://localhost:3000/', 'localhost'],
    ['acme.example:8443', 'acme.example'],
  ])('reads %s as %s', (typed, host) => {
    expect(hostOf(typed)).toBe(host);
  });

  it.each([
    '',
    '  ',
    'acme',
    'acme.',
    'https://',
    'mailto:maya@acme.example',
    'a b.example',
    '[::1]',
  ])('does not take %j for an address', (typed) => {
    expect(hostOf(typed)).toBeNull();
  });
});

describe('cookieDomainOf', () => {
  it('spans the site and its subdomains', () => {
    expect(cookieDomainOf('acme.example')).toBe('acme.example');
    expect(cookieDomainOf('www.acme.example')).toBe('acme.example');
  });

  it('is left to the browser where a cookie cannot span anything', () => {
    expect(cookieDomainOf('localhost')).toBeNull();
    expect(cookieDomainOf('192.0.2.10')).toBeNull();
  });
});

describe('names', () => {
  it('makes a slug from an address', () => {
    expect(slugOf('www.acme.example')).toBe('acme-example');
    expect(slugOf('app.acme.example')).toBe('app-acme-example');
    expect(slugOf(`${'long-'.repeat(20)}.example`).length).toBeLessThanOrEqual(57);
  });

  it('counts up while a name is taken', () => {
    expect(freeName('acme', new Set())).toBe('acme');
    expect(freeName('acme', new Set(['acme', 'acme-2']))).toBe('acme-3');
  });
});
