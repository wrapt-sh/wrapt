/**
 * The advisory password hint of every new-password field (ADR-0120 section 3, plan D7): length
 * only. The common-password and email-name rules exist only as the server's answer
 * (`invalid_password` with a `code`), which `passwordProblemMessage` turns into text.
 */

export type StrengthLevel = 'empty' | 'short' | 'fine' | 'strong';

export interface Strength {
  level: StrengthLevel;
  /** The bar's fill, in percent. */
  width: number;
  text: string;
}

export function strengthOf(value: string): Strength {
  const n = value.length;
  if (n === 0) return { level: 'empty', width: 0, text: 'At least 12 characters' };
  if (n < 12) {
    return {
      level: 'short',
      width: Math.max(8, Math.round((n / 12) * 40)),
      text: 'Too short: use at least 12 characters',
    };
  }
  if (n < 16) return { level: 'fine', width: 65, text: 'Fine' };
  return { level: 'strong', width: 100, text: 'Strong' };
}

/**
 * The text for the server's password policy code. The server sends `password_too_short`,
 * `password_too_long`, `password_too_common` and `password_contains_email`; the short forms
 * `common` and `contains_email` are accepted too.
 */
export function passwordProblemMessage(code: string | undefined): string {
  switch (code) {
    case 'password_too_short':
      return 'That password is too short. Use at least 12 characters.';
    case 'password_too_long':
      return 'That password is too long.';
    case 'password_too_common':
    case 'common':
      return 'That password is too common. Choose another.';
    case 'password_contains_email':
    case 'contains_email':
      return 'That password contains your email name. Choose another.';
    default:
      return 'That password is not accepted.';
  }
}
