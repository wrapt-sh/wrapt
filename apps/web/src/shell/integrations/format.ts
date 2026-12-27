/** Display helpers for the Integrations screens (plan D3, D6). */
import { formatDateTime } from '../settings/format';

/** The mockup's status pill classes: `Pill` variants, plus `reauth` and `err` (coloured text). */
export type Tone = 'neutral' | 'run' | 'idle' | 'done' | 'draft' | 'reauth' | 'err';
/** The dot of a stream's state. */
export type StreamTone = 'ok' | 'warn' | 'rec' | 'neutral';

export interface Badge<T extends string = Tone> {
  tone: T;
  label: string;
}

const STATUS: Record<string, Badge> = {
  active: { tone: 'run', label: 'Active' },
  needs_reauth: { tone: 'reauth', label: 'Needs reconnect' },
  paused: { tone: 'idle', label: 'Paused' },
  revoked: { tone: 'done', label: 'Revoked' },
  error: { tone: 'err', label: 'Error' },
  expired: { tone: 'done', label: 'Expired' },
};

export function statusPill(
  entry: { configured: boolean },
  connection?: { status: string } | null,
): Badge {
  if (!entry.configured) return { tone: 'draft', label: 'Not configured' };
  if (!connection) return { tone: 'draft', label: 'Not connected' };
  return STATUS[connection.status] ?? { tone: 'neutral', label: connection.status };
}

/**
 * Why Connect is greyed out on a provider this server cannot use yet. The catalog says only that
 * the server does not hold what the provider needs (the app's key and id, or the keys that protect
 * saved connections), so the sentence says that and who fixes it.
 */
export function notConfiguredText(providerName: string): string {
  return `Connect is off because this server is not set up for ${providerName} yet: it lacks the app details or the encryption key ${providerName} needs. An administrator adds them in the server's configuration and restarts Wrapt.`;
}

const STREAM_STATE: Record<string, Badge<StreamTone>> = {
  idle: { tone: 'ok', label: 'Idle' },
  running: { tone: 'ok', label: 'Syncing' },
  paused: { tone: 'warn', label: 'Paused' },
  error: { tone: 'rec', label: 'Error' },
};

export function streamState(status: string): Badge<StreamTone> {
  return STREAM_STATE[status] ?? { tone: 'neutral', label: status };
}

const STREAMS: Record<string, string> = {
  github_pull_request: 'Pull requests',
  github_branch: 'Branches',
  github_check_suite: 'Check suites',
  granola_note: 'Notes',
  granola_note_changes: 'Note changes',
  google_calendar_event: 'Calendar events',
};

export function streamLabel(id: string): string {
  return STREAMS[id] ?? id;
}

const GOOGLE_PREFIX = 'https://www.googleapis.com/auth/';
const SCOPE_ALIASES: Record<string, string> = {
  'userinfo.email': 'email',
  'userinfo.profile': 'profile',
};

export function displayScopes(scopes: readonly string[]): string[] {
  const out: string[] = [];
  for (const scope of scopes) {
    const short = scope.startsWith(GOOGLE_PREFIX) ? scope.slice(GOOGLE_PREFIX.length) : scope;
    const shown = SCOPE_ALIASES[short] ?? short;
    if (!out.includes(shown)) out.push(shown);
  }
  return out;
}

export function scopesLabel(entry: { auth_mode: string }): string {
  return entry.auth_mode === 'app_installation' ? 'Permissions' : 'Scopes';
}

/** A short message for a problem `reason`; `fallback` (the problem's detail) for an unknown one. */
export function reasonMessage(
  reason: string | null | undefined,
  providerName: string,
  fallback: string,
): string {
  switch (reason) {
    case 'provider_rejected':
      return `${providerName} rejected the credentials.`;
    case 'provider_unavailable':
      return `${providerName} is unavailable. Try again later.`;
    case 'invalid_config':
      return 'Check the settings.';
    case 'missing_secret':
      return 'A required secret is missing.';
    case 'integrations_key_missing':
      return 'The server has no integrations key.';
    case 'provider_not_configured':
      return `${providerName} is not configured on the server.`;
    case 'unsupported_scope':
      return `${providerName} cannot be connected at that level.`;
    case 'unknown_provider':
      return 'That provider is unknown.';
    case 'oauth_required':
      return `${providerName} connects through sign-in.`;
    case 'not_found':
      return 'The connection no longer exists.';
    case 'state_invalid':
      return 'The sign-in could not be verified. Try again.';
    case 'state_expired':
      return 'The sign-in took too long. Try again.';
    case 'wrong_user':
      return 'The sign-in belongs to a different user.';
    case 'access_denied':
      return 'Access was not granted.';
    case 'oauth_failed':
      return `${providerName} sign-in failed. Try again.`;
    case 'scope_missing':
      return 'A required permission was not granted.';
    case 'account_mismatch':
      return "That is a different account than this connection's.";
    case 'connection_revoked':
      return 'The connection was disconnected.';
    default:
      return fallback;
  }
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

/** `Just now`, `5 min ago`, `3 h ago`, then a short date and time; `Never` when missing. */
export function relativeTime(iso: string | null | undefined, now: Date): string {
  if (!iso) return 'Never';
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return 'Never';
  const age = now.getTime() - at.getTime();
  if (age < MINUTE) return 'Just now';
  if (age < HOUR) return `${String(Math.floor(age / MINUTE))} min ago`;
  if (age < 6 * HOUR) return `${String(Math.floor(age / HOUR))} h ago`;
  return formatDateTime(iso);
}

/** What fills a provider tile: the product glyph, an image, or short text. */
export type ProviderGlyph =
  { kind: 'app' } | { kind: 'image'; src: string } | { kind: 'text'; text: string };

/**
 * The tile content of a catalog entry: its `logo` (`app`, or an `https:` or `data:image/` URL;
 * anything else is ignored), else its `mark`, else the first two letters of the name.
 */
export function providerMark(entry: {
  name: string;
  mark?: string | null | undefined;
  logo?: string | null | undefined;
}): ProviderGlyph {
  const logo = entry.logo?.trim();
  if (logo === 'app') return { kind: 'app' };
  if (logo && (logo.startsWith('https:') || logo.startsWith('data:image/')))
    return { kind: 'image', src: logo };
  const mark = entry.mark?.trim();
  return { kind: 'text', text: mark ? mark : entry.name.trim().slice(0, 2) };
}
