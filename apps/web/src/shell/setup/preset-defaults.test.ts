import { describe, expect, it } from 'vitest';
import { fakeSetupApi, signupPolicy, stepRow, type FakeRoutes } from './test-support';
import { writePresetDefaults } from './preset-defaults';

const APPLY = 'POST /api/v1/admin/instance/presets/{id}:apply';
const PATCH_SIGNUP = 'PATCH /api/v1/admin/signup';
const PRESETS = 'GET /api/v1/admin/instance/presets';
const COMPLETE = 'POST /api/v1/admin/instance/steps/{id}:complete';
const READ_NAME = 'GET /api/v1/admin/settings/{key}';
const WRITE_NAME = 'PATCH /api/v1/admin/settings/{key}';

const nameSetting = (version: number, name: string) => ({
  key: 'system.instance_name',
  version,
  value: { name },
  effective: { name },
  default: { name: 'Wrapt' },
  description: 'The instance name.',
  admin_only: true,
  invalid: false,
  kind: 'value',
  owner: 'system',
  schema: {},
  updated_at: null,
  updated_by: null,
});

const presets = {
  data: {
    items: [
      { id: 'local', sign_up: 'closed' },
      { id: 'personal', sign_up: 'closed' },
      { id: 'company', sign_up: 'invite' },
    ],
  },
};
const applied = (preset: string) => ({ data: { preset, plugins: [] } });

const routes = (over: FakeRoutes = {}): FakeRoutes => ({
  [PRESETS]: presets,
  'GET /api/v1/admin/signup': { data: signupPolicy() },
  [PATCH_SIGNUP]: { data: signupPolicy({ mode: 'closed', revision: 8 }) },
  [READ_NAME]: { data: nameSetting(4, 'Acme') },
  [WRITE_NAME]: { data: nameSetting(5, 'Example Co') },
  [COMPLETE]: { data: stepRow('instance', 2, { state: 'done' }) },
  [APPLY]: applied('company'),
  ...over,
});
const writesOf = (calls: { key: string }[]) =>
  calls.map((c) => c.key).filter((key) => !key.startsWith('GET '));

describe('the defaults of a preset', () => {
  it.each(['local', 'personal'])(
    '%s closes sign-up with the revision it read, completes the instance step, applies last',
    async (preset) => {
      const { api, calls } = fakeSetupApi(routes());
      await writePresetDefaults(api, preset, null);
      expect(writesOf(calls)).toEqual([PATCH_SIGNUP, COMPLETE, APPLY]);
      const patch = calls.find((c) => c.key === PATCH_SIGNUP);
      expect(patch?.body).toEqual({ mode: 'closed' });
      expect(patch?.ifMatch).toBe('"7"');
      expect(calls.find((c) => c.key === COMPLETE)?.pathParams).toEqual({ id: 'instance' });
      expect(calls.find((c) => c.key === APPLY)?.pathParams).toEqual({ id: preset });
    },
  );

  it('a team keeps invite only and gets its name, with the version it read', async () => {
    const { api, calls } = fakeSetupApi(routes());
    await writePresetDefaults(api, 'company', 'Example Co');
    expect(writesOf(calls)).toEqual([WRITE_NAME, COMPLETE, APPLY]);
    const write = calls.find((c) => c.key === WRITE_NAME);
    expect(write?.pathParams).toEqual({ key: 'system.instance_name' });
    expect(write?.body).toEqual({ value: { name: 'Example Co' } });
    expect(write?.ifMatch).toBe('"4"');
  });

  it.each([
    ['the sign-up mode', PATCH_SIGNUP, 'personal', [PATCH_SIGNUP]],
    ['the name', WRITE_NAME, 'company', [WRITE_NAME]],
    ['the instance step', COMPLETE, 'company', [WRITE_NAME, COMPLETE]],
  ])('a failure of %s stops before the apply', async (_, key, preset, writes) => {
    const { api, calls } = fakeSetupApi(routes({ [key]: { status: 500 } }));
    await expect(
      writePresetDefaults(api, preset, preset === 'company' ? 'Example Co' : null),
    ).rejects.toThrow();
    expect(writesOf(calls)).toEqual(writes);
  });
});
