import { describe, expect, it } from 'vitest';
import { mockState } from './state';
import { mockServer, request } from './test-helpers';

mockServer(() => undefined);

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `mail-${String((counter += 1))}` });
const patch = (body: unknown) => request('admin/mail', 'PATCH', body, key());
const mail = () => mockState.setup.mail;
interface Problem {
  code: string;
  current_version?: number;
}
const problem = async (response: Response) => (await response.json()) as Problem;

describe('mock instance mail', () => {
  it('starts off, with the vault available and the variable named', async () => {
    const status = (await (await request('admin/mail')).json()) as Record<string, unknown>;
    expect(status).toMatchObject({
      source: 'off',
      transport: 'off',
      version: 1,
      vault: { available: true, env_var: 'WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY' },
      smtp: { password_set: false },
    });
  });

  it('saves SMTP with a password as a flag only and bumps the version', async () => {
    const saved = await patch({
      expected_version: 1,
      transport: 'smtp',
      from_address: 'mailer@wrapt.example',
      smtp: { host: 'smtp.wrapt.example', port: 587, tls: 'starttls', username: 'mailer' },
      smtp_password: 'hunter2-example',
    });
    expect(saved.status).toBe(200);
    const text = await saved.text();
    expect(text).not.toContain('hunter2-example');
    expect(JSON.parse(text)).toMatchObject({
      source: 'settings',
      version: 2,
      smtp: { host: 'smtp.wrapt.example', password_set: true },
    });
  });

  it('refuses a stale version with 412 and the current one', async () => {
    const stale = await patch({ expected_version: 9, transport: 'off' });
    expect(stale.status).toBe(412);
    expect(await problem(stale)).toMatchObject({ code: 'version_conflict', current_version: 1 });
  });

  it('refuses a save while the server configuration sets mail', async () => {
    mail().source = 'config';
    const refused = await patch({ expected_version: 1, transport: 'off' });
    expect(refused.status).toBe(409);
    expect((await problem(refused)).code).toBe('mail_set_in_config');
  });

  it('refuses a password with no vault key', async () => {
    mail().vault = false;
    const refused = await patch({ expected_version: 1, transport: 'off', smtp_password: 'x' });
    expect(refused.status).toBe(409);
    expect((await problem(refused)).code).toBe('vault_unavailable');
  });

  it('validates the final state', async () => {
    const refused = await patch({ expected_version: 1, transport: 'smtp' });
    expect(refused.status).toBe(422);
  });

  it('answers the test by the saved settings: off is mail_off, a set code is returned', async () => {
    const off = await request('admin/mail:test', 'POST', undefined, key());
    expect(await off.json()).toEqual({ ok: false, code: 'mail_off' });
    Object.assign(mail(), { source: 'settings', transport: 'smtp' });
    expect(await (await request('admin/mail:test', 'POST', undefined, key())).json()).toEqual({
      ok: true,
    });
    mail().testCode = 'tls';
    expect(await (await request('admin/mail:test', 'POST', undefined, key())).json()).toEqual({
      ok: false,
      code: 'tls',
    });
  });

  it('asks for a recent sign-in on a save and a test', async () => {
    mockState.stepUpRequired = true;
    expect((await problem(await patch({ expected_version: 1, transport: 'off' }))).code).toBe(
      'step_up_required',
    );
    const test = await request('admin/mail:test', 'POST', undefined, key());
    expect((await problem(test)).code).toBe('step_up_required');
  });
});
