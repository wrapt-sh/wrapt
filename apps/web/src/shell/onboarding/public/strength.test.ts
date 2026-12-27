import { describe, expect, it } from 'vitest';
import { passwordProblemMessage, strengthOf } from './strength';

describe('strengthOf', () => {
  it('says what is needed when the field is empty', () => {
    expect(strengthOf('')).toMatchObject({
      level: 'empty',
      width: 0,
      text: 'At least 12 characters',
    });
  });

  it('calls under 12 characters too short, by length only', () => {
    const info = strengthOf('abcdefghijk');
    expect(info.level).toBe('short');
    expect(info.text).toBe('Too short: use at least 12 characters');
    expect(info.width).toBeGreaterThanOrEqual(8);
    expect(info.width).toBeLessThan(65);
  });

  it('calls 12 to 15 characters fine', () => {
    expect(strengthOf('a'.repeat(12))).toMatchObject({ level: 'fine', width: 65, text: 'Fine' });
    expect(strengthOf('a'.repeat(15)).level).toBe('fine');
  });

  it('calls 16 or more characters strong', () => {
    expect(strengthOf('a'.repeat(16))).toMatchObject({
      level: 'strong',
      width: 100,
      text: 'Strong',
    });
  });

  it('does not judge a common password: the server does', () => {
    expect(strengthOf('password1234').level).toBe('fine');
  });
});

describe('passwordProblemMessage', () => {
  it.each([
    ['password_too_short', 'That password is too short. Use at least 12 characters.'],
    ['password_too_long', 'That password is too long.'],
    ['password_too_common', 'That password is too common. Choose another.'],
    ['common', 'That password is too common. Choose another.'],
    ['password_contains_email', 'That password contains your email name. Choose another.'],
    ['contains_email', 'That password contains your email name. Choose another.'],
  ])('maps the server code %s', (code, message) => {
    expect(passwordProblemMessage(code)).toBe(message);
  });

  it('falls back to a general message for an unknown or missing code', () => {
    expect(passwordProblemMessage('something_new')).toBe('That password is not accepted.');
    expect(passwordProblemMessage(undefined)).toBe('That password is not accepted.');
  });
});
