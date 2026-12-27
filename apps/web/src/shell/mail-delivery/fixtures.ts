/**
 * Fictional answers of `GET /admin/mail`, for the mail delivery tests and stories. Not part of
 * the app.
 */
import type { MailStatus } from './api';

export const VAULT_VARIABLE = 'WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY';

/** Mail is off: nothing saved, nothing in the server configuration. */
export const mailOff = (over: Partial<MailStatus> = {}): MailStatus => ({
  source: 'off',
  transport: 'off',
  from_address: '',
  from_name: '',
  smtp: { host: '', port: 587, tls: 'starttls', username: null, password_set: false },
  ses: { region: '', role_arn: null },
  vault: { available: true, env_var: VAULT_VARIABLE },
  version: 1,
  config: null,
  ...over,
});

/** SMTP saved in the instance settings, with a stored password. */
export const mailSmtp = (over: Partial<MailStatus> = {}): MailStatus =>
  mailOff({
    source: 'settings',
    transport: 'smtp',
    from_address: 'mailer@wrapt.example',
    from_name: 'Wrapt',
    smtp: {
      host: 'smtp.wrapt.example',
      port: 587,
      tls: 'starttls',
      username: 'mailer@wrapt.example',
      password_set: true,
    },
    version: 7,
    ...over,
  });

/** Amazon SES saved in the instance settings (no secret is stored for it). */
export const mailSes = (over: Partial<MailStatus> = {}): MailStatus =>
  mailOff({
    source: 'settings',
    transport: 'ses',
    from_address: 'mailer@wrapt.example',
    from_name: 'Wrapt',
    ses: { region: 'eu-west-1', role_arn: null },
    version: 4,
    ...over,
  });

/** Mail set in the server configuration: read-only. */
export const mailConfig = (over: Partial<MailStatus> = {}): MailStatus =>
  mailSmtp({
    source: 'config',
    config: {
      transport: 'smtp',
      from: 'Wrapt <mailer@wrapt.example>',
      host: 'smtp.wrapt.example',
      port: 587,
      tls: 'starttls',
      username: 'mailer@wrapt.example',
      region: null,
      role_arn: null,
    },
    ...over,
  });
