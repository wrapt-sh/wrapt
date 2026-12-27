import { MAIL_DRAFT_PREFIX, sessionStore } from '@/data/session';
import type { Recipient } from './types';

/**
 * The compose dialog's text across the Google redirect (MAIL-FR-03): saved to `sessionStorage`
 * just before the person leaves, read once when the dialog opens again on the page they return to.
 * Everything is wrapped in try/catch: storage can be blocked or full, and the dialog then simply
 * opens empty.
 */
export interface StoredDraft {
  to: Recipient[];
  cc: string;
  subject: string;
  body: string;
}

const PREFIX = MAIL_DRAFT_PREFIX;

/** The signed-in user the draft belongs to: a draft is never restored for anyone else. */
function owner(): string {
  return encodeURIComponent(sessionStore.getState().userId ?? 'anonymous');
}
/** A draft older than this is dropped on read: the person did not come back from Google. */
export const DRAFT_MAX_AGE_MS = 60 * 60 * 1000;
/** The OAuth return's own query params; they are not part of where the person was. */
const RETURN_PARAMS = ['oauth', 'reason', 'provider', 'connection', 'email'];

/** The prefixes the server accepts as `return_to` (ML1 plan section 3.1); anything else is a `422`. */
const RETURN_TO_PREFIXES = [
  '/settings/connections',
  '/crm/',
  '/campaigns/',
  '/review',
  '/inbox/review',
  '/r/',
  '/welcome',
];
const FALLBACK_RETURN_TO = '/settings/connections';

/**
 * `path` when the server accepts it as a `return_to` (an allowed prefix, one leading slash, no
 * scheme), else Settings > Connections, where the connection can be seen and the page found again.
 * The review queue (`/inbox/review?item=PC-n`, `/r/PC-n`) is on the list (ML1a), so a reconnect from a
 * proposal comes back to that proposal.
 */
export function allowedReturnTo(path: string): string {
  const ok =
    path.startsWith('/') &&
    !path.includes('//') &&
    RETURN_TO_PREFIXES.some((prefix) => path.startsWith(prefix));
  return ok ? withoutReturnParams(path) : FALLBACK_RETURN_TO;
}

/**
 * `path` without the OAuth return's own params, in their order otherwise. A page the sign-in came
 * back to still carries the outcome (`?oauth=failed&reason=…`) until it is read; a second sign-in
 * from there must not send it along, or the next return would carry two outcomes.
 */
export function withoutReturnParams(path: string): string {
  if (!path.startsWith('/') || path.startsWith('//')) return path;
  try {
    const url = new URL(path, 'http://wrapt.invalid');
    if (!RETURN_PARAMS.some((name) => url.searchParams.has(name))) return path;
    for (const name of RETURN_PARAMS) url.searchParams.delete(name);
    return `${url.pathname}${url.search}${url.hash}`;
  } catch {
    return path;
  }
}

/** The path the person is on now, with its search but no OAuth return params (the default `return_to`). */
export function currentReturnPath(): string {
  return withoutReturnParams(`${window.location.pathname}${window.location.search}`);
}

/**
 * The storage key of a return path: its path and search without the OAuth return params, with the
 * params sorted, so the page they come back to finds the draft however the server ordered them.
 */
export function draftKey(returnPath: string): string {
  try {
    const url = new URL(returnPath, 'http://wrapt.invalid');
    const params = [...url.searchParams.entries()]
      .filter(([name]) => !RETURN_PARAMS.includes(name))
      .sort(([a, av], [b, bv]) => (a === b ? av.localeCompare(bv) : a.localeCompare(b)));
    const search = new URLSearchParams(params).toString();
    return `${PREFIX}${owner()}:${url.pathname}${search === '' ? '' : `?${search}`}`;
  } catch {
    return `${PREFIX}${owner()}:${returnPath}`;
  }
}

/** Keeps the draft under the key of `returnPath`; false when storage refused. */
export function saveDraft(returnPath: string, draft: StoredDraft, now = Date.now()): boolean {
  try {
    sessionStorage.setItem(draftKey(returnPath), JSON.stringify({ savedAt: now, draft }));
    return true;
  } catch {
    return false;
  }
}

function isRecipient(value: unknown): value is Recipient {
  if (typeof value !== 'object' || value === null) return false;
  const r = value as Record<string, unknown>;
  return typeof r['name'] === 'string' && typeof r['email'] === 'string';
}

