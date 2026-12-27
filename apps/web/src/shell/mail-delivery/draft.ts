import type { MailPatchFields, MailStatus, MailTransport } from './api';

/** How the SMTP connection is encrypted (the generated `DeliveryTls`). */
export type Tls = 'none' | 'starttls' | 'tls';
const TLS_VALUES: readonly Tls[] = ['none', 'starttls', 'tls'];

/** What the person has typed. The password lives only here, never in a saved status. */
export interface MailDraft {
  transport: MailTransport;
  fromAddress: string;
  fromName: string;
  host: string;
  port: string;
  tls: Tls;
  username: string;
  /** The new SMTP password; empty means "leave the stored one". */
  password: string;
  /** The Replace button was pressed: the field is open. */
  replacing: boolean;
  /** A password is stored (the saved status said so). */
  passwordSaved: boolean;
  /** "Remove saved password" was pressed: the stored password goes with this save. */
  removePassword: boolean;
  region: string;
  roleArn: string;
}

const TRANSPORTS: readonly MailTransport[] = ['off', 'smtp', 'ses'];

/** The form's starting point: the saved values. */
export function draftFrom(status: MailStatus): MailDraft {
  const transport = TRANSPORTS.find((t) => t === status.transport) ?? 'off';
  return {
    transport,
    fromAddress: status.from_address,
    fromName: status.from_name,
    host: status.smtp.host,
    port: String(status.smtp.port),
    tls: TLS_VALUES.find((t) => t === status.smtp.tls) ?? 'starttls',
    username: status.smtp.username ?? '',
    password: '',
    replacing: false,
    passwordSaved: status.smtp.password_set,
    removePassword: false,
    region: status.ses.region,
    roleArn: status.ses.role_arn ?? '',
  };
}

/** Whether the draft differs from the saved settings (a typed password counts). */
export function isDirty(status: MailStatus, draft: MailDraft): boolean {
  const base = draftFrom(status);
  return (
    draft.password !== '' ||
    draft.removePassword ||
    draft.transport !== base.transport ||
    draft.fromAddress.trim() !== base.fromAddress ||
    draft.fromName.trim() !== base.fromName ||
    draft.host.trim() !== base.host ||
    draft.port.trim() !== base.port ||
    draft.tls !== base.tls ||
    draft.username.trim() !== base.username ||
    draft.region.trim() !== base.region ||
    draft.roleArn.trim() !== base.roleArn
  );
}

/** A message for a field the browser can check before sending, or null. */
export function localProblem(draft: MailDraft): string | null {
  if (draft.transport === 'off') return null;
  if (draft.fromAddress.trim() === '') return 'Enter the from address.';
  if (draft.transport === 'smtp') {
    if (draft.removePassword && draft.username.trim() !== '') {
      return 'A username needs a password. Clear the username too, or keep the password.';
    }
    if (draft.host.trim() === '') return 'Enter the SMTP host.';
    const port = Number(draft.port.trim());
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return 'The port is a number from 1 to 65535.';
    }
  } else if (draft.region.trim() === '') {
    return 'Enter the AWS region.';
  }
  return null;
}

/**
 * The merge-patch of a save: every non-secret field as typed (an emptied username or role ARN is
 * `null`, which removes it) and the password only when a new one was typed. Removing the
 * authentication (an emptied username, or "Remove saved password") clears the stored password in
 * the same save, because the server checks the final state: a password needs a username. Nothing
 * stored is ever sent back.
 */
export function buildPatch(draft: MailDraft): MailPatchFields {
  // Off needs no other field; what was typed for the others is left as saved.
  if (draft.transport === 'off') return { transport: 'off' };
  const patch: MailPatchFields = {
    transport: draft.transport,
    from_address: draft.fromAddress.trim(),
    from_name: draft.fromName.trim(),
    smtp: {
      host: draft.host.trim(),
      port: Number(draft.port.trim()),
      tls: draft.tls,
      username: draft.username.trim() === '' ? null : draft.username.trim(),
    },
    ses: {
      region: draft.region.trim(),
      role_arn: draft.roleArn.trim() === '' ? null : draft.roleArn.trim(),
    },
  };
  const noAuth = draft.username.trim() === '';
  if (draft.removePassword || (noAuth && draft.passwordSaved)) {
    patch.clear_smtp_password = true;
  } else if (draft.password !== '' && !noAuth) {
    patch.smtp_password = draft.password;
  }
  return patch;
}
