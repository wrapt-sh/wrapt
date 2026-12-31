/**
 * The compose dialog's checks (ADR-0110 section 3, PRD-13), the same ones the server applies, so
 * the dialog says why before Send does. Messages follow the mockup's `mlErrText` (mockup/mail.js).
 */

export const MAX_RECIPIENTS = 20;
export const MAX_SUBJECT = 200;
/** 100 KB of UTF-8 Markdown. */
export const MAX_BODY_BYTES = 100 * 1024;

/** The mockup's `mlEmailOk`: something, an @, something, a dot, something; no whitespace (so no CR or LF). */
const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const LINE_BREAK = /[\r\n]/;

export const isEmailAddress = (value: string): boolean => EMAIL.test(value);

/** The message for one address that is not valid, or `''` when it is. */
export const addressError = (value: string): string =>
  isEmailAddress(value) ? '' : `${value} is not a valid email address.`;

/** The Cc field's text as a list: commas, semicolons or spaces separate addresses. */
export const parseCc = (cc: string): string[] => cc.split(/[,;\s]+/).filter(Boolean);

/** What the dialog holds: `to` are the chips' addresses, `cc` is the field's text. */
export interface ComposeDraft {
  to: readonly string[];
  cc: string;
  subject: string;
  body: string;
}

const encoder = /* #__PURE__ */ new TextEncoder();

/**
 * The first problem with the draft as one line of text, or `''`. To and Cc are counted together;
 * the subject and the addresses are header values, so a line break in any of them is refused.
 */
export function composeError(draft: ComposeDraft): string {
  const cc = parseCc(draft.cc);
  const badTo = draft.to.find((a) => !isEmailAddress(a));
  if (badTo !== undefined) return addressError(badTo);
  const badCc = cc.find((a) => !isEmailAddress(a));
  if (badCc !== undefined) return `Cc: ${badCc} is not a valid email address.`;
  if (draft.to.length + cc.length > MAX_RECIPIENTS)
    return `At most ${String(MAX_RECIPIENTS)} recipients in To and Cc together.`;
  if (LINE_BREAK.test(draft.subject)) return 'The subject must be one line.';
  if (draft.subject.length > MAX_SUBJECT)
    return `The subject is at most ${String(MAX_SUBJECT)} characters.`;
  if (encoder.encode(draft.body).length > MAX_BODY_BYTES) return 'The message is at most 100 KB.';
  return '';
}

/** The mockup's `mlValid`: a recipient, a subject with something in it, and no error. */
export const canSend = (draft: ComposeDraft): boolean =>
  draft.to.length > 0 && draft.subject.trim().length > 0 && composeError(draft) === '';
