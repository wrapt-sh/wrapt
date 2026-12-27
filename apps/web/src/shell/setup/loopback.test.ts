import { describe, expect, it } from 'vitest';
import { isLoopbackHost, isLoopbackUrl, isPublicUrl } from './loopback';

describe('loopback origins', () => {
  it.each(['localhost', 'LOCALHOST', '127.0.0.1', '[::1]', '::1'])('%s is loopback', (host) => {
    expect(isLoopbackHost(host)).toBe(true);
  });

  it.each(['wrapt.example', '192.0.2.10', 'localhost.example', '127.0.0.2', ''])(
    '%s is not loopback',
    (host) => {
      expect(isLoopbackHost(host)).toBe(false);
    },
  );

  it('reads the host of a URL, with any port or path', () => {
    expect(isLoopbackUrl('http://localhost:5173/setup#token=x')).toBe(true);
    expect(isLoopbackUrl('http://127.0.0.1:8080/setup')).toBe(true);
    expect(isLoopbackUrl('http://[::1]:8080/setup')).toBe(true);
    expect(isLoopbackUrl('https://wrapt.example/setup')).toBe(false);
    expect(isLoopbackUrl('http://app.example/setup?next=localhost')).toBe(false);
  });

  it('is false for a string that is not a URL', () => {
    expect(isLoopbackUrl('not a url')).toBe(false);
  });
});

describe('public addresses', () => {
  it.each(['https://wrapt.example', 'https://wrapt.example:8443/setup', 'https://172.32.0.1'])(
    '%s is public',
    (href) => {
      expect(isPublicUrl(href)).toBe(true);
    },
  );

  it.each([
    'http://wrapt.example',
    'https://localhost',
    'https://mac-mini.local',
    'https://192.168.1.20',
    'https://10.0.0.4',
    'https://172.16.0.1',
    'https://169.254.1.1',
    'not an address',
  ])('%s is not', (href) => {
    expect(isPublicUrl(href)).toBe(false);
  });
});
