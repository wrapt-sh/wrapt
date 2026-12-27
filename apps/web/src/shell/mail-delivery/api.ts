import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `GET /api/v1/admin/mail`: the instance's outgoing mail, effective now. Secrets are only flags. */
export type MailStatus = Json<Paths['/api/v1/admin/mail']['get']['responses'][200]>;
/** `PATCH /api/v1/admin/mail`: a merge-patch with `expected_version` and the write-only password. */
export type MailPatch = Json<Paths['/api/v1/admin/mail']['patch']['requestBody']>;
/** `POST /api/v1/admin/mail:test`: `{ok: true}` or `{ok: false, code}`. */
export type MailTestResult = Json<Paths['/api/v1/admin/mail:test']['post']['responses'][200]>;
/** The closed outcome codes of a test message. */
export type MailTestCode = NonNullable<MailTestResult['code']>;
export type MailTransport = NonNullable<MailPatch['transport']>;

/** What the save sends besides `expected_version`. */
export type MailPatchFields = Omit<MailPatch, 'expected_version'>;

export const fetchMailDelivery = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MailStatus>('GET', '/api/v1/admin/mail', { signal });

/**
 * Saves the settings with the version they were read at. A stale version is `412`
 * (`version_conflict`); mail set in the server configuration is `409 mail_set_in_config`; a
 * password with no vault key is `409 vault_unavailable`; a save needs a recent sign-in
 * (`step_up_required`).
 */
export async function saveMailDelivery(
  api: PlatformApi,
  expectedVersion: number,
  fields: MailPatchFields,
  idempotencyKey: string,
): Promise<MailStatus> {
  return unwrap(
    await api.request<MailStatus>('PATCH', '/api/v1/admin/mail', {
      body: { ...fields, expected_version: expectedVersion } satisfies MailPatch,
      idempotencyKey,
    }),
  );
}

/** Sends a test message to the signed-in administrator through the saved settings. No input. */
export async function sendMailTest(
  api: PlatformApi,
  idempotencyKey: string,
): Promise<MailTestResult> {
  return unwrap(
    await api.request<MailTestResult>('POST', '/api/v1/admin/mail:test', { idempotencyKey }),
  );
}
