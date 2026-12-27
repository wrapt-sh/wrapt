/** The mail screens' text, from the mockup (`mockup/mail.js`) and ADR-0110 section 3. */
import type { EmailState } from './types';

export const MAIL_COPY = {
  title: 'New email',
  /** The pill next to From. */
  hint: {
    enabled: 'Sends from your Gmail',
    reauth: 'Google needs to be reconnected',
    off: 'Email is not enabled yet',
    none: 'Email is not enabled yet',
  } satisfies Record<EmailState, string>,
  send: 'Send',
  cancel: 'Cancel',
  reconnect: 'Reconnect Google to enable email',
  enabledNote: 'Plain text and simple formatting. No tracking.',
  keptNote: 'Your text is kept. After you reconnect you come back here and it is still in the box.',
  discard: {
    title: 'Discard this draft?',
    detail: 'Your text will be lost.',
    keep: 'Keep editing',
    confirm: 'Discard',
  },
  sentToast: 'Sent.',
  viewOnTimeline: 'View on timeline',
  /** `failed: unknown_outcome` (ADR-0110 M1): Gmail may have accepted it; never retried automatically. */
  unknownOutcome: 'Check your Sent folder before sending again.',
  /** A network error, a 5xx or `409 in_flight`: the server may already have sent it (MAIL-FR-13). */
  maySent: 'The email may have been sent. Check your Gmail Sent folder before sending again.',
  failed: 'The email was not sent. Nothing left Gmail. You can try again.',
  notSentRetry: 'The email was not sent. Check your connection and try again.',
  notEnabled: 'Email is not enabled. Reconnect Google, and your text will still be here.',
  sentPanel: 'Sent by you',
} as const;

/** The pill text of the compose dialog for an email state. */
export const emailHint = (state: EmailState): string => MAIL_COPY.hint[state];

/** The error code of a failed send that means Gmail's answer was lost. */
export const UNKNOWN_OUTCOME = 'unknown_outcome';

/** The text for a send that ended `failed`: the uncertain outcome says to check Sent first. */
export const failedText = (errorCode: string | null | undefined): string =>
  errorCode === UNKNOWN_OUTCOME ? MAIL_COPY.unknownOutcome : MAIL_COPY.failed;
