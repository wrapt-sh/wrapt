import { describe, expect, it } from 'vitest';
import {
  resetMockIntegrations,
  setMockCatalogConfigured,
  setMockConnectionStatus,
} from './integrations';
import { mockServer, request, tom } from './test-helpers';
import { endMockSession, startMockSession } from './state';

mockServer(() => {
  resetMockIntegrations();
});

interface Conn {
  id: string;
  provider: string;
  status: string;
  status_detail: string | null;
  config: Record<string, unknown>;
  configured_by_environment: boolean;
  owner: { id: string; name: string } | null;
  streams: { stream: string; status: string }[];
  external_account_id: string;
  display_name: string;
  granted_scopes: string[];
}
const GITHUB = '0192f3a0-0000-7000-8000-0000000c0001';
const GRANOLA = '0192f3a0-0000-7000-8000-0000000c0002';
const list = async () => (await (await request('integrations/connections')).json()) as Conn[];
const post = (path: string, body: unknown) => request(path, 'POST', body);
const problemOf = async (res: Response) =>
  (await res.json()) as { code: string; reason?: string; status: number };

describe('mock integrations (plan D9)', () => {
  it('serves the five providers with the real schemas', async () => {
    const catalog = (await (await request('integrations/catalog')).json()) as {
      id: string;
      name: string;
      auth_mode: string;
      mark?: string;
      logo?: string;
      configured: boolean;
      scope_kinds: string[];
      secret_names: string[];
      required_secrets: string[];
      streams: string[];
      config_schema: { required?: string[] };
    }[];
    expect(catalog.map((c) => [c.id, c.name, c.auth_mode])).toEqual([
      ['github', 'GitHub', 'app_installation'],
      ['granola', 'Granola', 'api_key'],
      ['acme', 'Acme', 'service_token'],
      ['google', 'Google Calendar', 'oauth2'],
      ['github_user', 'GitHub account', 'oauth2'],
    ]);
    const marks = Object.fromEntries(catalog.map((c) => [c.id, [c.mark, c.logo]]));
    expect(marks).toEqual({
      github: ['GH', undefined],
      granola: ['Gr', undefined],
      acme: ['Ac', undefined],
      google: ['G', undefined],
      github_user: ['GH', undefined],
    });
    expect(catalog.find((c) => c.id === 'acme')).toMatchObject({
      scope_kinds: ['org', 'user'],
      required_secrets: ['token'],
      config_schema: { required: ['base_url'], 'x-required-for': { product_id: ['org'] } },
    });
    expect(catalog.find((c) => c.id === 'granola')).toMatchObject({
      required_secrets: ['api_key'],
      streams: ['granola_note', 'granola_note_changes'],
      config_schema: { required: ['folder_id'] },
    });
    expect(catalog.find((c) => c.id === 'google')).toMatchObject({
      scope_kinds: ['user'],
      config_schema: { type: 'object', additionalProperties: false },
      streams: ['google_calendar_event'],
      secret_names: [],
      required_secrets: [],
      max_body_bytes: 1_048_576,
    });
  });

  it('lists GitHub, Granola and two own GitHub logins', async () => {
    const rows = await list();
    expect(rows.map((c) => [c.provider, c.status, c.configured_by_environment, c.owner])).toEqual([
      ['github', 'active', true, null],
      ['granola', 'needs_reauth', false, null],
      ['github_user', 'active', false, { id: expect.any(String) as string, name: 'Ines Moreau' }],
      ['github_user', 'active', false, { id: expect.any(String) as string, name: 'Omar Haddad' }],
    ]);
    expect(rows[1]).toMatchObject({
      status_detail: 'the provider rejected the credentials',
      config: { folder_id: 'fol_8Kd2mQ4xZ7pL1v', backfill_days: 120, reconcile_lookback_days: 45 },
    });
  });

  it('validates connect: invalid_config and missing_secret carry a reason', async () => {
    const noFolder = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'org',
      config: { base_url: 'https://acme.example' },
      secrets: { token: 't' },
    });
    expect(noFolder.status).toBe(422);
    expect(await problemOf(noFolder)).toMatchObject({ reason: 'invalid_config' });
    const noToken = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'org',
      config: { base_url: 'https://acme.example', product_id: 'prod_1' },
    });
    expect(await problemOf(noToken)).toMatchObject({ reason: 'missing_secret' });
  });

  it('connects a personal Acme key with only a base URL and a token', async () => {
    const res = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'user',
      config: { base_url: 'https://acme.example' },
      secrets: { token: 'acm_ok_example' },
    });
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({
      provider: 'acme',
      scope_kind: 'user',
      external_account_id: 'usr_maya_chen_example',
      display_name: 'Acme · Maya Chen',
    });
  });

  it('refuses a personal Acme key the provider rejects, and one without a token', async () => {
    const bad = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'user',
      config: { base_url: 'https://acme.example' },
      secrets: { token: 'acm_revoked_example' },
    });
    expect(bad.status).toBe(422);
    expect(await problemOf(bad)).toMatchObject({ reason: 'provider_rejected' });
    const none = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'user',
      config: { base_url: 'https://acme.example' },
    });
    expect(await problemOf(none)).toMatchObject({ reason: 'missing_secret' });
  });

  it('refuses an org Acme connection without a product with the field pointer, as production', async () => {
    const res = await post('integrations/connections:connect', {
      provider: 'acme',
      scope_kind: 'org',
      config: { base_url: 'https://acme.example' },
      secrets: { token: 't' },
    });
    expect(res.status).toBe(422);
    expect(await problemOf(res)).toMatchObject({
      reason: 'invalid_config',
      errors: [{ pointer: '/config/product_id' }],
    });
  });

  it('connects Acme and reuses a revoked row of the same account', async () => {
    const body = {
      provider: 'acme',
      scope_kind: 'org',
      config: { base_url: 'https://acme.example', product_id: 'prod_1' },
      secrets: { token: 't' },
    };
    const first = (await (await post('integrations/connections:connect', body)).json()) as Conn;
    expect(first).toMatchObject({ provider: 'acme', status: 'active' });
    await post(`integrations/connections/${first.id}:disconnect`, {});
    const again = (await (await post('integrations/connections:connect', body)).json()) as Conn;
    expect(again.id).toBe(first.id);
    expect((await list()).filter((c) => c.provider === 'acme')).toHaveLength(1);
  });

  it('answers an OAuth connect with 202 and the screen own return URL', async () => {
    const res = await post('integrations/connections:connect', {
      provider: 'google',
      scope_kind: 'user',
    });
    expect(res.status).toBe(202);
    const start = (await res.json()) as { authorize_url: string; expires_at: string };
    const google = (await list()).find((c) => c.provider === 'google');
    expect(start.authorize_url).toBe(
      `/settings/connections?oauth=connected&provider=google&connection=${google?.id ?? ''}`,
    );
    expect(google).toMatchObject({ status: 'active', owner: { name: 'Maya Lind' } });
    const bad = await post('integrations/connections:connect', {
      provider: 'google',
      scope_kind: 'user',
      secrets: { x: 'y' },
    });
    expect(await problemOf(bad)).toMatchObject({ reason: 'invalid_config' });
  });

  it('rejects a Granola reconnect without a new key, then accepts one and applies config', async () => {
    const rejected = await post(`integrations/connections/${GRANOLA}:connect`, {});
    expect(rejected.status).toBe(422);
    expect(await problemOf(rejected)).toMatchObject({ reason: 'provider_rejected' });
    const ok = (await (
      await post(`integrations/connections/${GRANOLA}:connect`, {
        config: { folder_id: 'fol_zyxwvutsrq9876', backfill_days: 120 },
        secrets: { api_key: 'k' },
      })
    ).json()) as Conn;
    expect(ok).toMatchObject({
      status: 'active',
      status_detail: null,
      config: { folder_id: 'fol_zyxwvutsrq9876', backfill_days: 120 },
    });
  });

  it('disconnects to revoked with paused streams', async () => {
    const res = (await (
      await post(`integrations/connections/${GITHUB}:disconnect`, {})
    ).json()) as Conn;
    expect(res).toMatchObject({ status: 'revoked', status_detail: 'Disconnected' });
    expect(res.streams.every((s) => s.status === 'paused')).toBe(true);
    expect((await post('integrations/connections/nope:disconnect', {})).status).toBe(404);
  });

  it('changes a status for tests', async () => {
    setMockConnectionStatus(GITHUB, 'error', 'boom');
    expect((await list())[0]).toMatchObject({ status: 'error', status_detail: 'boom' });
  });

  it('connects a GitHub login through OAuth: no scopes, no streams, named by the login', async () => {
    const res = await post('integrations/connections:connect', {
      provider: 'github_user',
      scope_kind: 'user',
    });
    expect(res.status).toBe(202);
    const mine = (await list()).find(
      (c) => c.provider === 'github_user' && c.owner?.name === 'Maya Lind',
    );
    expect(mine).toMatchObject({
      status: 'active',
      display_name: 'maya-lind-example',
      granted_scopes: [],
      streams: [],
    });
    expect(((await res.json()) as { authorize_url: string }).authorize_url).toContain(
      'provider=github_user',
    );
  });

  it('refuses a GitHub login when the server lacks the GitHub app', async () => {
    setMockCatalogConfigured('github_user', false);
    const res = await post('integrations/connections:connect', {
      provider: 'github_user',
      scope_kind: 'user',
    });
    expect(res.status).toBe(422);
    expect((await problemOf(res)).reason).toBe('provider_not_configured');
  });

  it('shows a member only their own connections', async () => {
    await post('integrations/connections:connect', { provider: 'google', scope_kind: 'user' });
    endMockSession();
    startMockSession(tom);
    expect(await list()).toEqual([]);
  });
});
