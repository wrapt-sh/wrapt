import { describe, expect, it } from 'vitest';
import {
  MAX_BODY_BYTES,
  MAX_RECIPIENTS,
  MAX_SUBJECT,
  addressError,
  canSend,
  composeError,
  isEmailAddress,
  parseCc,
} from './validate';

const draft = (over: Partial<Parameters<typeof composeError>[0]> = {}) => ({
  to: ['jonas@kestrel-robotics.example'],
  cc: '',
  subject: 'Next steps',
  body: 'Hello',
  ...over,
});

describe('limits', () => {
  it('are those of ADR-0110', () => {
    expect([MAX_RECIPIENTS, MAX_SUBJECT, MAX_BODY_BYTES]).toEqual([20, 200, 102_400]);
  });
});

describe('isEmailAddress', () => {
  it.each(['a@b.example', 'first.last+tag@sub.example.com'])('accepts %s', (value) => {
    expect(isEmailAddress(value)).toBe(true);
  });
  it.each(['', 'plain', 'a@b', '@b.example', 'a b@c.example', 'a@b.example\r\nBcc: x@y.example'])(
    'refuses %j',
    (value) => {
      expect(isEmailAddress(value)).toBe(false);
    },
  );
});

describe('addressError', () => {
  it('names the address, as the mockup does', () => {
    expect(addressError('nobody')).toBe('nobody is not a valid email address.');
    expect(addressError('a@b.example')).toBe('');
  });
});

describe('parseCc', () => {
  it('splits on commas, semicolons and spaces and drops empties', () => {
    expect(parseCc(' a@b.example, c@d.example;e@f.example  ')).toEqual([
      'a@b.example',
      'c@d.example',
      'e@f.example',
    ]);
    expect(parseCc('')).toEqual([]);
  });
});

describe('composeError', () => {
  it('is empty for a good draft', () => {
    expect(composeError(draft())).toBe('');
  });

  it('names a bad Cc address', () => {
    expect(composeError(draft({ cc: 'ok@b.example, nope' }))).toBe(
      'Cc: nope is not a valid email address.',
    );
  });

  it('allows 20 recipients in To and Cc together and refuses 21', () => {
    const to = Array.from({ length: 10 }, (_, i) => `t${String(i)}@x.example`);
    const cc = (n: number) =>
      Array.from({ length: n }, (_, i) => `c${String(i)}@x.example`).join(',');
    expect(composeError(draft({ to, cc: cc(10) }))).toBe('');
    expect(composeError(draft({ to, cc: cc(11) }))).toBe(
      'At most 20 recipients in To and Cc together.',
    );
  });

  it('allows a 200-character subject and refuses 201', () => {
    expect(composeError(draft({ subject: 'x'.repeat(200) }))).toBe('');
    expect(composeError(draft({ subject: 'x'.repeat(201) }))).toBe(
      'The subject is at most 200 characters.',
    );
  });

  it('allows a 100 KB body and refuses one byte more, counting bytes not characters', () => {
    expect(composeError(draft({ body: 'x'.repeat(MAX_BODY_BYTES) }))).toBe('');
    expect(composeError(draft({ body: 'x'.repeat(MAX_BODY_BYTES + 1) }))).toBe(
      'The message is at most 100 KB.',
    );
    // Two bytes per character: half the characters already exceed the limit.
    expect(composeError(draft({ body: 'é'.repeat(MAX_BODY_BYTES / 2 + 1) }))).toBe(
      'The message is at most 100 KB.',
    );
  });

  it('refuses a line break in the subject or an address (header injection)', () => {
    expect(composeError(draft({ subject: 'Hi\r\nBcc: x@y.example' }))).toBe(
      'The subject must be one line.',
    );
    expect(composeError(draft({ subject: 'Hi\nthere' }))).toBe('The subject must be one line.');
    expect(composeError(draft({ to: ['a@b.example\nBcc: c@d.example'] }))).toBe(
      'a@b.example\nBcc: c@d.example is not a valid email address.',
    );
  });
});

describe('canSend', () => {
  it('needs a recipient, a non-blank subject and no error', () => {
    expect(canSend(draft())).toBe(true);
    expect(canSend(draft({ to: [] }))).toBe(false);
    expect(canSend(draft({ subject: '' }))).toBe(false);
    expect(canSend(draft({ subject: '   ' }))).toBe(false);
    expect(canSend(draft({ cc: 'bad' }))).toBe(false);
    expect(canSend(draft({ subject: 'x'.repeat(201) }))).toBe(false);
  });

  it('does not need a body', () => {
    expect(canSend(draft({ body: '' }))).toBe(true);
  });
});
