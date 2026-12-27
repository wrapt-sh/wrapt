import type { MoveChoiceKind } from './api';

/** What the first-state flow gets from the page: the busy flag and the two write outcomes. */
export interface FlowContext {
  busy: boolean;
  /** Where the DigitalOcean sign-in comes back to: Settings' page. */
  returnTo: string;
  /** A write went through: forget the last error and the step-up prompt. */
  ok: () => void;
  /** `onError` of a write: the step-up prompt, or one sentence naming what failed. */
  fail: (what: string, closeDialog?: boolean) => (error: unknown) => void;
}

/** The steps of the first state, before a server is connected. */
export type FlowStep =
  { kind: 'where' } | { kind: 'paste' } | { kind: 'form'; choice: MoveChoiceKind };

const STORE_KEY = 'wrapt.move.server';

/** The server the page was waiting for, so its progress comes back when the person returns. */
export function rememberedServer(): string | null {
  try {
    return globalThis.localStorage.getItem(STORE_KEY);
  } catch {
    return null;
  }
}

export function rememberServer(id: string | null): void {
  try {
    if (id === null) globalThis.localStorage.removeItem(STORE_KEY);
    else globalThis.localStorage.setItem(STORE_KEY, id);
  } catch {
    // Without storage the progress is simply not restored.
  }
}

/** The DigitalOcean sign-in coming back to this page: the account it made, or that it failed. */
export interface DigitalOceanReturn {
  failed: boolean;
  connection?: string | undefined;
}

const RETURN_PARAMS = ['oauth', 'provider', 'connection', 'reason', 'email'];

/** What the integrations callback left in the address, when it is the DigitalOcean return. */
export function readDigitalOceanReturn(search: string): DigitalOceanReturn | null {
  const params = new URLSearchParams(search);
  if (params.get('provider') !== 'digitalocean') return null;
  const oauth = params.get('oauth');
  if (oauth === 'connected')
    return { failed: false, connection: params.get('connection') ?? undefined };
  if (oauth === 'failed') return { failed: true };
  return null;
}

/** Takes the sign-in return parameters out of the address, without a reload. */
export function clearReturnParams(): void {
  const params = new URLSearchParams(window.location.search);
  if (!RETURN_PARAMS.some((key) => params.has(key))) return;
  for (const key of RETURN_PARAMS) params.delete(key);
  const query = params.toString();
  const state: unknown = window.history.state;
  window.history.replaceState(
    state,
    '',
    `${window.location.pathname}${query === '' ? '' : `?${query}`}${window.location.hash}`,
  );
}

/** What a paired machine's "Check it" holds, kept while the person signs in again (OV4g2). */
export interface PairedDraft {
  pairing: string;
  /** "This is the machine I mean" was ticked. */
  ticked: boolean;
  kind: 'domain' | 'home_network';
  domain: string;
  /** The name on the home network, typed when Wrapt does not know the machine's address. */
  home: string;
  /** The second name for files, typed when the home-network host is an address. */
  filesHost: string;
  /** Show the "Sign in again to continue" prompt when the page comes back. */
  stepUp: boolean;
}

const DRAFT_KEY = 'wrapt.move.paired-draft';

/** What may be in storage: a draft saved before the files name existed lacks it. */
type SavedDraft = Omit<PairedDraft, 'filesHost'> & { filesHost?: string | undefined };

function isDraft(value: unknown): value is SavedDraft {
  if (typeof value !== 'object' || value === null) return false;
  const d = value as Record<string, unknown>;
  return (
    typeof d.pairing === 'string' &&
    typeof d.ticked === 'boolean' &&
    (d.kind === 'domain' || d.kind === 'home_network') &&
    typeof d.domain === 'string' &&
    typeof d.home === 'string' &&
    (d.filesHost === undefined || typeof d.filesHost === 'string') &&
    typeof d.stepUp === 'boolean'
  );
}

/** The draft the person left to sign in again, or null; it stays until `clearPairedDraft`. */
export function peekPairedDraft(): PairedDraft | null {
  try {
    const raw = globalThis.sessionStorage.getItem(DRAFT_KEY);
    if (raw === null) return null;
    const value: unknown = JSON.parse(raw);
    // A draft saved before the files name existed reads it as empty.
    return isDraft(value) ? { ...value, filesHost: value.filesHost ?? '' } : null;
  } catch {
    return null;
  }
}

export function savePairedDraft(draft: PairedDraft): void {
  try {
    globalThis.sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
  } catch {
    // Without storage the form simply opens empty after the sign-in.
  }
}

export function clearPairedDraft(): void {
  try {
    globalThis.sessionStorage.removeItem(DRAFT_KEY);
  } catch {
    // Nothing was kept.
  }
}
