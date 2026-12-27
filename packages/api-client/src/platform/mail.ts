/**
 * Mail DTOs (ADR-0110, PRD-13): sending an email through the person's own Gmail and listing the
 * caller's sends. The generated `components['schemas']` types under the names the SPA uses.
 */
import type { components, paths } from '../generated/schema.ts';

type Schemas = components['schemas'];

/** `sending` is the durable claim made before the Gmail call; `failed` carries an `error_code`. */
export type SendStatus = Schemas['OutreachSendStatus'];

/** Where a send started; `ref` is the source's key. A hand-written send has no `source_ref`. */
export type OutreachSourceKind = Schemas['OutreachSourceKind'];
export type OutreachSourceRef = Schemas['OutreachSourceRef'];

/** The address a send goes out from (the signed-in person's own). */
export type OutreachSender = Schemas['OutreachSender'];

/** The provider outcomes a stored `failed` request carries. */
export type OutreachErrorCode = Schemas['OutreachSendErrorCode'];

/**
 * `POST /api/v1/outreach/messages`. The idempotency key is ONLY the `Idempotency-Key` header
 * (the compose dialog mints it); it is not in the body.
 */
export type OutreachSendBody = Schemas['OutreachSendBody'];

/** One send of the caller's. `error_code` is `unknown_outcome` when Gmail's answer was lost. */
export type OutreachSendRequest = Schemas['OutreachSendRequest'];

/** `GET /api/v1/outreach/messages` (ADR-0004 keyset paging; the caller's own sends only). */
export type OutreachSendList = Schemas['OutreachSendList'];

/** The query of `GET /api/v1/outreach/messages` (the generated `all` flag is administrators only). */
export type OutreachSendQuery = NonNullable<
  paths['/api/v1/outreach/messages']['get']['parameters']['query']
>;

/** An agent-written draft and its status (the review card's source). */
export type OutreachDraft = Schemas['OutreachDraft'];
export type OutreachDraftList = Schemas['OutreachDraftList'];
export type OutreachDraftStatus = Schemas['OutreachDraftStatus'];

/**
 * The refusals of `POST /outreach/messages`: the problem `reason` (nothing stored); the HTTP 409
 * for all but `idempotency_key_reused`, which is a 422 (code `idempotency_key_reused`).
 * `reconnect_needed` and `mail_not_enabled` both mean the person must reconnect Google.
 */
export type OutreachRefusalReason =
  'mail_not_enabled' | 'reconnect_needed' | 'in_flight' | 'idempotency_key_reused';

/** The scope Gmail sending needs; present in a Google connection's `granted_scopes` iff email is on. */
export const GMAIL_SEND_SCOPE = 'https://www.googleapis.com/auth/gmail.send';
