import { describe, expect, it } from 'vitest';
import { fingerprintGroups, machineAddress, minutesUntil } from './pairing-format';

describe('fingerprintGroups', () => {
  it('splits the digest into groups of four after SHA256:', () => {
    expect(fingerprintGroups('SHA256:q3Vt9KxLm2Pa7WdE4nRb8ZcYh1UoGf5sJ0iT6vNx3Ak')).toBe(
      'SHA256:q3Vt 9KxL m2Pa 7WdE 4nRb 8ZcY h1Uo Gf5s J0iT 6vNx 3Ak',
    );
  });

  it('keeps a short last group and returns other text as it is', () => {
    expect(fingerprintGroups('SHA256:abcde')).toBe('SHA256:abcd e');
    expect(fingerprintGroups('no colon')).toBe('no colon');
  });
});

describe('machineAddress', () => {
  it('leaves out the default port and keeps another one', () => {
    expect(machineAddress({ address: '192.168.1.40', port: 8097 })).toBe('192.168.1.40');
    expect(machineAddress({ address: 'attic.example', port: 9000 })).toBe('attic.example:9000');
  });
});

describe('minutesUntil', () => {
  it('rounds to whole minutes, at least one', () => {
    const now = Date.parse('2026-12-02T10:00:00.000Z');
    expect(minutesUntil('2026-12-02T11:00:00.000Z', now)).toBe(60);
    expect(minutesUntil('2026-12-02T10:00:10.000Z', now)).toBe(1);
    expect(minutesUntil('2026-12-02T09:00:00.000Z', now)).toBe(1);
  });
});
