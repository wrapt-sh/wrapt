import { http, HttpResponse, type HttpHandler } from 'msw';
import type { MailStatus, MailTestResult } from '@/shell/mail-delivery/api';
import {
  authenticate,
  authenticateUnsafe,
  expectedVersion,
  jsonBody,
  object,
  problem,
  roleOf,
  versionConflict,
} from './http';
import type { MockMailDelivery } from './setup-fixtures';
import { mockState } from './state';

/**
 * The instance mail settings API (OS6j, ADR-0120 step 8): `GET` and `PATCH /admin/mail` and
 * `POST /admin/mail:test`. Admin only (a member gets 404); a save and a test need a recent
 * sign-in (`mockState.stepUpRequired`). The state is `mockState.setup.mail`: tests set its
 * `source`, `vault` and `testCode`. The password is a flag; no value is kept. No mail is sent.
 */

const noStore = { 'Cache-Control': 'no-store' };
const VAULT_ENV_VAR = 'WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY';
const TRANSPORTS: readonly string[] = ['off', 'smtp', 'ses'];
const TLS: readonly string[] = ['none', 'starttls', 'tls'];

const notFound = () => problem(404, 'not_found', 'Not found');
const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: 'Sign in again to change the email delivery.',
  });

function adminOnly(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : notFound();
}

function statusOf(mail: MockMailDelivery): MailStatus {
  const config =
    mail.source === 'config'
      ? {
          transport: mail.transport === 'ses' ? 'ses' : 'smtp',
          from: mail.from_address,
          host: mail.smtp.host,
          port: mail.smtp.port,
          tls: mail.smtp.tls,
          username: mail.smtp.username,
          region: mail.ses.region,
          role_arn: mail.ses.role_arn,
        }
      : null;
  return {
    source: mail.source,
    transport: mail.transport,
    from_address: mail.from_address,
    from_name: mail.from_name,
    smtp: {
      host: mail.smtp.host,
      port: mail.smtp.port,
      tls: mail.smtp.tls,
      username: mail.smtp.username,
      password_set: mail.smtp.passwordSet,
    },
    ses: { region: mail.ses.region, role_arn: mail.ses.role_arn },
    vault: { available: mail.vault, env_var: VAULT_ENV_VAR },
    version: mail.version,
    config,
  };
}

const invalid = (pointer: string, message: string) =>
  problem(422, 'validation_failed', 'Invalid email delivery', {
    errors: [{ pointer, code: 'invalid', message }],
  });

const text = (value: unknown): string | undefined =>
  typeof value === 'string' ? value : undefined;

/** A merge-patch value: a non-empty string, or `null` (also for an empty string) to remove it. */
const textOrNull = (value: unknown): string | null => {
  const t = text(value);
  return t === undefined || t === '' ? null : t;
};

export const mailDeliveryHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/mail', () => {
    const denied = adminOnly();
    return denied ?? HttpResponse.json(statusOf(mockState.setup.mail), { headers: noStore });
  }),

  http.patch('/api/v1/admin/mail', async ({ request }) => {
    const denied = adminOnly(request);
    if (denied) return denied;
    if (mockState.stepUpRequired) return stepUp();
    const mail = mockState.setup.mail;
    if (mail.source === 'config')
      return problem(409, 'mail_set_in_config', 'Mail is set in the server configuration');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const expected = expectedVersion(request, body['expected_version']);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return invalid('/expected_version', 'Required');
    if (expected !== mail.version) return versionConflict({ version: mail.version });
    const password = text(body['smtp_password']);
    if (password !== undefined && !mail.vault)
      return problem(409, 'vault_unavailable', 'This server has no vault key');

    const next: MockMailDelivery = {
      ...mail,
      smtp: { ...mail.smtp },
      ses: { ...mail.ses },
    };
    const transport = text(body['transport']);
    if (transport !== undefined) {
      if (!TRANSPORTS.includes(transport)) return invalid('/transport', 'Not a transport');
      next.transport = transport as MockMailDelivery['transport'];
    }
    next.from_address = text(body['from_address']) ?? next.from_address;
    next.from_name = text(body['from_name']) ?? next.from_name;
    const smtp = body['smtp'];
    if (object(smtp)) {
      next.smtp.host = text(smtp['host']) ?? next.smtp.host;
      if (typeof smtp['port'] === 'number') next.smtp.port = smtp['port'];
      const tls = text(smtp['tls']);
      if (tls !== undefined) {
        if (!TLS.includes(tls)) return invalid('/smtp/tls', 'Not an encryption setting');
        next.smtp.tls = tls;
      }
      if ('username' in smtp) next.smtp.username = textOrNull(smtp['username']);
    }
    const ses = body['ses'];
    if (object(ses)) {
      next.ses.region = text(ses['region']) ?? next.ses.region;
      if ('role_arn' in ses) next.ses.role_arn = textOrNull(ses['role_arn']);
    }
    if (password !== undefined) next.smtp.passwordSet = true;
    if (body['clear_smtp_password'] === true) next.smtp.passwordSet = false;

    if (next.transport === 'smtp') {
      if (next.smtp.host === '') return invalid('/smtp/host', 'Enter the SMTP host');
      // The server checks the FINAL state: a username and a password go together.
      if (next.smtp.username !== null && !next.smtp.passwordSet)
        return invalid('/smtp/password', 'A username needs a password');
      if (next.smtp.username === null && next.smtp.passwordSet)
        return invalid('/smtp/username', 'A password needs a username');
    }
    if (next.transport === 'ses' && next.ses.region === '')
      return invalid('/ses/region', 'Enter the AWS region');
    if (next.transport !== 'off' && next.from_address === '')
      return invalid('/from_address', 'Enter the from address');

    next.version = mail.version + 1;
    next.source = next.transport === 'off' ? 'off' : 'settings';
    mockState.setup.mail = next;
    const step = mockState.setup.steps.find((s) => s.id === 'mail');
    if (step) step.state = next.source === 'off' ? 'todo' : 'done';
    return HttpResponse.json(statusOf(next), { headers: noStore });
  }),

  http.post('/api/v1/admin/mail\\:test', ({ request }) => {
    const denied = adminOnly(request);
    if (denied) return denied;
    if (mockState.stepUpRequired) return stepUp();
    const mail = mockState.setup.mail;
    const code = mail.source === 'off' ? 'mail_off' : mail.testCode;
    const body: MailTestResult = code === null ? { ok: true } : { ok: false, code };
    return HttpResponse.json(body, { headers: noStore });
  }),
];
