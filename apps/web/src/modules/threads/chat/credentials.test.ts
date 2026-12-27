import { describe, expect, it } from 'vitest';
import { missingCredentialsText } from './credentials';

describe('missingCredentialsText', () => {
  it('names one missing key', () => {
    expect(missingCredentialsText(['Acme API key'])).toBe(
      'No Acme key: this thread runs without Acme.',
    );
    expect(missingCredentialsText(['Acme key'])).toBe(
      'No Acme key: this thread runs without Acme.',
    );
    expect(missingCredentialsText(['Acme api KEY'])).toBe(
      'No Acme key: this thread runs without Acme.',
    );
  });

  it('joins several keys', () => {
    expect(missingCredentialsText(['Acme API key', 'Orbit key'])).toBe(
      'No Acme and Orbit keys: this thread runs without them.',
    );
    expect(missingCredentialsText(['Acme API key', 'Orbit key', 'Zeta API key'])).toBe(
      'No Acme, Orbit and Zeta keys: this thread runs without them.',
    );
  });

  it('keeps a label that is not a key as it is', () => {
    expect(missingCredentialsText(['Acme login'])).toBe(
      'No Acme login: this thread runs without it.',
    );
    expect(missingCredentialsText(['Acme API key', 'Orbit login'])).toBe(
      'No Acme and Orbit login: this thread runs without them.',
    );
  });
});
