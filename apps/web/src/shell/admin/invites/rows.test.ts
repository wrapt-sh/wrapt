import type { AdminUser, InviteView } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { buildRows, hoursLeft, onboardingKind, parseEmails } from './rows';

const NOW = Date.parse('2026-11-02T12:00:00Z');

function user(id: string, more: Partial<AdminUser> = {}): AdminUser {
  return {
    id,
    email: `${id}@wrapt.example`,
    handle: `@${id}`,
    display_name: id,
    avatar_url: null,
    role: 'member',
    status: 'active',
    last_login_at: null,
    invited_by: null,
    onboarding: {
      state: 'done',
      onboarded_at: null,
      steps_done: null,
      steps_total: null,
      needs_attention: false,
    },
    ...more,
  };
}

function invite(id: string, state: InviteView['state'], expiresAt: string): InviteView {
  return {
    id,
    email: `${id}@wrapt.example`,
    role: 'member',
    state,
    revoke_reason: null,
    created_at: '2026-11-02T07:00:00Z',
    expires_at: expiresAt,
    redeemed_at: null,
    revoked_at: null,
    invited_by: { id: 'u1', name: 'Maya Lind' },
    redeemed_user: null,
    delivery: 'link',
  };
}

describe('parseEmails', () => {
  it('splits on commas, spaces, semicolons and new lines, lower-cases and de-duplicates', () => {
    expect(parseEmails('A@x.example, b@x.example;a@x.example\n\nC@x.example  d@x.example')).toEqual(
      ['a@x.example', 'b@x.example', 'c@x.example', 'd@x.example'],
    );
  });
  it('gives nothing for blank text', () => {
    expect(parseEmails(' ,\n; ')).toEqual([]);
  });
});

describe('hoursLeft', () => {
  it('rounds up and never shows less than one hour', () => {
    expect(hoursLeft('2026-11-03T06:30:00Z', NOW)).toBe(19);
    expect(hoursLeft('2026-11-02T12:10:00Z', NOW)).toBe(1);
  });
});

describe('buildRows', () => {
  it('lists the users, then the pending and expired invites, and drops closed invites', () => {
    const rows = buildRows(
      [user('a'), user('b')],
      [
        invite('p', 'pending', '2026-11-03T06:00:00Z'),
        invite('x', 'expired', '2026-11-01T06:00:00Z'),
        invite('r', 'redeemed', '2026-11-03T06:00:00Z'),
        invite('v', 'revoked', '2026-11-03T06:00:00Z'),
      ],
    );
    expect(rows.map((r) => `${r.kind}:${r.key}`)).toEqual([
      'user:u-a',
      'user:u-b',
      'invite:i-p',
      'invite:i-x',
    ]);
  });
});

describe('onboardingKind', () => {
  it('maps a person and an invite to the cell the mockup shows', () => {
    const row = (u: AdminUser) => {
      const [first] = buildRows([u], []);
      if (!first) throw new Error('no row');
      return first;
    };
    expect(onboardingKind(row(user('a')))).toBe('done');
    expect(
      onboardingKind(
        row(
          user('a', {
            onboarding: {
              state: 'done',
              onboarded_at: null,
              steps_done: null,
              steps_total: null,
              needs_attention: true,
            },
          }),
        ),
      ),
    ).toBe('attention');
    expect(
      onboardingKind(
        row(
          user('a', {
            onboarding: {
              state: 'pending',
              onboarded_at: null,
              steps_done: 0,
              steps_total: 2,
              needs_attention: false,
            },
          }),
        ),
      ),
    ).toBe('gated');
    expect(
      onboardingKind(
        row(
          user('a', {
            onboarding: {
              state: 'not_required',
              onboarded_at: null,
              steps_done: null,
              steps_total: null,
              needs_attention: false,
            },
          }),
        ),
      ),
    ).toBe('not_required');
    const invites = buildRows(
      [],
      [
        invite('p', 'pending', '2026-11-03T06:00:00Z'),
        invite('x', 'expired', '2026-11-01T06:00:00Z'),
      ],
    );
    expect(invites.map(onboardingKind)).toEqual(['invited', 'expired']);
  });
});
