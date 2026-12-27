/** The mail contract types (ADR-0110; the generated schema's), as the web app names them. */
import type { OutreachSourceKind } from '@wrapt/api-client/platform';

export type {
  OutreachErrorCode,
  OutreachRefusalReason,
  OutreachSender,
  OutreachSendBody as SendMessageBody,
  OutreachSendList as SendRequestPage,
  OutreachSendQuery as SendRequestQuery,
  OutreachSendRequest as SendRequest,
  OutreachSourceKind as MailSourceKind,
  OutreachSourceRef as MailSourceRef,
  SendStatus,
} from '@wrapt/api-client/platform';

/**
 * Whether the person can send email, derived from their own Google connection (no extra endpoint):
 * `enabled` has `gmail.send`; `off` is connected without it; `reauth` needs Google reconnected;
 * `none` has no Google connection at all. Only `enabled` shows Send.
 */
export type EmailState = 'enabled' | 'off' | 'reauth' | 'none';

/** A To chip: the name shown and the address sent to. */
export interface Recipient {
  name: string;
  email: string;
}

/** The source the Sent panel lists sends for: `source_kind` and `source_ref` of the list endpoint. */
export interface SentFilter {
  sourceKind?: OutreachSourceKind;
  /** The source's key (for example `P-12` or `C-4`). */
  sourceRef?: string;
  /** The current project's slug: a person in several projects must name one (`project.required`). */
  project?: string;
}
