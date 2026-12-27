import { describe, expect, it } from 'vitest';
import {
  displayScopes,
  providerMark,
  reasonMessage,
  relativeTime,
  scopesLabel,
  statusPill,
  streamLabel,
  streamState,
} from './format';

describe('statusPill', () => {
  it('reports unconfigured and unconnected providers', () => {
    expect(statusPill({ configured: false })).toMatchObject({ label: 'Not configured' });
    expect(statusPill({ configured: true })).toMatchObject({ label: 'Not connected' });
    expect(statusPill({ configured: false }, { status: 'active' })).toMatchObject({
      label: 'Not configured',
    });
  });

  it.each([
    ['active', 'Active'],
    ['needs_reauth', 'Needs reconnect'],
    ['paused', 'Paused'],
    ['revoked', 'Revoked'],
    ['error', 'Error'],
    ['expired', 'Expired'],
  ] as const)('labels %s', (status, label) => {
    expect(statusPill({ configured: true }, { status }).label).toBe(label);
  });

  it('uses the mockup tones', () => {
    expect(statusPill({ configured: true }, { status: 'active' }).tone).toBe('run');
    expect(statusPill({ configured: true }, { status: 'needs_reauth' }).tone).toBe('reauth');
    expect(statusPill({ configured: true }, { status: 'error' }).tone).toBe('err');
    expect(statusPill({ configured: true }).tone).toBe('draft');
  });
});

describe('streams', () => {
  it('maps stream state', () => {
    expect(streamState('idle').label).toBe('Idle');
    expect(streamState('running').label).toBe('Syncing');
    expect(streamState('paused').label).toBe('Paused');
    expect(streamState('error')).toMatchObject({ label: 'Error', tone: 'rec' });
    expect(streamState('paused').tone).toBe('warn');
    expect(streamState('idle').tone).toBe('ok');
    expect(streamState('weird').label).toBe('weird');
  });

  it('labels streams and falls back to the id', () => {
    expect(streamLabel('github_pull_request')).toBe('Pull requests');
    expect(streamLabel('github_branch')).toBe('Branches');
    expect(streamLabel('github_check_suite')).toBe('Check suites');
    expect(streamLabel('granola_note')).toBe('Notes');
    expect(streamLabel('granola_note_changes')).toBe('Note changes');
    expect(streamLabel('google_calendar_event')).toBe('Calendar events');
    expect(streamLabel('other_stream')).toBe('other_stream');
  });
});

describe('scopes', () => {
  it('shortens Google scopes, keeps order and de-duplicates', () => {
    expect(
      displayScopes([
        'openid',
        'https://www.googleapis.com/auth/userinfo.email',
        'https://www.googleapis.com/auth/userinfo.profile',
        'https://www.googleapis.com/auth/calendar.events.readonly',
        'email',
        'openid',
      ]),
    ).toEqual(['openid', 'email', 'profile', 'calendar.events.readonly']);
  });

  it('labels the row', () => {
    expect(scopesLabel({ auth_mode: 'app_installation' })).toBe('Permissions');
    expect(scopesLabel({ auth_mode: 'oauth2' })).toBe('Scopes');
  });
});

describe('reasonMessage', () => {
  it('names the provider', () => {
    expect(reasonMessage('provider_rejected', 'Granola', 'x')).toBe(
      'Granola rejected the credentials.',
    );
    expect(reasonMessage('provider_unavailable', 'Granola', 'x')).toBe(
      'Granola is unavailable. Try again later.',
    );
    expect(reasonMessage('provider_not_configured', 'GitHub', 'x')).toBe(
      'GitHub is not configured on the server.',
    );
  });

  it('has a message for every known reason', () => {
    for (const r of [
      'invalid_config',
      'missing_secret',
      'integrations_key_missing',
      'unsupported_scope',
      'unknown_provider',
      'oauth_required',
      'not_found',
      'state_invalid',
      'state_expired',
      'wrong_user',
      'access_denied',
      'oauth_failed',
      'scope_missing',
      'account_mismatch',
      'connection_revoked',
    ]) {
      expect(reasonMessage(r, 'P', 'fallback')).not.toBe('fallback');
    }
    expect(reasonMessage('state_expired', 'P', 'f')).toBe('The sign-in took too long. Try again.');
    expect(reasonMessage('access_denied', 'P', 'f')).toBe('Access was not granted.');
  });

  it('falls back for unknown or missing reasons', () => {
    expect(reasonMessage('nope', 'P', 'Detail')).toBe('Detail');
    expect(reasonMessage(undefined, 'P', 'Detail')).toBe('Detail');
  });
});

describe('relativeTime', () => {
  const now = new Date('2026-10-27T12:00:00Z');
  it('is relative inside six hours', () => {
    expect(relativeTime('2026-10-27T11:59:30Z', now)).toBe('Just now');
    expect(relativeTime('2026-10-27T11:55:00Z', now)).toBe('5 min ago');
    expect(relativeTime('2026-10-27T09:00:00Z', now)).toBe('3 h ago');
  });
  it('is a date after six hours and Never when missing', () => {
    expect(relativeTime('2026-10-20T12:00:00Z', now)).toMatch(/2026/);
    expect(relativeTime(null, now)).toBe('Never');
  });
});

describe('providerMark', () => {
  it('uses the entry mark, else the first two letters of the name', () => {
    expect(providerMark({ name: 'GitHub', mark: 'GH' })).toEqual({ kind: 'text', text: 'GH' });
    expect(providerMark({ name: 'Google Calendar', mark: 'G' })).toEqual({
      kind: 'text',
      text: 'G',
    });
    expect(providerMark({ name: 'Acme', mark: null })).toEqual({ kind: 'text', text: 'Ac' });
    expect(providerMark({ name: ' Acme' })).toEqual({ kind: 'text', text: 'Ac' });
  });

  it('draws the product glyph for the logo `app` and an image for a safe URL', () => {
    expect(providerMark({ name: 'Product', logo: 'app', mark: 'Pr' })).toEqual({ kind: 'app' });
    expect(providerMark({ name: 'Acme', logo: 'https://acme.example/logo.png' })).toEqual({
      kind: 'image',
      src: 'https://acme.example/logo.png',
    });
    expect(providerMark({ name: 'Acme', logo: 'data:image/png;base64,AAAA' })).toEqual({
      kind: 'image',
      src: 'data:image/png;base64,AAAA',
    });
  });

  it('ignores any other logo', () => {
    expect(providerMark({ name: 'Acme', logo: 'javascript:alert(1)' })).toEqual({
      kind: 'text',
      text: 'Ac',
    });
    const plain = { name: 'Acme', logo: 'http://acme.example/logo.png', mark: 'AC' };
    expect(providerMark(plain)).toEqual({ kind: 'text', text: 'AC' });
  });
});
