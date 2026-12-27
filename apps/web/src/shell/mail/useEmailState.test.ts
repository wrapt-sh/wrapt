import { describe, expect, it } from 'vitest';
import { GMAIL_SEND_SCOPE } from '@wrapt/api-client/platform';
import { deriveEmailState } from './useEmailState';
import type { Connection } from '@/shell/integrations/api';

const ME = '0192f3a0-0000-7000-8000-000000000001';
const OTHER = '0192f3a0-0000-7000-8000-000000000002';

let n = 0;
function google(over: Partial<Connection> = {}): Connection {
  n += 1;
  return {
    id: `0192f3a0-0000-7000-8000-0000000c${String(n).padStart(4, '0')}`,
    provider: 'google',
    provider_name: 'Google Calendar',
    scope_kind: 'user',
    display_name: 'me@wrapt.example',
    external_account_id: 'me@wrapt.example',
    config: {},
    configured_by_environment: false,
    granted_scopes: ['openid', 'https://www.googleapis.com/auth/calendar.events.readonly'],
    status: 'active',
    status_detail: null,
    last_error: null,
    owner: { id: ME, name: 'Maya Lind' },
    streams: [],
    webhook_path: null,
    created_at: '2026-11-01T00:00:00Z',
    updated_at: '2026-11-01T00:00:00Z',
    ...over,
  };
}
const withSend = (over: Partial<Connection> = {}) =>
  google({
    granted_scopes: [
      'openid',
      'https://www.googleapis.com/auth/calendar.events.readonly',
      GMAIL_SEND_SCOPE,
    ],
    ...over,
  });

describe('deriveEmailState', () => {
  it('is enabled when the active Google connection holds gmail.send', () => {
    expect(deriveEmailState([withSend()], ME)).toBe('enabled');
  });

  it('is off when Google is connected without gmail.send', () => {
    expect(deriveEmailState([google()], ME)).toBe('off');
  });

  it('is reauth when the connection needs reauth, whatever its scopes', () => {
    expect(deriveEmailState([withSend({ status: 'needs_reauth' })], ME)).toBe('reauth');
    expect(deriveEmailState([google({ status: 'needs_reauth' })], ME)).toBe('reauth');
  });

  it('reads the server email.state first: it wins over the scopes and the status', () => {
    expect(deriveEmailState([google({ email: { state: 'enabled' } })], ME)).toBe('enabled');
    expect(deriveEmailState([withSend({ email: { state: 'not_enabled' } })], ME)).toBe('off');
    expect(
      deriveEmailState(
        [withSend({ status: 'needs_reauth', email: { state: 'reconnect_needed' } })],
        ME,
      ),
    ).toBe('reauth');
  });

  it('is none without a Google connection, or while the connections are not loaded', () => {
    expect(deriveEmailState([], ME)).toBe('none');
    expect(deriveEmailState(undefined, ME)).toBe('none');
  });

  it('ignores org connections, other providers, other people (an admin is sent everyone’s) and revoked ones', () => {
    expect(deriveEmailState([withSend({ owner: { id: OTHER, name: 'Tom Becker' } })], ME)).toBe(
      'none',
    );
    expect(deriveEmailState([withSend({ scope_kind: 'org', owner: null })], ME)).toBe('none');
    expect(deriveEmailState([withSend({ provider: 'github_user' })], ME)).toBe('none');
    expect(deriveEmailState([withSend({ status: 'revoked' })], ME)).toBe('none');
  });

  it('prefers the active connection over one that needs reauth', () => {
    expect(deriveEmailState([google({ status: 'needs_reauth' }), withSend()], ME)).toBe('enabled');
  });

  it('matches the scope exactly, not as a substring of another scope', () => {
    const lookalike = google({ granted_scopes: [`${GMAIL_SEND_SCOPE}.metadata`] });
    expect(deriveEmailState([lookalike], ME)).toBe('off');
  });
});