function parse(raw: string, now: number): StoredDraft | undefined {
  const parsed: unknown = JSON.parse(raw);
  if (typeof parsed !== 'object' || parsed === null) return undefined;
  const { savedAt, draft } = parsed as { savedAt?: unknown; draft?: unknown };
  if (typeof savedAt !== 'number' || now - savedAt > DRAFT_MAX_AGE_MS) return undefined;
  if (typeof draft !== 'object' || draft === null) return undefined;
  const d = draft as Record<string, unknown>;
  const to = d['to'];
  if (
    !Array.isArray(to) ||
    !to.every(isRecipient) ||
    typeof d['cc'] !== 'string' ||
    typeof d['subject'] !== 'string' ||
    typeof d['body'] !== 'string'
  )
    return undefined;
  return { to, cc: d['cc'], subject: d['subject'], body: d['body'] };
}

/** Whether a draft is waiting for `returnPath`, without taking it. */
export function hasDraft(returnPath: string): boolean {
  try {
    return sessionStorage.getItem(draftKey(returnPath)) !== null;
  } catch {
    return false;
  }
}

/** Reads the draft of `returnPath` and leaves it in storage (a render may run twice). */
export function peekDraft(returnPath: string, now = Date.now()): StoredDraft | undefined {
  try {
    const raw = sessionStorage.getItem(draftKey(returnPath));
    return raw === null ? undefined : parse(raw, now);
  } catch {
    return undefined;
  }
}

/** Takes the draft of `returnPath` out of storage and returns it: once, then it is gone. */
export function consumeDraft(returnPath: string, now = Date.now()): StoredDraft | undefined {
  const draft = peekDraft(returnPath, now);
  clearDraft(returnPath);
  return draft;
}

/** Forgets the draft of `returnPath` (a send or a discard). */
export function clearDraft(returnPath: string): void {
  try {
    sessionStorage.removeItem(draftKey(returnPath));
  } catch {
    // Nothing to clean when storage is unavailable.
  }
}

/** What a reviewer typed into an email proposal's edit, kept across the Google redirect. */
export interface ReviewEdit {
  /** The proposal version the edit was made on; a changed proposal drops it. */
  version: number;
  mail: { to: string; cc: string; subject: string; text: string };
  note: string;
}

const reviewKey = (proposalKey: string): string => `${PREFIX}${owner()}:review-edit:${proposalKey}`;

/** Keeps the edit of proposal `proposalKey` (owner-bound); false when storage refused. */
export function saveReviewEdit(proposalKey: string, edit: ReviewEdit, now = Date.now()): boolean {
  try {
    sessionStorage.setItem(reviewKey(proposalKey), JSON.stringify({ savedAt: now, edit }));
    return true;
  } catch {
    return false;
  }
}

/** Reads the kept edit of `proposalKey`, leaving it in storage; undefined when none, stale or malformed. */
export function peekReviewEdit(proposalKey: string, now = Date.now()): ReviewEdit | undefined {
  try {
    const raw = sessionStorage.getItem(reviewKey(proposalKey));
    if (raw === null) return undefined;
    const parsed = JSON.parse(raw) as { savedAt?: unknown; edit?: unknown } | null;
    if (typeof parsed?.savedAt !== 'number' || now - parsed.savedAt > DRAFT_MAX_AGE_MS)
      return undefined;
    const e = parsed.edit as Partial<ReviewEdit> | null | undefined;
    const m = e?.mail as Partial<ReviewEdit['mail']> | undefined;
    if (
      typeof e?.version !== 'number' ||
      typeof e.note !== 'string' ||
      typeof m?.to !== 'string' ||
      typeof m.cc !== 'string' ||
      typeof m.subject !== 'string' ||
      typeof m.text !== 'string'
    )
      return undefined;
    return {
      version: e.version,
      note: e.note,
      mail: { to: m.to, cc: m.cc, subject: m.subject, text: m.text },
    };
  } catch {
    return undefined;
  }
}

/** Forgets the kept edit of `proposalKey`. */
export function clearReviewEdit(proposalKey: string): void {
  try {
    sessionStorage.removeItem(reviewKey(proposalKey));
  } catch {
    // Nothing to clean when storage is unavailable.
  }
}
