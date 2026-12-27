import { readFileSync } from 'node:fs';
import { describe, expect, expectTypeOf, it } from 'vitest';
import type { components, paths } from '../generated/schema.ts';
import { AUTH_ROUTES } from './auth-routes.ts';
import { PROVISIONAL_PATHS, withPlatformPaths, type PlatformPaths } from './paths.ts';
import { createApiClient } from '../client/index.ts';
import type {
  AdminUser,
  AdminUserPatch,
  Bootstrap,
  CreatedPat,
  Me,
  PatCreate,
  PatSummary,
  Preferences,
  PreferencesPatchBody,
  Role,
  SessionSummary,
} from './types.ts';
import type { InviteList, OnboardingState, OnboardingView } from './onboarding.ts';
import type { UserSummary, UserSummaryPage, UserSummaryList } from './index.ts';

type Schemas = components['schemas'];

describe('PROVISIONAL_PATHS', () => {
  it('is empty: the generated document has the mail paths of ADR-0110 (ML1b)', () => {
    expect([...PROVISIONAL_PATHS]).toEqual([]);
    expectTypeOf<paths['/api/v1/outreach/messages']>().toHaveProperty('post');
    expectTypeOf<paths['/api/v1/outreach/messages']>().toHaveProperty('get');
  });

  it('equals the keys of PlatformPaths (type level)', () => {
    expectTypeOf<(typeof PROVISIONAL_PATHS)[number]>().toEqualTypeOf<keyof PlatformPaths>();
  });

  it('has the preferences endpoint in the generated paths', () => {
    expectTypeOf<paths['/api/v1/me/preferences']>().toHaveProperty('get');
    expectTypeOf<paths['/api/v1/me/preferences']>().toHaveProperty('patch');
  });

  it('has no path that the generated paths already contain', () => {
    const generated = readFileSync(new URL('../generated/schema.ts', import.meta.url), 'utf8');
    for (const p of PROVISIONAL_PATHS as readonly string[])
      expect(generated).not.toContain(`'${p}'`);
  });

  it('keeps the Notes routes in the generated paths (WK2b H1)', () => {
    expectTypeOf<paths['/api/v1/notes/{key}']>().toHaveProperty('patch');
  });
});

describe('platform DTOs', () => {
  it('are the generated schema types under UI2 names', () => {
    expectTypeOf<Bootstrap>().toEqualTypeOf<Schemas['Bootstrap']>();
    expectTypeOf<Preferences>().toEqualTypeOf<Schemas['Preferences']>();
    expectTypeOf<Me>().toEqualTypeOf<Schemas['Me']>();
    expectTypeOf<SessionSummary>().toEqualTypeOf<Schemas['SessionSummary']>();
    expectTypeOf<PatSummary>().toEqualTypeOf<Schemas['PatSummary']>();
    expectTypeOf<PatCreate>().toEqualTypeOf<Schemas['PatCreate']>();
    expectTypeOf<CreatedPat>().toEqualTypeOf<Schemas['CreatedPat']>();
    expectTypeOf<AdminUser>().toEqualTypeOf<Schemas['AdminUser']>();
    expectTypeOf<AdminUserPatch>().toEqualTypeOf<Schemas['AdminUserPatch']>();
    expectTypeOf<UserSummary>().toEqualTypeOf<Schemas['UserSummary']>();
    expectTypeOf<UserSummaryPage>().toEqualTypeOf<Schemas['UserSummaryPage']>();
    expectTypeOf<UserSummaryList>().toEqualTypeOf<Schemas['UserSummaryList']>();
  });

  it('match the server responses of the generated paths', () => {
    type Ok<T> = T extends { responses: { 200: { content: { 'application/json': infer B } } } }
      ? B
      : never;
    expectTypeOf<Ok<paths['/api/v1/bootstrap']['get']>>().toEqualTypeOf<Schemas['Bootstrap']>();
    expectTypeOf<Ok<paths['/api/v1/me']['get']>>().toEqualTypeOf<Me>();
    expectTypeOf<Ok<paths['/api/v1/me/sessions']['get']>>().toEqualTypeOf<{
      items: SessionSummary[];
    }>();
    expectTypeOf<Ok<paths['/api/v1/me/tokens']['get']>>().toEqualTypeOf<{ items: PatSummary[] }>();
    expectTypeOf<Ok<paths['/api/v1/admin/users/{id}']['patch']>>().toEqualTypeOf<AdminUser>();
    expectTypeOf<Ok<paths['/api/v1/users']['get']>>().toEqualTypeOf<UserSummaryPage>();
    expectTypeOf<Ok<paths['/api/v1/users/{id}']['get']>>().toEqualTypeOf<UserSummary>();
    expectTypeOf<Ok<paths['/api/v1/users:batchGet']['get']>>().toEqualTypeOf<UserSummaryList>();
  });

  it('keep the fields ADR-0004 and the SPA rely on', () => {
    expectTypeOf<Bootstrap>().toHaveProperty('csrf_token').toEqualTypeOf<string>();
    expectTypeOf<Bootstrap['environment']['data_mode']>().toEqualTypeOf<'real' | 'sample'>();
    expectTypeOf<AdminUser['status']>().toEqualTypeOf<'active' | 'suspended' | 'deactivated'>();
    expectTypeOf<Role>().toEqualTypeOf<'admin' | 'member' | 'guest'>();
    expectTypeOf<keyof UserSummary>().toEqualTypeOf<
      'id' | 'handle' | 'display_name' | 'avatar_url' | 'active'
    >();
    expectTypeOf<UserSummary['avatar_url']>().toEqualTypeOf<string | null>();
    expectTypeOf<UserSummaryPage['next_cursor']>().toEqualTypeOf<string | null>();
  });

  it('carry the shell module preferences in the generated bootstrap (SV8a, D13)', () => {
    expectTypeOf<Bootstrap['preferences']>().toEqualTypeOf<Preferences>();
    expectTypeOf<Preferences['theme']>().toEqualTypeOf<'system' | 'light' | 'dark'>();
  });
});

