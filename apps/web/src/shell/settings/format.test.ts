import { describe, expect, it } from 'vitest';
import { formatDate, formatDateTime, signInMethodLabel, summariseUserAgent } from './format';

const CHROME_MAC =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36';

describe('summariseUserAgent', () => {
  it.each([
    [CHROME_MAC, 'Chrome on macOS'],
    [
      'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:131.0) Gecko/20100101 Firefox/131.0',
      'Firefox on Windows',
    ],
    [
      'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1',
      'Safari on iOS',
    ],
    [
      'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/130.0.0.0 Safari/537.36 Edg/130.0.0.0',
      'Edge on Windows',
    ],
    ['curl/8.7.1', 'curl'],
    ['', 'Unknown device'],
    [null, 'Unknown device'],
    ['something else', 'Unknown device'],
  ])('%j -> %s', (ua, expected) => {
    expect(summariseUserAgent(ua)).toBe(expected);
  });
});

describe('formatDate', () => {
  it('shows a date, and "Never" for a missing or bad time', () => {
    expect(formatDate('2026-10-02T12:00:00Z')).toMatch(/2 Oct 2026/);
    expect(formatDateTime('2026-10-02T12:00:00Z')).toMatch(/2 Oct 2026/);
    expect(formatDate(null)).toBe('Never');
    expect(formatDateTime('nonsense')).toBe('Never');
  });
});

describe('signInMethodLabel', () => {
  it('names the built-in methods', () => {
    expect(signInMethodLabel('google')).toBe('Google');
    expect(signInMethodLabel('password')).toBe('Password');
    expect(signInMethodLabel('dev')).toBe('Development sign-in');
  });

  it('shows the provider name for a provider session, never the method id', () => {
    expect(signInMethodLabel('oidc', 'Acme SSO')).toBe('Acme SSO');
    expect(signInMethodLabel('google', 'Google')).toBe('Google');
  });

  it('says Single sign-on for a provider session whose provider has no name', () => {
    expect(signInMethodLabel('oidc')).toBe('Single sign-on');
    expect(signInMethodLabel('oidc', null)).toBe('Single sign-on');
  });
});
