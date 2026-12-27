/** Consent model of ADR-0068 (D3): collection modes, gates, wire values and the `_hx_consent` codec. */

export type CollectionMode = 'consent_required' | 'exempt_measurement' | 'full';

/** Booleans; `undefined` means not decided. */
export interface Choice {
  analytics?: boolean | undefined;
  ad_storage?: boolean | undefined;
  ad_user_data?: boolean | undefined;
  ad_personalization?: boolean | undefined;
}

export type AnalyticsConsent = 'granted' | 'denied' | 'not_required' | 'exempt' | 'unknown';
export type AdConsent = 'granted' | 'denied' | 'unknown';

export interface WireConsent {
  analytics: AnalyticsConsent;
  ad_storage: AdConsent;
  ad_user_data: AdConsent;
  ad_personalization: AdConsent;
  /** `form`: the grant covers one form submission's identification only (D7b). */
  basis?: 'form';
}

/** May the tracker send analytics messages? */
export function maySend(mode: CollectionMode, choice: Choice): boolean {
  switch (mode) {
    case 'consent_required':
      return choice.analytics === true;
    case 'exempt_measurement':
    case 'full':
      return choice.analytics !== false;
  }
}

/**
 * The issuer rule: may we read or write device storage (cookies other than the mirror,
 * localStorage) or adopt a linked id?
 */
export function mayUseDevice(mode: CollectionMode, choice: Choice): boolean {
  return choice.analytics === true || (mode === 'full' && choice.analytics !== false);
}

/** The same rule over the `_hx_consent` mirror, for site middleware and flags (ADR-0068 rule 3). */
export function mayIssueVisitorId(mode: CollectionMode, mirror: Choice | undefined): boolean {
  return mayUseDevice(mode, mirror ?? {});
}

function ad(v: boolean | undefined, gpc: boolean): AdConsent {
  if (gpc) return 'denied';
  if (v === undefined) return 'unknown';
  return v ? 'granted' : 'denied';
}

export function wireConsent(
  mode: CollectionMode,
  choice: Choice,
  opts: { gpc?: boolean } = {},
): WireConsent {
  const gpc = opts.gpc === true;
  let analytics: AnalyticsConsent;
  if (choice.analytics === true) analytics = 'granted';
  else if (choice.analytics === false) analytics = 'denied';
  else if (mode === 'full') analytics = 'not_required';
  else if (mode === 'exempt_measurement') analytics = 'exempt';
  else analytics = 'unknown';
  return {
    analytics,
    ad_storage: ad(choice.ad_storage, gpc),
    ad_user_data: ad(choice.ad_user_data, gpc),
    ad_personalization: ad(choice.ad_personalization, gpc),
  };
}

const COOKIE_KEYS: [keyof Choice, string][] = [
  ['analytics', 'a'],
  ['ad_storage', 'as'],
  ['ad_user_data', 'aud'],
  ['ad_personalization', 'ap'],
];

export const CONSENT_COOKIE_NAME = '_hx_consent';
/** 13 months in seconds. */
export const CONSENT_COOKIE_MAX_AGE = 13 * 30 * 24 * 60 * 60;

/** `a=1;as=0;aud=0;ap=0;v=<n>`; undecided fields are omitted. */
export function encodeConsentCookie(choice: Choice, version: number): string {
  if (!Number.isInteger(version) || version < 0) {
    throw new Error('consent policy version must be a non-negative integer');
  }
  const parts: string[] = [];
  for (const [key, short] of COOKIE_KEYS) {
    const v = choice[key];
    if (v !== undefined) parts.push(`${short}=${v ? 1 : 0}`);
  }
  parts.push(`v=${version}`);
  return parts.join(';');
}

/** Returns `undefined` ("no decision") for any missing, unknown or malformed value. */
export function decodeConsentCookie(
  raw: string | null | undefined,
): { choice: Choice; version: number } | undefined {
  if (!raw) return undefined;
  let text = raw;
  try {
    text = decodeURIComponent(raw);
  } catch {
    return undefined;
  }
  const choice: Choice = {};
  let version: number | undefined;
  let decided = false;
  for (const part of text.split(';')) {
    const trimmed = part.trim();
    if (trimmed === '') continue;
    const eq = trimmed.indexOf('=');
    if (eq <= 0) return undefined;
    const k = trimmed.slice(0, eq).trim();
    const v = trimmed.slice(eq + 1).trim();
    if (k === 'v') {
      if (!/^\d+$/.test(v)) return undefined;
      version = Number(v);
      continue;
    }
    const entry = COOKIE_KEYS.find(([, short]) => short === k);
    if (!entry) continue; // unknown keys are ignored
    if (v !== '0' && v !== '1') return undefined;
    choice[entry[0]] = v === '1';
    decided = true;
  }
  // Ad-only choices are valid (`full` mode never asks for analytics); analytics stays undecided.
  if (!decided || version === undefined) return undefined;
  return { choice, version };
}