describe('PreferencesPatchBody', () => {
  it('takes a notifications map of channel booleans (class or type id -> channel -> on)', () => {
    const patch = {
      notifications: { mention: { email_immediate: false }, 'comments.reply': { push: true } },
    } satisfies PreferencesPatchBody;
    expectTypeOf(patch).toExtend<PreferencesPatchBody>();
    expectTypeOf<NonNullable<PreferencesPatchBody['notifications']>>().toEqualTypeOf<
      Record<string, Record<string, boolean | null>>
    >();
    expectTypeOf<Preferences['notifications']>().toEqualTypeOf<
      Record<string, Record<string, boolean>>
    >();
  });
});

describe('PreferencesPatchBody notification reset', () => {
  it('takes null for a channel to remove the choice (RFC 7396)', () => {
    const reset = {
      notifications: { mention: { email_immediate: null, push: true } },
    } satisfies PreferencesPatchBody;
    expectTypeOf(reset).toExtend<PreferencesPatchBody>();
  });
});

describe('withPlatformPaths', () => {
  it('types the generated paths on the same client, preferences included', async () => {
    const seen: Request[] = [];
    const fetch = ((input: Request) => {
      seen.push(input);
      return Promise.resolve(
        new Response(JSON.stringify({ theme: 'dark' }), {
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    }) as unknown as typeof globalThis.fetch;
    const client = withPlatformPaths(createApiClient({ baseUrl: 'https://api.example', fetch }));
    const { data } = await client.PATCH('/api/v1/me/preferences', { body: { theme: 'dark' } });
    expect(data?.theme).toBe('dark');
    expect(seen[0]?.url).toBe('https://api.example/api/v1/me/preferences');
  });
});

describe('AUTH_ROUTES', () => {
  it('equals the /auth routes the Rust router registers', () => {
    const source = readFileSync(
      new URL('../../../../crates/platform/identity/src/web/mod.rs', import.meta.url),
      'utf8',
    );
    const registered = [...source.matchAll(/\.route\(\s*"(\/auth\/[^"]*)"/g)].map((m) => m[1]);
    expect([...registered].sort()).toEqual([...AUTH_ROUTES].sort());
  });
});

describe('onboarding DTOs (OB1, ADR-0109)', () => {
  it('are the generated schema types, and Bootstrap, Me and AdminUser carry the block', () => {
    expectTypeOf<OnboardingView>().toEqualTypeOf<Schemas['OnboardingView']>();
    expectTypeOf<InviteList>().toEqualTypeOf<Schemas['InvitePage']>();
    expectTypeOf<OnboardingState>().toEqualTypeOf<'pending' | 'done' | 'not_required'>();
    expectTypeOf<Bootstrap['onboarding']['state']>().toEqualTypeOf<OnboardingState>();
    expectTypeOf<Me['onboarding']['state']>().toEqualTypeOf<OnboardingState>();
    expectTypeOf<AdminUser['onboarding']['needs_attention']>().toEqualTypeOf<boolean>();
  });
});
