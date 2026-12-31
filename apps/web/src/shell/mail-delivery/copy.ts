import type { MailTestCode } from './api';

/** The strings of the mail delivery form (mockup `mdForm`, `MD_FAIL`). */
export const MAIL_COPY = {
  sectionTitle: 'Email delivery',
  sectionLead: 'Invites, reset links and sign-up confirmations.',
  notMailModule: 'Not the Mail module, which sends from each person’s own Gmail.',
  offNote: 'Invite and reset links are shown to you to copy. Email features stay off.',
  configTitle: 'Set in the server configuration.',
  configBody:
    'An administrator changes it in the server’s configuration file or environment, then restarts the server. It cannot be edited here.',
  noVaultNote:
    'This server has no vault key, so the SMTP password cannot be saved here. Set this variable to the base64 of 32 random bytes (for example, from openssl rand -base64 32) on the server, then restart it.',
  vaultKeyCommand: 'openssl rand -base64 32',
  sesNote: 'Amazon SES uses the server’s own AWS credentials. No key is stored in Wrapt.',
  savedPassword: 'Stored in the vault',
  passwordRemoved: 'The saved password will be removed when you save.',
  passwordHint: 'It is never shown back.',
  confirmNote: 'Saving asks you to confirm your password.',
  testFirst: 'Save your changes first: the test uses the saved settings.',
  testSent: 'Test message sent to you.',
  stale:
    'These settings were changed by someone else while you were editing. The latest are loaded; check them and save again.',
  setInConfig:
    'Mail is now set in the server configuration, so it cannot be changed here. The latest is loaded.',
  noVaultSave: 'This server has no vault key, so a password cannot be saved. Nothing was changed.',
  loadError: 'Couldn’t read the email delivery settings. Reload the page to try again.',
} as const;

/** The test outcome codes in plain words (mockup `MD_FAIL`). */
export const TEST_FAILURE: Readonly<Record<MailTestCode, string>> = {
  auth_failed: 'Sign-in to the mail server failed. Check the username and password.',
  connection_refused: 'Could not connect to the mail server. Check the host and the port.',
  tls: 'The encryption handshake failed. Try the other encryption setting.',
  timeout: 'The mail server did not answer in time.',
  rejected: 'The server refused the message. Check that the from address is allowed.',
  mail_off: 'Mail is off. Save SMTP or Amazon SES settings, then try again.',
  unknown: 'The test message failed for a reason the server could not name. Check the server log.',
};
